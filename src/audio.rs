//! Native audio capture, pure WAV encoding, resampling, and bounded audio file inspection.
//!
//! Safety & privacy invariants:
//! - Zero audio hardware probing at startup: [`LiveMicCapture::start`] is called ONLY on
//!   explicit user action when connected to an Anvil Scribe server.
//! - Bounded capture buffer capped at 15 minutes (`900 * 16_000` samples = 14.4M i16 samples,
//!   ~28.8 MiB) matching Anvil Scribe's `max_recording_seconds`.
//! - Bounded audio file import capped at 25 MiB with strict extension (`.wav` / `.ogg`),
//!   regular-file check (no symlinks/FIFOs/devices), and magic-byte header validation.
//! - Stream drop and buffer zeroing happen immediately on [`LiveMicCapture::finish`],
//!   [`LiveMicCapture::cancel`], and [`Drop`].

use std::fmt;
use std::fs::OpenOptions;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind as CpalErrorKind, SampleFormat, Stream, StreamConfig};

/// Target sample rate for Anvil Scribe transcription (16 kHz mono PCM16).
pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Maximum live recording duration (15 minutes).
pub const MAX_RECORDING_SECONDS: usize = 900;

/// Maximum number of 16 kHz mono samples retained in a live recording buffer.
pub const MAX_RECORDING_SAMPLES: usize = MAX_RECORDING_SECONDS * TARGET_SAMPLE_RATE as usize;

/// Maximum accepted imported audio file size (25 MiB).
pub const MAX_IMPORT_BYTES: usize = 25 * 1024 * 1024;

/// Minimum captured samples before sending a live preview clip (~0.5 seconds).
const MIN_PREVIEW_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize) / 2;

/// A disjoint piece of a live capture that is ready for one preview request.
/// `end_sample` becomes the caller's next cursor only after the server accepts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LivePreviewChunk {
    /// Ephemeral speech-focused WAV sent to the preview service. The full capture stays
    /// in the recording buffer for cursor accounting and final-recording reconstruction.
    pub preview_wav: Vec<u8>,
    pub end_sample: usize,
    pub silent: bool,
}

/// Content-free error taxonomy for native audio capture and file import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioError {
    NoInputDevice,
    PermissionDenied,
    UnsupportedConfig,
    CaptureFailed,
    EmptyCapture,
    FileTooLarge,
    UnsupportedFormat,
    FileUnreadable,
}

impl AudioError {
    /// Safe, user-facing description that never leaks file paths or OS diagnostics.
    pub fn user_message(&self) -> &'static str {
        match self {
            Self::NoInputDevice => "No microphone input device is available.",
            Self::PermissionDenied => {
                "Microphone access was denied. Grant microphone permission in System Settings and try again."
            }
            Self::UnsupportedConfig => {
                "The active microphone uses an unsupported audio sample format."
            }
            Self::CaptureFailed => "Unable to start or maintain microphone capture.",
            Self::EmptyCapture => {
                "Recording stopped before any audio was captured. Earlier transcript kept."
            }
            Self::FileTooLarge => "Audio file exceeds the 25 MiB upload limit.",
            Self::UnsupportedFormat => {
                "Unsupported audio file. Choose a valid .wav or .ogg recording."
            }
            Self::FileUnreadable => {
                "Could not read the selected audio file. Choose a local regular .wav or .ogg file."
            }
        }
    }
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.user_message())
    }
}

impl std::error::Error for AudioError {}

/// Validated audio file payload ready for multipart upload to Anvil Scribe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioFilePayload {
    pub filename: String,
    pub content_type: &'static str,
    pub bytes: Vec<u8>,
    pub duration_ms: u32,
}

/// Encodes 16 kHz mono signed 16-bit PCM samples into a standard RIFF/WAVE byte buffer.
pub fn encode_pcm16_wav(samples_16k_mono: &[i16]) -> Vec<u8> {
    let data_bytes: u32 = samples_16k_mono
        .len()
        .saturating_mul(2)
        .min(u32::MAX as usize - 36) as u32;
    let riff_size: u32 = 36u32.saturating_add(data_bytes);
    let byte_rate: u32 = TARGET_SAMPLE_RATE * 2; // 16_000 Hz * 1 ch * 2 bytes

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");

    // fmt chunk (16 bytes, PCM = 1, 1 channel, 16 kHz, 16-bit)
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&TARGET_SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample

    // data chunk
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    let sample_count = (data_bytes / 2) as usize;
    for &sample in &samples_16k_mono[..sample_count] {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// Re-encodes a voiced natural-pause chunk with a bounded context margin.
///
/// The cursor remains tied to the full disjoint interval. This only avoids sending long
/// digital padding into the ephemeral speech adapter, which can otherwise crowd out the
/// actual correction from its fixed context. Quiet samples inside the selected range are
/// retained; zeros are padded where the requested 150 ms context falls beyond an edge.
fn encode_voice_focused_preview(samples: &[i16]) -> Vec<u8> {
    const VOICE_THRESHOLD: u16 = 64;
    const MARGIN_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize * 15) / 100;
    let Some(first_voice) = samples
        .iter()
        .position(|sample| sample.unsigned_abs() > VOICE_THRESHOLD)
    else {
        return encode_pcm16_wav(samples);
    };
    let last_voice = samples
        .iter()
        .rposition(|sample| sample.unsigned_abs() > VOICE_THRESHOLD)
        .expect("first voice guarantees last voice");
    let available_before = first_voice.min(MARGIN_SAMPLES);
    let available_after = (samples.len().saturating_sub(last_voice + 1)).min(MARGIN_SAMPLES);
    let mut focused = Vec::with_capacity(
        MARGIN_SAMPLES * 2 + last_voice.saturating_sub(first_voice) + 1,
    );
    focused.extend(std::iter::repeat_n(0i16, MARGIN_SAMPLES - available_before));
    focused.extend_from_slice(&samples[first_voice - available_before..last_voice + 1 + available_after]);
    focused.extend(std::iter::repeat_n(0i16, MARGIN_SAMPLES - available_after));
    encode_pcm16_wav(&focused)
}

/// Re-encodes the unaccepted tail from a PCM16 WAV frozen at Stop.
pub fn preview_chunk_from_pcm16_wav(wav: &[u8], accepted_sample: usize) -> Option<LivePreviewChunk> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" || &wav[36..40] != b"data" {
        return None;
    }
    let samples = &wav[44..wav.len() - (wav.len() - 44) % 2];
    let start = accepted_sample.saturating_mul(2).min(samples.len());
    if start == samples.len() {
        return None;
    }
    let tail: Vec<i16> = samples[start..]
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    Some(LivePreviewChunk {
        silent: tail.iter().all(|sample| sample.unsigned_abs() <= 64),
        preview_wav: encode_pcm16_wav(&tail),
        end_sample: samples.len() / 2,
    })
}

/// Mixes interleaved multi-channel `f32` samples down to mono and linearly resamples to
/// 16 kHz signed 16-bit PCM.
pub fn downsample_to_16k_mono(samples: &[f32], src_rate: u32, channels: u16) -> Vec<i16> {
    if samples.is_empty() || src_rate == 0 || channels == 0 {
        return Vec::new();
    }
    let ch = channels as usize;
    let frame_count = samples.len() / ch;
    if frame_count == 0 {
        return Vec::new();
    }

    // Mix interleaved frames to mono f32.
    let mut mono = Vec::with_capacity(frame_count);
    let inv_ch = 1.0f32 / (ch as f32);
    for frame in samples.chunks_exact(ch) {
        let mut sum = 0.0f32;
        for &s in frame {
            sum += if s.is_finite() { s } else { 0.0 };
        }
        mono.push(sum * inv_ch);
    }

    if src_rate == TARGET_SAMPLE_RATE {
        return mono.into_iter().map(f32_to_pcm16).collect();
    }

    let out_len = (((frame_count as u64) * (TARGET_SAMPLE_RATE as u64)) / (src_rate as u64))
        .max(1) as usize;
    let ratio = (src_rate as f64) / (TARGET_SAMPLE_RATE as f64);
    let max_idx = frame_count - 1;

    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src_pos = (i as f64) * ratio;
        let idx0 = (src_pos.floor() as usize).min(max_idx);
        let idx1 = (idx0 + 1).min(max_idx);
        let frac = (src_pos - (idx0 as f64)).clamp(0.0, 1.0) as f32;
        let sample = mono[idx0] * (1.0 - frac) + mono[idx1] * frac;
        out.push(f32_to_pcm16(sample));
    }
    out
}

#[inline]
fn f32_to_pcm16(sample: f32) -> i16 {
    let clamped = if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    if clamped >= 1.0 {
        i16::MAX
    } else if clamped <= -1.0 {
        i16::MIN
    } else {
        (clamped * 32767.0).round() as i16
    }
}

/// Validates and reads a local `.wav` or `.ogg` audio file with a strict 25 MiB cap.
///
/// Rejects symlinks, non-regular files, unsupported extensions, invalid magic headers,
/// and oversized files without ever reading beyond `MAX_IMPORT_BYTES + 1` bytes.
pub fn inspect_audio_file(path: &Path) -> Result<AudioFilePayload, AudioError> {
    let lmeta = std::fs::symlink_metadata(path).map_err(|_| AudioError::FileUnreadable)?;
    if !lmeta.file_type().is_file() {
        return Err(AudioError::FileUnreadable);
    }
    if lmeta.len() > MAX_IMPORT_BYTES as u64 {
        return Err(AudioError::FileTooLarge);
    }

    let raw_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext != "wav" && ext != "ogg" {
        return Err(AudioError::UnsupportedFormat);
    }

    let mut open_opts = OpenOptions::new();
    open_opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = open_opts.open(path).map_err(|_| AudioError::FileUnreadable)?;
    let fmeta = file.metadata().map_err(|_| AudioError::FileUnreadable)?;
    if !fmeta.file_type().is_file() {
        return Err(AudioError::FileUnreadable);
    }
    if fmeta.len() > MAX_IMPORT_BYTES as u64 {
        return Err(AudioError::FileTooLarge);
    }

    let mut bytes = Vec::with_capacity((fmeta.len() as usize).min(MAX_IMPORT_BYTES));
    file.take((MAX_IMPORT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| AudioError::FileUnreadable)?;
    if bytes.len() > MAX_IMPORT_BYTES {
        return Err(AudioError::FileTooLarge);
    }

    inspect_audio_bytes(raw_name, &ext, bytes)
}

/// Pure validation & metadata inspection for in-memory audio bytes.
pub fn inspect_audio_bytes(
    raw_filename: &str,
    ext_lower: &str,
    bytes: Vec<u8>,
) -> Result<AudioFilePayload, AudioError> {
    if bytes.len() > MAX_IMPORT_BYTES {
        return Err(AudioError::FileTooLarge);
    }
    match ext_lower {
        "wav" => {
            if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
                return Err(AudioError::UnsupportedFormat);
            }
            let duration_ms = parse_wav_duration_ms(&bytes).ok_or(AudioError::UnsupportedFormat)?;
            let filename = sanitize_audio_filename(raw_filename, "audio.wav");
            Ok(AudioFilePayload {
                filename,
                content_type: "audio/wav",
                bytes,
                duration_ms,
            })
        }
        "ogg" => {
            if bytes.len() < 27 || &bytes[0..4] != b"OggS" {
                return Err(AudioError::UnsupportedFormat);
            }
            let filename = sanitize_audio_filename(raw_filename, "audio.ogg");
            Ok(AudioFilePayload {
                filename,
                content_type: "audio/ogg",
                bytes,
                duration_ms: 0,
            })
        }
        _ => Err(AudioError::UnsupportedFormat),
    }
}

/// Walks RIFF/WAVE subchunks to compute duration in milliseconds from `fmt ` + `data`.
fn parse_wav_duration_ms(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut byte_rate: Option<u32> = None;
    let mut data_size: Option<u64> = None;
    let mut offset: usize = 12;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_len = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let payload_start = offset + 8;
        let available = bytes.len().saturating_sub(payload_start);

        if chunk_id == b"fmt " && chunk_len >= 16 && available >= 16 {
            let br = u32::from_le_bytes([
                bytes[payload_start + 8],
                bytes[payload_start + 9],
                bytes[payload_start + 10],
                bytes[payload_start + 11],
            ]);
            if br > 0 {
                byte_rate = Some(br);
            }
        } else if chunk_id == b"data" {
            let effective_len = chunk_len.min(available) as u64;
            data_size = Some(effective_len);
            if byte_rate.is_some() {
                break;
            }
        }

        // RIFF chunks are padded to even byte boundaries.
        let padded = chunk_len.saturating_add(chunk_len & 1);
        offset = match payload_start.checked_add(padded) {
            Some(next) if next > offset => next,
            _ => break,
        };
    }

    let br = byte_rate?;
    let ds = data_size?;
    let ms = ds.saturating_mul(1000) / (br as u64);
    Some(ms.min(u32::MAX as u64) as u32)
}

fn sanitize_audio_filename(raw: &str, fallback: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    let cleaned: String = base
        .chars()
        .filter(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ')
        })
        .take(96)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

// ---------------------------------------------------------------------------
// Live microphone capture (cpal)

struct CaptureState {
    samples: Vec<i16>,
    capped: bool,
    levels: [f32; 4],
    stream_error: Option<AudioError>,
}

impl CaptureState {
    fn new() -> Self {
        Self {
            samples: Vec::with_capacity(TARGET_SAMPLE_RATE as usize * 8),
            capped: false,
            levels: [0.20, 0.20, 0.20, 0.20],
            stream_error: None,
        }
    }

    fn push_f32_chunk(&mut self, interleaved: &[f32], src_rate: u32, channels: u16) {
        if self.capped || interleaved.is_empty() {
            return;
        }
        let resampled = downsample_to_16k_mono(interleaved, src_rate, channels);
        if resampled.is_empty() {
            return;
        }

        // Compute normalized RMS level for the 4-bar waveform meter.
        let mut sum_sq = 0.0f64;
        for &s in &resampled {
            let norm = (s as f64) / 32768.0;
            sum_sq += norm * norm;
        }
        let rms = (sum_sq / (resampled.len() as f64)).sqrt() as f32;
        // Map typical speech RMS (~0.01..0.30) onto a vivid [0.18..1.0] bar height.
        let bar = (rms * 4.2).sqrt().clamp(0.18, 1.0);
        self.levels[0] = self.levels[1];
        self.levels[1] = self.levels[2];
        self.levels[2] = self.levels[3];
        self.levels[3] = bar;

        let remaining = MAX_RECORDING_SAMPLES.saturating_sub(self.samples.len());
        if remaining == 0 {
            self.capped = true;
            return;
        }
        if resampled.len() >= remaining {
            self.samples.extend_from_slice(&resampled[..remaining]);
            self.capped = true;
        } else {
            self.samples.extend_from_slice(&resampled);
        }
    }

    fn zero_and_clear(&mut self) {
        self.samples.fill(0);
        self.samples.clear();
        self.samples.shrink_to_fit();
        self.levels = [0.20, 0.20, 0.20, 0.20];
        self.capped = false;
    }
}

/// Active native microphone recording session backed by `cpal`.
///
/// Only constructed when the user explicitly clicks Record while connected to an
/// Anvil Scribe server; never probes hardware at application launch.
pub struct LiveMicCapture {
    stream: Option<Stream>,
    state: Arc<Mutex<CaptureState>>,
}

impl LiveMicCapture {
    /// Creates a capture backed by injected PCM for the private UI acceptance harness.
    #[cfg(feature = "test-support")]
    pub fn from_pcm16_for_test(samples: Vec<i16>) -> Self {
        Self {
            stream: None,
            state: Arc::new(Mutex::new(CaptureState {
                samples,
                capped: false,
                levels: [0.20, 0.20, 0.20, 0.20],
                stream_error: None,
            })),
        }
    }

    /// Appends paced PCM to an injected private-harness capture.
    #[cfg(feature = "test-support")]
    pub fn append_pcm16_for_test(&self, samples: &[i16]) {
        if let Ok(mut state) = self.state.lock() {
            let available = MAX_RECORDING_SAMPLES.saturating_sub(state.samples.len());
            state.samples.extend_from_slice(&samples[..samples.len().min(available)]);
            state.capped = state.samples.len() == MAX_RECORDING_SAMPLES;
        }
    }

    /// Opens the system default microphone and starts capturing 16 kHz mono PCM16 audio.
    pub fn start() -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or(AudioError::NoInputDevice)?;
        let supported = device
            .default_input_config()
            .map_err(map_cpal_error)?;

        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let src_rate = config.sample_rate;
        let channels = config.channels;

        let state = Arc::new(Mutex::new(CaptureState::new()));
        let err_state = Arc::clone(&state);
        let error_cb = move |err: cpal::Error| {
            if let Ok(mut guard) = err_state.lock() {
                if guard.stream_error.is_none() {
                    guard.stream_error = Some(map_cpal_error(err));
                }
            }
        };

        let stream = match sample_format {
            SampleFormat::F32 => {
                let st = Arc::clone(&state);
                device.build_input_stream(
                    config,
                    move |data: &[f32], _| {
                        if let Ok(mut guard) = st.lock() {
                            guard.push_f32_chunk(data, src_rate, channels);
                        }
                    },
                    error_cb,
                    None,
                )
            }
            SampleFormat::I16 => {
                let st = Arc::clone(&state);
                device.build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        let floats: Vec<f32> = data.iter().map(|&s| (s as f32) / 32768.0).collect();
                        if let Ok(mut guard) = st.lock() {
                            guard.push_f32_chunk(&floats, src_rate, channels);
                        }
                    },
                    error_cb,
                    None,
                )
            }
            SampleFormat::U16 => {
                let st = Arc::clone(&state);
                device.build_input_stream(
                    config,
                    move |data: &[u16], _| {
                        let floats: Vec<f32> = data
                            .iter()
                            .map(|&s| ((s as f32) - 32768.0) / 32768.0)
                            .collect();
                        if let Ok(mut guard) = st.lock() {
                            guard.push_f32_chunk(&floats, src_rate, channels);
                        }
                    },
                    error_cb,
                    None,
                )
            }
            SampleFormat::I32 => {
                let st = Arc::clone(&state);
                device.build_input_stream(
                    config,
                    move |data: &[i32], _| {
                        let floats: Vec<f32> = data
                            .iter()
                            .map(|&s| ((s as f64) / 2_147_483_648.0) as f32)
                            .collect();
                        if let Ok(mut guard) = st.lock() {
                            guard.push_f32_chunk(&floats, src_rate, channels);
                        }
                    },
                    error_cb,
                    None,
                )
            }
            SampleFormat::F64 => {
                let st = Arc::clone(&state);
                device.build_input_stream(
                    config,
                    move |data: &[f64], _| {
                        let floats: Vec<f32> = data.iter().map(|&s| s as f32).collect();
                        if let Ok(mut guard) = st.lock() {
                            guard.push_f32_chunk(&floats, src_rate, channels);
                        }
                    },
                    error_cb,
                    None,
                )
            }
            _ => return Err(AudioError::UnsupportedConfig),
        }
        .map_err(map_cpal_error)?;

        stream.play().map_err(map_cpal_error)?;
        Ok(Self {
            stream: Some(stream),
            state,
        })
    }

    /// Current 4-bar normalized RMS waveform levels (`0.18..=1.0`).
    pub fn levels(&self) -> [f32; 4] {
        self.state
            .lock()
            .map(|g| g.levels)
            .unwrap_or([0.20, 0.20, 0.20, 0.20])
    }

    /// Elapsed recorded duration in milliseconds derived from captured 16 kHz samples.
    pub fn elapsed_ms(&self) -> u64 {
        self.state
            .lock()
            .map(|g| ((g.samples.len() as u64) * 1000) / (TARGET_SAMPLE_RATE as u64))
            .unwrap_or(0)
    }

    /// Returns `true` once the bounded 15-minute recording cap has been reached.
    pub fn is_capped(&self) -> bool {
        self.state.lock().map(|g| g.capped).unwrap_or(false)
    }

    /// Returns any asynchronous audio-stream error reported by the OS backend.
    pub fn take_stream_error(&self) -> Option<AudioError> {
        self.state.lock().ok().and_then(|mut g| g.stream_error.take())
    }

    /// Returns the next disjoint preview piece after `accepted_sample`.
    ///
    /// It waits for an observed pause after at least one second of audio so words are usually
    /// not split. Continuous speech is bounded to twelve seconds and may be cut there.
    pub fn next_preview_chunk(&self, accepted_sample: usize) -> Option<LivePreviewChunk> {
        let guard = self.state.lock().ok()?;
        let start = accepted_sample.min(guard.samples.len());
        if guard.samples.len().saturating_sub(start) < MIN_PREVIEW_SAMPLES {
            return None;
        }
        let min_end = start + TARGET_SAMPLE_RATE as usize;
        let hard_end = start + 12 * TARGET_SAMPLE_RATE as usize;
        let search_end = hard_end.min(guard.samples.len());
        let silence_samples = (TARGET_SAMPLE_RATE as usize * 3) / 10;
        // Digital silence only. A low threshold avoids dropping quiet spoken words.
        let threshold = 64i16;
        let leading_voice = guard.samples[start..search_end]
            .iter()
            .position(|sample| sample.unsigned_abs() > threshold as u16)
            .map(|offset| start + offset);
        if let Some(first_voice) = leading_voice {
            if first_voice.saturating_sub(start) >= silence_samples {
                return Some(LivePreviewChunk {
                    preview_wav: Vec::new(),
                    end_sample: first_voice,
                    silent: true,
                });
            }
        } else if search_end.saturating_sub(start) >= silence_samples {
            // Advance captured digital silence locally. Sending it to STT can produce a
            // rejected empty request, which would otherwise leave this cursor stuck.
            return Some(LivePreviewChunk {
                preview_wav: Vec::new(),
                end_sample: search_end,
                silent: true,
            });
        }
        let mut run = 0usize;
        let mut end_after_pause = None;
        for index in min_end..search_end {
            if guard.samples[index].unsigned_abs() <= threshold as u16 {
                run += 1;
            } else {
                if run >= silence_samples {
                    // Keep the complete pause with the preceding phrase. The next phrase starts
                    // at `index`, which means a spoken correction remains wholly in one chunk.
                    end_after_pause = Some(index);
                }
                run = 0;
            }
        }
        let natural_pause = end_after_pause.is_some() || run >= silence_samples;
        let end_sample = end_after_pause
            .or_else(|| (run >= silence_samples).then_some(search_end))
            .or_else(|| (guard.samples.len() >= hard_end).then_some(hard_end))?;
        if end_sample <= start {
            return None;
        }
        // Judge silence only over the exact interval being emitted. Looking through
        // `search_end` can see the next phrase after a long pause and incorrectly send
        // a silence-only WAV as speech.
        let has_voice = guard.samples[start..end_sample]
            .iter()
            .any(|sample| sample.unsigned_abs() > threshold as u16);
        let samples = &guard.samples[start..end_sample];
        Some(LivePreviewChunk {
            preview_wav: if has_voice && natural_pause {
                encode_voice_focused_preview(samples)
            } else {
                encode_pcm16_wav(samples)
            },
            end_sample,
            silent: !has_voice,
        })
    }

    /// Stops capture immediately, releases the audio device, and returns the full
    /// 16 kHz mono PCM16 WAV bytes alongside `duration_ms`.
    pub fn finish(mut self) -> Result<(Vec<u8>, u32), AudioError> {
        // Drop stream first so the audio callback stops before we take the buffer.
        self.stream.take();
        let mut samples = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| AudioError::CaptureFailed)?;
            std::mem::take(&mut guard.samples)
        };
        if samples.is_empty() {
            return Err(AudioError::EmptyCapture);
        }
        let duration_ms = (((samples.len() as u64) * 1000) / (TARGET_SAMPLE_RATE as u64))
            .min(u32::MAX as u64) as u32;
        let wav = encode_pcm16_wav(&samples);
        samples.fill(0);
        Ok((wav, duration_ms))
    }

    /// Stops capture immediately, releases the audio device, and zeroes/discards all audio.
    pub fn cancel(mut self) {
        self.stream.take();
        if let Ok(mut guard) = self.state.lock() {
            guard.zero_and_clear();
        }
    }
}

impl Drop for LiveMicCapture {
    fn drop(&mut self) {
        self.stream.take();
        if let Ok(mut guard) = self.state.lock() {
            guard.zero_and_clear();
        }
    }
}

fn map_cpal_error(err: cpal::Error) -> AudioError {
    match err.kind() {
        CpalErrorKind::PermissionDenied => AudioError::PermissionDenied,
        CpalErrorKind::DeviceNotAvailable | CpalErrorKind::HostUnavailable => {
            AudioError::NoInputDevice
        }
        CpalErrorKind::UnsupportedConfig | CpalErrorKind::UnsupportedOperation => {
            AudioError::UnsupportedConfig
        }
        _ => AudioError::CaptureFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_pcm16_wav_writes_valid_16k_mono_header_and_duration() {
        // 0.5 seconds at 16 kHz = 8,000 samples.
        let samples: Vec<i16> = (0..8_000)
            .map(|i| if i % 2 == 0 { 1000 } else { -1000 })
            .collect();
        let wav = encode_pcm16_wav(&samples);
        assert_eq!(wav.len(), 44 + 8_000 * 2);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1); // PCM
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1); // mono
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            16_000
        );
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16); // bits per sample
        assert_eq!(&wav[36..40], b"data");

        let inspected = inspect_audio_bytes("clip.wav", "wav", wav).expect("valid wav");
        assert_eq!(inspected.filename, "clip.wav");
        assert_eq!(inspected.content_type, "audio/wav");
        assert_eq!(inspected.duration_ms, 500);
    }

    #[test]
    fn downsample_to_16k_mono_mixes_stereo_48k_and_clamps_bounds() {
        // 48 kHz stereo for 0.1s = 4,800 frames = 9,600 interleaved samples.
        // Left = 0.5, Right = 0.5 -> mono = 0.5 -> ~16384.
        let mut stereo_48k = Vec::with_capacity(4_800 * 2);
        for _ in 0..4_800 {
            stereo_48k.push(0.5f32);
            stereo_48k.push(0.5f32);
        }
        let down = downsample_to_16k_mono(&stereo_48k, 48_000, 2);
        assert_eq!(down.len(), 1_600);
        for s in &down {
            assert!((*s - 16_384).abs() <= 2, "unexpected sample {s}");
        }

        // Clamping & NaN resilience at 16 kHz mono.
        let edge = downsample_to_16k_mono(&[2.5, -2.5, f32::NAN, 0.0], 16_000, 1);
        assert_eq!(edge, vec![i16::MAX, i16::MIN, 0, 0]);

        // Empty / invalid rates never panic.
        assert!(downsample_to_16k_mono(&[], 48_000, 2).is_empty());
        assert!(downsample_to_16k_mono(&[0.2, 0.3], 0, 2).is_empty());
        assert!(downsample_to_16k_mono(&[0.2, 0.3], 48_000, 0).is_empty());
    }

    #[test]
    fn inspect_audio_file_validates_wav_ogg_magic_and_rejects_bad_files() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-scribe-audio-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");

        // 1. Valid WAV file on disk.
        let wav_path = dir.join("memo-note.wav");
        let wav_bytes = encode_pcm16_wav(&vec![500i16; 16_000]);
        std::fs::write(&wav_path, &wav_bytes).expect("write wav");
        let wav_payload = inspect_audio_file(&wav_path).expect("inspect wav");
        assert_eq!(wav_payload.filename, "memo-note.wav");
        assert_eq!(wav_payload.content_type, "audio/wav");
        assert_eq!(wav_payload.duration_ms, 1000);

        // 2. Valid minimal OggS header file on disk.
        let ogg_path = dir.join("voice-clip.ogg");
        let mut ogg_bytes = b"OggS".to_vec();
        ogg_bytes.resize(64, 0);
        std::fs::write(&ogg_path, &ogg_bytes).expect("write ogg");
        let ogg_payload = inspect_audio_file(&ogg_path).expect("inspect ogg");
        assert_eq!(ogg_payload.filename, "voice-clip.ogg");
        assert_eq!(ogg_payload.content_type, "audio/ogg");

        // 3. Bad magic bytes disguised as .wav.
        let fake_wav = dir.join("fake.wav");
        std::fs::write(&fake_wav, b"NOT_A_WAV_FILE_PADDING_012345678901234567890123456789")
            .expect("write fake wav");
        assert_eq!(
            inspect_audio_file(&fake_wav),
            Err(AudioError::UnsupportedFormat)
        );

        // 4. Unsupported extension (.txt).
        let txt_path = dir.join("notes.txt");
        std::fs::write(&txt_path, b"hello").expect("write txt");
        assert_eq!(
            inspect_audio_file(&txt_path),
            Err(AudioError::UnsupportedFormat)
        );

        // 5. Oversized payload rejected via inspect_audio_bytes.
        let oversized = vec![0u8; MAX_IMPORT_BYTES + 1];
        assert_eq!(
            inspect_audio_bytes("huge.wav", "wav", oversized),
            Err(AudioError::FileTooLarge)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_state_caps_at_max_recording_samples_and_zeroes_on_clear() {
        let mut st = CaptureState::new();
        st.samples = vec![1234i16; MAX_RECORDING_SAMPLES - 2];
        st.push_f32_chunk(&[0.5, 0.5, 0.5, 0.5], TARGET_SAMPLE_RATE, 1);
        assert_eq!(st.samples.len(), MAX_RECORDING_SAMPLES);
        assert!(st.capped);

        st.zero_and_clear();
        assert!(st.samples.is_empty());
        assert!(!st.capped);
    }

    #[test]
    fn preview_chunks_are_disjoint_and_prefer_a_pause_boundary() {
        let capture = LiveMicCapture {
            stream: None,
            state: Arc::new(Mutex::new(CaptureState::new())),
        };
        let mut state = capture.state.lock().expect("capture state");
        state.samples.extend(std::iter::repeat_n(2_000i16, 16_000));
        state.samples.extend(std::iter::repeat_n(0i16, 4_800));
        state.samples.extend(std::iter::repeat_n(2_000i16, 16_000));
        state.samples.extend(std::iter::repeat_n(0i16, 4_800));
        state.samples.extend(std::iter::repeat_n(2_000i16, 1_000));
        drop(state);

        let first = capture.next_preview_chunk(0).expect("first chunk");
        assert_eq!(first.end_sample, 41_600);
        assert!(capture.next_preview_chunk(first.end_sample).is_none());
    }

    #[test]
    fn preview_skips_a_long_leading_pause_before_the_next_phrase() {
        let capture = LiveMicCapture {
            stream: None,
            state: Arc::new(Mutex::new(CaptureState::new())),
        };
        let mut state = capture.state.lock().expect("capture state");
        // A completed phrase may be followed by a long pause and then a correction.
        // The pause must advance locally, never reach STT as an empty speech request.
        state.samples.extend(std::iter::repeat_n(0i16, 32_000));
        state.samples.extend(std::iter::repeat_n(2_000i16, 16_000));
        state.samples.extend(std::iter::repeat_n(0i16, 4_800));
        state.samples.extend(std::iter::repeat_n(2_000i16, 1_000));
        drop(state);

        let silence = capture.next_preview_chunk(0).expect("leading silence");
        assert!(silence.silent);
        assert_eq!(silence.end_sample, 32_000);

        let phrase = capture
            .next_preview_chunk(silence.end_sample)
            .expect("corrected phrase");
        assert!(!phrase.silent);
        assert_eq!(phrase.end_sample, 52_800);
    }

    #[test]
    fn natural_pause_preview_bounds_padding_without_changing_the_cursor_interval() {
        let capture = LiveMicCapture {
            stream: None,
            state: Arc::new(Mutex::new(CaptureState::new())),
        };
        let mut state = capture.state.lock().expect("capture state");
        state.samples.extend(std::iter::repeat_n(2_000i16, 16_000));
        state.samples.extend(std::iter::repeat_n(0i16, 32_000));
        state.samples.extend(std::iter::repeat_n(2_000i16, 1_000));
        drop(state);

        let chunk = capture.next_preview_chunk(0).expect("natural pause chunk");
        // The cursor still consumes the complete phrase and its two-second pause.
        assert_eq!(chunk.end_sample, 48_000);
        // The ephemeral preview contains the phrase plus the bounded 150 ms trailing
        // context, not two seconds of digital padding.
        assert_eq!(chunk.preview_wav.len(), 44 + 20_800 * 2);
    }

    #[test]
    fn frozen_wav_tail_uses_the_unaccepted_cursor() {
        let wav = encode_pcm16_wav(&[100i16, 200, 300, 400]);
        let tail = preview_chunk_from_pcm16_wav(&wav, 2).expect("tail");
        assert_eq!(tail.end_sample, 4);
        assert_eq!(tail.preview_wav, encode_pcm16_wav(&[300i16, 400]));
    }

    #[cfg(unix)]
    #[test]
    fn inspect_audio_file_refuses_symlinks_to_valid_wav() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-scribe-symlink-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");

        let real_wav = dir.join("real.wav");
        let wav_bytes = encode_pcm16_wav(&vec![250i16; 8_000]);
        std::fs::write(&real_wav, &wav_bytes).expect("write real wav");

        let link_wav = dir.join("link.wav");
        std::os::unix::fs::symlink(&real_wav, &link_wav).expect("create symlink");

        assert_eq!(inspect_audio_file(&link_wav), Err(AudioError::FileUnreadable));
        assert!(inspect_audio_file(&real_wav).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
