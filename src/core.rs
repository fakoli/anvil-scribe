//! Pure Anvil Scribe domain and workspace state engine.
//!
//! Contains only deterministic in-memory contracts, workspace state transitions,
//! per-profile default model resolution, profile/steering composition,
//! provenance enforcement, UTF-8 byte bounds, individual output management,
//! History re-encoding, and the offline synthetic fixture provider (`fixture-v1`).
//! Performs zero filesystem, network, or UI I/O.

use std::collections::{HashMap, HashSet};

/// Selected profile ID when no preset is active and steering is sent verbatim.
pub const FREEFORM_PROFILE_ID: &str = "freeform";

/// Default Anvil Serving model target ID.
pub const DEFAULT_TARGET_ID: &str = "voice";

/// Deterministic offline synthetic fixture rewrite identity.
pub const FIXTURE_IDENTITY: &str = "fixture-v1";

/// Deterministic offline synthetic fixture transcription identity.
pub const FIXTURE_TRANSCRIBE_IDENTITY: &str = "fixture-asr-v1";

/// What the offline synthetic fixture transcriber returns for valid sample audio.
pub const FIXTURE_TRANSCRIPT: &str = "Meet at noon.";

/// Deterministic synthetic phrase chunks streamed during offline live recording preview.
pub const SYNTHETIC_LIVE_CHUNKS: &[&str] = &[
    "Quick update after the design sync:",
    "we finalized the notebook layout,",
    "agreed to keep offline fixtures as the default,",
    "and scheduled the next review for Thursday at 10 AM.",
    "Action items:",
    "share the updated timeline with the team",
    "and publish release notes before Friday.",
];

/// Maximum custom profiles held in a workspace, matching the Scribe server cap.
pub const MAX_CUSTOM_PROFILES: usize = 64;

/// Maximum custom model targets held in a workspace session.
pub const MAX_CUSTOM_TARGETS: usize = 16;

/// Maximum in-session memos kept in memory while offline.
pub const MAX_SESSION_MEMOS: usize = 64;

/// Supported display text scales (87.5% through 200%).
pub const TEXT_SCALES: [f32; 7] = [0.875, 1.0, 1.125, 1.25, 1.5, 1.75, 2.0];

/// Index of 100% scale inside [`TEXT_SCALES`].
pub const DEFAULT_SCALE_INDEX: usize = 1;

/// Per-route UTF-8 byte limits enforced before dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteLimits {
    pub transcript_bytes: usize,
    pub steering_bytes: usize,
    pub draft_bytes: usize,
}

/// Engineering defaults for the offline synthetic fixture route.
pub const FIXTURE_LIMITS: RouteLimits = RouteLimits {
    transcript_bytes: 16 * 1024,
    steering_bytes: 2 * 1024,
    draft_bytes: 24 * 1024,
};

/// How a memo entered the workspace. Glasses memos are permanently non-training.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum MemoOrigin {
    DesktopTyped,
    DesktopMic,
    DesktopImport,
    Glasses,
}

impl MemoOrigin {
    /// Human-readable origin badge label shown in Compose and History.
    pub fn label(self) -> &'static str {
        match self {
            Self::DesktopTyped => "Typed",
            Self::DesktopMic => "Mic",
            Self::DesktopImport => "WAV",
            Self::Glasses => "Glasses",
        }
    }

    /// Fail-closed policy derivation: glasses memos are always excluded by device terms.
    pub fn training_policy(self) -> TrainingPolicy {
        match self {
            Self::Glasses => TrainingPolicy::ExcludedDeviceTerms,
            Self::DesktopTyped | Self::DesktopMic | Self::DesktopImport => {
                TrainingPolicy::NonTrainingDefault
            }
        }
    }
}

/// Training and evaluation boundary attached to every memo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrainingPolicy {
    ExcludedDeviceTerms,
    NonTrainingDefault,
}

/// Processing mode shown on the identity line. Fixture output is always labelled synthetic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum RouteMode {
    Fixture,
    Base,
    Personalized,
    /// A formatted draft assembled by the desktop from live preview segments, then
    /// persisted as an output beside the authoritative uploaded recording.
    ClientSubmittedLiveDraft,
}

impl RouteMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fixture => "Synthetic fixture",
            Self::Base => "Base model",
            Self::Personalized => "Personalized model",
            Self::ClientSubmittedLiveDraft => "Live draft (client submitted)",
        }
    }

    pub fn format_model_identity(self, identity: &str) -> String {
        match self {
            Self::Fixture => format!("Model: {identity} (synthetic)"),
            Self::ClientSubmittedLiveDraft => self.label().to_string(),
            Self::Base | Self::Personalized => {
                format!("Model: {identity}")
            }
        }
    }
}

/// Connection mode configured in Settings. Phase 1 keeps all network I/O off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionMode {
    Offline,
    Scribe,
}

/// Provider kind for a selectable rewrite model target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelProvider {
    AnvilServing,
    Custom,
}

/// One selectable rewrite model target (Anvil Serving alias or custom provider).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelTarget {
    pub id: String,
    pub label: String,
    pub detail: String,
    /// Exact alias or model identifier, e.g. `"llm.voice"`, `"llm.primary"`, `"llm.secondary"`.
    pub model: String,
    pub provider: ModelProvider,
    pub endpoint_url: String,
    /// Non-secret credential reference label (e.g. `"keychain:my-provider"`). Raw secrets are rejected.
    pub credential_ref: String,
    pub builtin: bool,
}

/// Input payload for creating a custom model target.
#[derive(Clone, Debug, Default)]
pub struct TargetInput {
    pub label: String,
    pub detail: String,
    pub model: String,
    pub endpoint_url: String,
    pub credential_ref: String,
}

/// Validates a non-secret credential reference label (such as `"keychain:my-provider"`).
///
/// Rejects raw token/key prefixes (`sk-`, `gho_`, `ghp_`, `Bearer `, etc.) and whitespace-only
/// secrets so credentials are never typed or stored in application state.
pub fn validate_credential_ref(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().count() > 96 {
        return Err("Keep credential reference labels under 96 characters.");
    }
    let lower = trimmed.to_ascii_lowercase();
    let forbidden_prefixes = [
        "sk-",
        "gho_",
        "ghp_",
        "ghu_",
        "ghs_",
        "bearer ",
        "xoxb-",
        "xoxp-",
        "aiza",
        "akia",
    ];
    if forbidden_prefixes.iter().any(|p| lower.starts_with(p))
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(
            "Enter a non-secret reference label (e.g. keychain:my-provider), never a raw API key or Bearer token.",
        );
    }
    Ok(trimmed.to_string())
}

/// Session-local Anvil Scribe connection & target preferences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScribeSettings {
    pub connection_mode: ConnectionMode,
    pub server_url: String,
    /// Optional non-secret OS Keychain reference label for server Bearer auth
    /// (e.g. `"keychain:scribe-token"`). Never stores a raw secret or token.
    pub server_auth_ref: String,
    /// App-level default model target ID used when a profile has no custom `default_target`.
    pub default_target_id: String,
    /// Whether `default_target_id` is a deliberate user choice rather than a neutral default.
    pub default_target_is_explicit: bool,
    pub custom_targets: Vec<ModelTarget>,
}

impl Default for ScribeSettings {
    fn default() -> Self {
        Self {
            connection_mode: ConnectionMode::Offline,
            server_url: String::new(),
            server_auth_ref: String::new(),
            default_target_id: DEFAULT_TARGET_ID.to_string(),
            default_target_is_explicit: false,
            custom_targets: Vec::new(),
        }
    }
}

/// One read-only built-in or user-authored rewrite profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScribeProfile {
    pub id: String,
    pub label: String,
    pub description: String,
    pub prompt: String,
    pub builtin: bool,
    /// Optional preferred model target ID for this profile (`None` inherits app default).
    pub default_target: Option<String>,
}

/// Input payload for creating a custom profile.
#[derive(Clone, Debug, Default)]
pub struct ProfileInput {
    pub id: Option<String>,
    pub label: String,
    pub description: String,
    pub prompt: String,
    pub default_target: Option<String>,
}

const SHARED_RULES: &str = "Output only the rewritten text, with no preamble or commentary. Keep the speaker\u{2019}s meaning, \
facts, names and numbers exactly. Do not invent details. The input is a speech-to-text \
transcript, so fix obvious recognition errors from context.";

/// Eight read-only built-in Anvil Scribe profiles matching the Scribe server catalog.
pub fn builtin_profiles() -> Vec<ScribeProfile> {
    vec![
        ScribeProfile {
            id: "note".into(),
            label: "Clean note".into(),
            description: "Filler removed, punctuation fixed, meaning unchanged.".into(),
            prompt: format!(
                "Clean up the transcript into a readable note: remove filler words and false starts, fix punctuation \
                 and paragraph breaks, and keep the speaker\u{2019}s exact wording and tone. {SHARED_RULES}"
            ),
            builtin: true,
            default_target: None,
        },
        ScribeProfile {
            id: "email".into(),
            label: "Email".into(),
            description: "A polished email in your voice.".into(),
            prompt: format!(
                "Rewrite the transcript as a clear, friendly professional email. Use exactly this layout:\n\
                 Subject: <short subject>\n\n<greeting>\n\n<body in short paragraphs>\n\n<sign-off>\n\n\
                 The greeting is \u{201c}Hi <name>,\u{201d} only when the speaker names the recipient; otherwise it is \u{201c}Hi,\u{201d}. \
                 The sign-off is one line: \u{201c}Thanks,\u{201d} if the speaker thanked the recipient, otherwise \u{201c}Best,\u{201d}. \
                 Nothing comes after the sign-off: no name, team, signature or placeholder. {SHARED_RULES}"
            ),
            builtin: true,
            default_target: None,
        },
        ScribeProfile {
            id: "message".into(),
            label: "Message".into(),
            description: "A short, ready-to-send message.".into(),
            prompt: format!(
                "Rewrite the transcript as a concise, natural message ready to send in chat or SMS. \
                 Keep it brief, direct and conversational without adding greetings or sign-offs that were not spoken. {SHARED_RULES}"
            ),
            builtin: true,
            default_target: None,
        },
        ScribeProfile {
            id: "technical-doc".into(),
            label: "Technical doc".into(),
            description: "A structured technical write-up.".into(),
            prompt: format!(
                "Rewrite the transcript as a structured technical document in Markdown: a title, a short overview, then \
                 sections with headings, numbered steps where there is a procedure, and code identifiers in backticks \
                 exactly as said. {SHARED_RULES}"
            ),
            builtin: true,
            default_target: None,
        },
        ScribeProfile {
            id: "minutes".into(),
            label: "Meeting minutes".into(),
            description: "Decisions, discussion and next steps.".into(),
            prompt: format!(
                "Turn the transcript into concise meeting minutes with headings for Summary, Key decisions, \
                 Discussion points and Next steps. Omit any heading that has no content in the transcript. {SHARED_RULES}"
            ),
            builtin: true,
            default_target: None,
        },
        ScribeProfile {
            id: "tasks".into(),
            label: "Task list".into(),
            description: "Action items as a checklist.".into(),
            prompt: r#"Return the updated checklist once. Do not echo any instructions. Maintain a checklist of requests. Ignore explanations, background, completion status and comments. Never turn a statement about existing plans into a new task. Return only checklist lines, starting immediately with a checkbox. No heading or remarks. For new tasks use this format:
- [ ] Action | Deadline
Without a deadline use "- [ ] Action". Write concise actions in sentence case. Preserve facts, names, numbers and essential qualifiers exactly. Do not invent details. Keep dates identifying a document or event in the action. Move only the requested day and time for the task itself to the deadline field. Never repeat a deadline in the action. Ignore non-checklist lines in the current draft. Correct only the requested items. Copy every other checklist line exactly and in order. Keep existing checkboxes as they are, even if already checked. If nothing changed, return the checklist lines verbatim. Use only explicitly requested actions and deadlines. When replacing a deadline, discard its old time unless the new request includes one. Use neutral wording instead of first person. Capitalize the first word in each field."#.to_string(),
            builtin: true,
            default_target: None,
        },
        ScribeProfile {
            id: "clarify".into(),
            label: "Say it better".into(),
            description: "A clearer, tighter version of what you meant.".into(),
            prompt: format!(
                "Rewrite the transcript to say the same thing more clearly and concisely, in the first person, keeping \
                 the tone. {SHARED_RULES}"
            ),
            builtin: true,
            default_target: None,
        },
        ScribeProfile {
            id: "summary".into(),
            label: "Summary".into(),
            description: "A two- or three-sentence TL;DR.".into(),
            prompt: format!("Summarise the transcript in two or three sentences. {SHARED_RULES}"),
            builtin: true,
            default_target: None,
        },
    ]
}

/// Built-in Anvil Serving rewrite targets matching Scribe's router aliases.
pub fn builtin_targets() -> Vec<ModelTarget> {
    vec![
        ModelTarget {
            id: "voice".into(),
            label: "Voice LLM".into(),
            detail: "Fast instruct model on Anvil Serving".into(),
            model: "llm.voice".into(),
            provider: ModelProvider::AnvilServing,
            endpoint_url: String::new(),
            credential_ref: String::new(),
            builtin: true,
        },
        ModelTarget {
            id: "primary".into(),
            label: "Primary".into(),
            detail: "Largest local model on Anvil Serving".into(),
            model: "llm.primary".into(),
            provider: ModelProvider::AnvilServing,
            endpoint_url: String::new(),
            credential_ref: String::new(),
            builtin: true,
        },
        ModelTarget {
            id: "secondary".into(),
            label: "Secondary".into(),
            detail: "Secondary local model on Anvil Serving".into(),
            model: "llm.secondary".into(),
            provider: ModelProvider::AnvilServing,
            endpoint_url: String::new(),
            credential_ref: String::new(),
            builtin: true,
        },
    ]
}

pub fn is_builtin_profile_id(id: &str) -> bool {
    matches!(
        id,
        "note" | "email" | "message" | "technical-doc" | "minutes" | "tasks" | "clarify" | "summary"
    )
}

pub fn is_builtin_target_id(id: &str) -> bool {
    matches!(id, "voice" | "primary" | "secondary")
}

/// Validates a Scribe profile/target slug (`^[a-z0-9][a-z0-9_-]{0,31}$`).
pub fn is_valid_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// The standalone service also assigns custom profiles a 32-digit hex suffix.
pub fn is_profile_preference_id(id: &str) -> bool {
    is_valid_slug(id) || id.strip_prefix("custom-").is_some_and(|suffix| {
        suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// Turns a display label into a valid Scribe profile slug, or `"custom-profile"`.
pub fn slugify_profile_label(label: &str) -> String {
    let lower = label.trim().to_ascii_lowercase();
    let mut cleaned = String::new();
    let mut prev_hyphen = false;

    for ch in lower.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            cleaned.push(ch);
            prev_hyphen = false;
        } else if ch == '-' || !cleaned.is_empty() {
            if !prev_hyphen {
                cleaned.push('-');
                prev_hyphen = true;
            }
        }
    }

    let trimmed = cleaned
        .trim_start_matches(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .trim_end_matches(['-', '_']);

    let truncated: String = trimmed.chars().take(32).collect();
    let final_slug = truncated.trim_end_matches(['-', '_']).to_string();

    if is_valid_slug(&final_slug) {
        final_slug
    } else {
        "custom-profile".to_string()
    }
}

/// Checks whether a string is a valid `http://` or `https://` URL with a non-empty host.
pub fn is_valid_http_url(value: &str) -> bool {
    let trimmed = value.trim();
    let rest = if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    if rest.is_empty() || rest.chars().any(char::is_whitespace) {
        return false;
    }
    let host_part = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_part.split(':').next().unwrap_or("");
    !host.is_empty()
}

/// Exact UTF-8 byte length of a string.
pub fn utf8_byte_len(value: &str) -> usize {
    value.len()
}

/// Deterministic offline synthetic fixture rewrite: collapses whitespace runs and trims.
pub fn fixture_rewrite(transcript: &str) -> String {
    transcript
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Formats an integer byte count with US thousands separators (e.g. `16,384`).
pub fn format_bytes(bytes: usize) -> String {
    let digits = bytes.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

/// Concise human-friendly relative timestamp for compact History rows.
pub fn format_relative_time(timestamp_ms: u64, now_ms: u64) -> String {
    let diff_secs = now_ms.saturating_sub(timestamp_ms) / 1000;
    if diff_secs < 45 {
        "Just now".to_string()
    } else if diff_secs < 3600 {
        format!("{}m ago", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("{}h ago", diff_secs / 3600)
    } else {
        format!("{}d ago", diff_secs / 86_400)
    }
}

/// One completed rewrite attached to a memo. Multiple outputs coexist beside the transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoOutput {
    pub id: String,
    pub job_id: String,
    pub draft_handle: String,
    pub profile_id: String,
    pub profile_label: String,
    pub target_id: String,
    pub target_label: String,
    pub target_model: String,
    pub steering: String,
    pub mode: RouteMode,
    pub identity: String,
    pub text: String,
    pub source_revision: u64,
    pub steering_revision: u64,
    pub created_at: u64,
}

impl MemoOutput {
    /// Compact notebook page tab label distinguishing profile + model target (e.g. `Email · llm.voice`).
    pub fn tab_label(&self) -> String {
        if self.mode == RouteMode::ClientSubmittedLiveDraft {
            format!("{} \u{00b7} {}", self.profile_label, self.mode.label())
        } else {
            format!("{} \u{00b7} {}", self.profile_label, self.target_model)
        }
    }
}

/// One memo in the desktop workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoRecord {
    pub id: String,
    /// Server-assigned memo ID once synced with an Anvil Scribe v3 server (`None` while local/offline).
    pub remote_id: Option<String>,
    /// Last confirmed server transcript revision for optimistic concurrency (`PATCH /transcript`, `POST /process`).
    pub remote_revision: u64,
    pub origin: MemoOrigin,
    pub training_policy: TrainingPolicy,
    pub created_at: u64,
    pub updated_at: u64,
    /// First captured transcript (preserved beside edits).
    pub raw_transcript: String,
    /// Editable working transcript.
    pub transcript: String,
    /// Optional freeform steering entered by the user.
    pub steering: String,
    /// Selected profile ID, or [`FREEFORM_PROFILE_ID`] when sending steering verbatim.
    pub selected_profile_id: String,
    pub source_revision: u64,
    pub steering_revision: u64,
    pub outputs: Vec<MemoOutput>,
    pub active_output_id: Option<String>,
}

impl MemoRecord {
    pub fn empty(id: impl Into<String>, now: u64, origin: MemoOrigin) -> Self {
        Self {
            id: id.into(),
            remote_id: None,
            remote_revision: 0,
            origin,
            training_policy: origin.training_policy(),
            created_at: now,
            updated_at: now,
            raw_transcript: String::new(),
            transcript: String::new(),
            steering: String::new(),
            selected_profile_id: FREEFORM_PROFILE_ID.to_string(),
            source_revision: 0,
            steering_revision: 0,
            outputs: Vec::new(),
            active_output_id: None,
        }
    }

    pub fn is_blank(&self) -> bool {
        self.transcript.trim().is_empty()
            && self.steering.trim().is_empty()
            && self.outputs.is_empty()
            && self.origin == MemoOrigin::DesktopTyped
    }

    /// True when device vendor terms permanently exclude the memo from evaluation or training.
    pub fn is_training_excluded(&self) -> bool {
        self.origin == MemoOrigin::Glasses
            || self.training_policy == TrainingPolicy::ExcludedDeviceTerms
    }

    pub fn active_output(&self) -> Option<&MemoOutput> {
        if self.outputs.is_empty() {
            return None;
        }
        if let Some(id) = self.active_output_id.as_deref() {
            if let Some(found) = self.outputs.iter().find(|o| o.id == id) {
                return Some(found);
            }
        }
        self.outputs.last()
    }

    pub fn output_is_stale(&self, output: &MemoOutput) -> bool {
        output.source_revision != self.source_revision
            || output.steering_revision != self.steering_revision
    }

    /// Concise 1-line truncated snippet for History table rows.
    pub fn snippet(&self, max_chars: usize) -> String {
        let compact = self
            .transcript
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if compact.is_empty() {
            return "Untitled memo".to_string();
        }
        if compact.chars().count() <= max_chars {
            compact
        } else {
            let truncated: String = compact.chars().take(max_chars.saturating_sub(1)).collect();
            format!("{}\u{2026}", truncated.trim_end())
        }
    }

    /// Distinct profile labels generated on this memo, preserving first-seen order.
    pub fn generated_profile_labels(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut labels = Vec::new();
        for out in &self.outputs {
            if seen.insert(out.profile_label.clone()) {
                labels.push(out.profile_label.clone());
            }
        }
        labels
    }
}

/// Reasons a rewrite cannot be dispatched yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RewriteBlocker {
    Pending,
    Recording,
    UploadingAudio,
    UnresolvedOutcome,
    EmptyTranscript,
    TranscriptTooLarge,
    SteeringTooLarge,
    ProfileUnavailable,
    TargetUnavailable,
    MemoNotFound,
}

impl RewriteBlocker {
    pub fn message(self) -> &'static str {
        match self {
            Self::Pending => "Rewriting. You can keep editing.",
            Self::Recording => "Recording in progress. Stop or cancel to rewrite.",
            Self::UploadingAudio => "Uploading and transcribing audio\u{2026}",
            Self::UnresolvedOutcome => {
                "New rewrites on this memo are paused because an earlier remote outcome is unknown. Use Reconcile."
            }
            Self::EmptyTranscript => "Type a transcript to rewrite.",
            Self::TranscriptTooLarge => {
                "The transcript is over this route\u{2019}s size limit. Shorten it to rewrite."
            }
            Self::SteeringTooLarge => {
                "Steering is over this route\u{2019}s size limit. Shorten it to rewrite."
            }
            Self::ProfileUnavailable => {
                "The selected profile is unavailable. Choose a profile before rewriting."
            }
            Self::TargetUnavailable => {
                "The selected model is unavailable. Choose a model before rewriting."
            }
            Self::MemoNotFound => "Memo not found.",
        }
    }

    pub fn is_warning(self) -> bool {
        matches!(
            self,
            Self::UnresolvedOutcome
                | Self::TranscriptTooLarge
                | Self::SteeringTooLarge
                | Self::ProfileUnavailable
                | Self::TargetUnavailable
                | Self::MemoNotFound
        )
    }
}

/// Live connection state to an optional remote Anvil Scribe v3 server.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RemoteConnectionStatus {
    #[default]
    Offline,
    Connecting {
        server_url: String,
    },
    Connected {
        server_url: String,
    },
    Error {
        message: String,
    },
}

impl RemoteConnectionStatus {
    pub fn is_connected(&self) -> bool {
        matches!(self, Self::Connected { .. })
    }

    pub fn connected_url(&self) -> Option<&str> {
        match self {
            Self::Connected { server_url } => Some(server_url.as_str()),
            _ => None,
        }
    }
}

/// Remote `/process` job whose outcome became unknown due to timeout or dropped connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnresolvedJob {
    pub memo_id: String,
    pub remote_memo_id: String,
    pub idempotency_key: String,
    pub profile_id: String,
    pub profile_label: String,
    pub target_id: String,
    pub target_label: String,
    pub target_model: String,
    pub steering: String,
    pub source_revision: u64,
    pub steering_revision: u64,
    /// Present only for a live-draft commit, which is reconciled by idempotent replay
    /// rather than the normal asynchronous rewrite-job endpoint.
    pub live_draft_request: Option<LiveDraftCommit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveDraftCommit {
    pub draft: String,
    pub expected_memo_revision: u64,
    pub client_revision: u64,
}

/// Live voice recording and streaming transcript preview state.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RecordingState {
    #[default]
    Idle,
    Recording {
        elapsed_ms: u64,
        tick_index: usize,
        prior_transcript: String,
        /// Disjoint transcript segments accepted from the preview route.
        live_preview: String,
        /// The formatted text currently visible in the Source editor.
        live_draft: String,
        accepted_preview_revision: u64,
        consecutive_preview_failures: u8,
        /// Optional live RMS meter levels (`0..=100` per bar) from native microphone capture.
        live_levels_pct: Option<[u8; 4]>,
    },
}

/// Formats elapsed milliseconds as `m:ss` (e.g. `0:04`).
pub fn format_elapsed_mm_ss(elapsed_ms: u64) -> String {
    let total_secs = elapsed_ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}

/// Snapshot of an in-flight synthetic rewrite request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRewrite {
    pub job_id: String,
    pub memo_id: String,
    pub profile_id: String,
    pub profile_label: String,
    pub target_id: String,
    pub target_label: String,
    pub target_model: String,
    pub transcript: String,
    pub user_steering: String,
    pub source_revision: u64,
    pub steering_revision: u64,
}

/// Loaded synthetic sample WAV audio attached to the Compose session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampleAudio {
    pub label: String,
    pub duration_ms: u32,
}

/// Waiting transcript produced by sample audio when the editor already contains text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateTranscript {
    pub mode: RouteMode,
    pub identity: String,
    pub text: String,
}

/// Status notice kinds for the Compose source status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
    Info,
    Success,
    Warning,
}

/// In-memory session state for the Anvil Scribe desktop studio.
#[derive(Clone, Debug)]
pub struct WorkspaceState {
    pub memos: Vec<MemoRecord>,
    pub active_memo_id: String,
    pub custom_profiles: Vec<ScribeProfile>,
    /// Optional preferred default model target IDs assigned to read-only built-in profiles.
    pub builtin_default_targets: HashMap<String, String>,
    pub settings: ScribeSettings,
    /// Live remote connection state (strictly `Offline` at launch).
    pub connection_status: RemoteConnectionStatus,
    /// Server-published targets hydrated while connected.
    pub remote_targets: Vec<ModelTarget>,
    /// Whether the current connection has supplied a target catalog, including an empty one.
    pub remote_target_catalog_hydrated: bool,
    /// Server URL for which the user explicitly approved sending transcripts in this session.
    pub remote_send_confirmed_url: Option<String>,
    /// Per-memo unknown-outcome reconciliation gates (keyed by local memo ID).
    pub unresolved_jobs: HashMap<String, UnresolvedJob>,
    /// Active model target selected in Compose (tracks profile default; overridable per run).
    pub compose_target_id: String,
    /// Last profile deliberately selected for a new Compose memo on this device.
    pub last_compose_profile_id: String,
    /// Last deliberately selected model target for each Compose profile on this device.
    ///
    /// IDs are retained even while a remote catalog is unavailable, so reconnecting cannot
    /// silently replace a deliberate choice with the first published target.
    pub last_compose_target_ids: HashMap<String, String>,
    pub search_query: String,
    pub last_error: Option<String>,
    pub pending_rewrite: Option<PendingRewrite>,
    pub audio_upload_in_flight: bool,
    pub recording: RecordingState,
    pub sample_audio: Option<SampleAudio>,
    pub candidate_transcript: Option<CandidateTranscript>,
    pub status_notice: Option<(StatusTone, String)>,
    next_id: u64,
}

impl WorkspaceState {
    pub fn new(now: u64) -> Self {
        let initial_id = "memo-1".to_string();
        let first = MemoRecord::empty(initial_id.clone(), now, MemoOrigin::DesktopTyped);
        let settings = ScribeSettings::default();
        let compose_target_id = settings.default_target_id.clone();
        Self {
            memos: vec![first],
            active_memo_id: initial_id,
            custom_profiles: Vec::new(),
            builtin_default_targets: HashMap::new(),
            settings,
            connection_status: RemoteConnectionStatus::Offline,
            remote_targets: Vec::new(),
            remote_target_catalog_hydrated: false,
            remote_send_confirmed_url: None,
            unresolved_jobs: HashMap::new(),
            compose_target_id,
            last_compose_profile_id: FREEFORM_PROFILE_ID.to_string(),
            last_compose_target_ids: HashMap::new(),
            search_query: String::new(),
            last_error: None,
            pending_rewrite: None,
            audio_upload_in_flight: false,
            recording: RecordingState::Idle,
            sample_audio: None,
            candidate_transcript: None,
            status_notice: None,
            next_id: 2,
        }
    }

    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }

    pub fn all_profiles(&self) -> Vec<ScribeProfile> {
        let mut list: Vec<ScribeProfile> = builtin_profiles()
            .into_iter()
            .map(|mut p| {
                p.default_target = self.builtin_default_targets.get(&p.id).cloned();
                p
            })
            .collect();
        list.extend(self.custom_profiles.iter().cloned());
        list
    }

    pub fn all_targets(&self) -> Vec<ModelTarget> {
        let mut list = if self.remote_target_catalog_hydrated {
            self.remote_targets.clone()
        } else {
            builtin_targets()
        };
        for custom in &self.settings.custom_targets {
            if !list.iter().any(|t| t.id == custom.id) {
                list.push(custom.clone());
            }
        }
        list
    }

    pub fn is_remote_connected(&self) -> bool {
        self.connection_status.is_connected()
    }

    pub fn connected_server_url(&self) -> Option<&str> {
        self.connection_status.connected_url()
    }

    /// True when connected to a remote server and the user has not yet explicitly approved
    /// sending transcripts to this server during the current session.
    pub fn needs_first_send_confirmation(&self) -> bool {
        let Some(url) = self.connected_server_url() else {
            return false;
        };
        self.remote_send_confirmed_url.as_deref() != Some(url)
    }

    pub fn confirm_remote_send(&mut self) {
        if let Some(url) = self.connected_server_url().map(str::to_string) {
            self.remote_send_confirmed_url = Some(url);
        }
    }

    pub fn server_changed(&self, server_url: &str) -> bool {
        self.connection_status
            .connected_url()
            .unwrap_or(&self.settings.server_url)
            .trim_end_matches('/') != server_url.trim_end_matches('/')
    }

    pub fn set_connection_connecting(&mut self, server_url: String) {
        // Retain the last successful binding until sync can retire the old session.
        self.connection_status = RemoteConnectionStatus::Connecting { server_url };
        self.last_error = None;
    }

    fn clear_remote_target_preferences(&mut self) {
        self.last_compose_target_ids.clear();
        self.builtin_default_targets.clear();
        self.settings.default_target_id = DEFAULT_TARGET_ID.to_string();
        self.settings.default_target_is_explicit = false;
    }

    pub fn set_connection_error(&mut self, message: String) {
        self.connection_status = RemoteConnectionStatus::Error {
            message: message.clone(),
        };
        self.last_error = Some(message);
    }

    pub fn set_server_auth_ref(&mut self, raw_ref: &str) -> Result<String, &'static str> {
        let valid = validate_credential_ref(raw_ref)?;
        self.settings.server_auth_ref = valid.clone();
        Ok(valid)
    }

    pub fn disconnect_remote(&mut self) {
        self.connection_status = RemoteConnectionStatus::Offline;
        self.settings.connection_mode = ConnectionMode::Offline;
        self.remote_targets.clear();
        self.remote_target_catalog_hydrated = false;
        self.remote_send_confirmed_url = None;
        self.pending_rewrite = None;
        self.audio_upload_in_flight = false;
        self.unresolved_jobs.clear();
        self.last_error = None;
        let active_prof = self.active_memo().selected_profile_id.clone();
        self.compose_target_id = self.preferred_target_id_for_profile(&active_prof);
    }

    /// Hydrates targets, profiles, and memos fetched from a connected Anvil Scribe v3 server.
    pub fn apply_remote_sync(
        &mut self,
        server_url: String,
        targets: Vec<ModelTarget>,
        profiles: Vec<ScribeProfile>,
        memos: Vec<MemoRecord>,
        now: u64,
    ) {
        let switched_server = self.server_changed(&server_url);
        if switched_server {
            self.remote_send_confirmed_url = None;
            self.unresolved_jobs.clear();
            self.pending_rewrite = None;
            self.audio_upload_in_flight = false;
            // Target identifiers are meaningful only to the server that supplied them.
            // Do not carry an implicit old-server choice into a different catalog.
            self.clear_remote_target_preferences();
        }
        self.settings.connection_mode = ConnectionMode::Scribe;
        self.settings.server_url = server_url.clone();
        self.connection_status = RemoteConnectionStatus::Connected { server_url };
        self.last_error = None;

        self.remote_targets = targets;
        self.remote_target_catalog_hydrated = true;
        // The client puts the server's declared default first. An explicitly saved
        // choice remains selected even while that target is unavailable.
        if !self.settings.default_target_is_explicit {
            if let Some(target) = self.remote_targets.first() {
                self.settings.default_target_id = target.id.clone();
            }
        }

        self.builtin_default_targets.clear();
        let mut next_custom = Vec::new();
        for p in profiles {
            if is_builtin_profile_id(&p.id) {
                if let Some(tid) = p.default_target {
                    self.builtin_default_targets.insert(p.id, tid);
                }
            } else {
                next_custom.push(ScribeProfile {
                    builtin: false,
                    ..p
                });
            }
        }
        self.custom_profiles = next_custom;
        // Only a successful full catalog refresh retires other devices' deletions.
        // Keep preferences for missing models on profiles that still exist.
        self.last_compose_target_ids.retain(|id, _| {
            id == FREEFORM_PROFILE_ID
                || is_builtin_profile_id(id)
                || self.custom_profiles.iter().any(|profile| profile.id == *id)
        });

        // Sync must not replace an empty Compose draft with the newest item in History.
        let active = self.active_memo();
        let active_remote = active.remote_id.clone();
        let active_profile = active.selected_profile_id.clone();
        let mut merged: Vec<MemoRecord> = self
            .memos
            .iter()
            .filter(|m| m.remote_id.is_none() && (m.id == self.active_memo_id || !m.is_blank()))
            .cloned()
            .collect();
        for mut rm in memos {
            if !switched_server && active_remote.is_some() && rm.remote_id == active_remote {
                rm.selected_profile_id = active_profile.clone();
                self.active_memo_id = rm.id.clone();
            }
            // Enforce fail-closed Glasses provenance regardless of server fields.
            if rm.origin == MemoOrigin::Glasses
                || rm.training_policy == TrainingPolicy::ExcludedDeviceTerms
            {
                rm.training_policy = TrainingPolicy::ExcludedDeviceTerms;
            }
            if !merged.iter().any(|existing| existing.id == rm.id) {
                merged.push(rm);
            }
        }
        if merged.is_empty() {
            let id = self.alloc_id("memo");
            merged.push(MemoRecord::empty(id, now, MemoOrigin::DesktopTyped));
        }
        merged.truncate(MAX_SESSION_MEMOS);
        self.memos = merged;
        if !self.memos.iter().any(|m| m.id == self.active_memo_id) {
            self.active_memo_id = self.memos[0].id.clone();
        }
        if self.active_memo().is_blank() {
            self.apply_last_compose_selection(now);
        } else {
            let active_prof = self.active_memo().selected_profile_id.clone();
            self.compose_target_id = self.preferred_target_id_for_profile(&active_prof);
        }
    }

    pub fn apply_remote_memo_sync(
        &mut self,
        local_memo_id: &str,
        remote_id: String,
        remote_revision: u64,
    ) {
        if let Some(memo) = self.memos.iter_mut().find(|m| m.id == local_memo_id) {
            memo.remote_id = Some(remote_id);
            memo.remote_revision = remote_revision;
        }
    }

    pub fn mark_job_unresolved(&mut self, expected_job_id: Option<&str>, job: UnresolvedJob) {
        if let Some(expected) = expected_job_id {
            if self
                .pending_rewrite
                .as_ref()
                .is_some_and(|p| p.job_id == expected)
            {
                self.pending_rewrite = None;
            }
        }
        let memo_id = job.memo_id.clone();
        self.unresolved_jobs.insert(memo_id, job);
        self.status_notice = Some((
            StatusTone::Warning,
            "Outcome unknown: connection dropped or timed out mid-rewrite. Use Reconcile."
                .to_string(),
        ));
    }

    pub fn clear_unresolved_job(&mut self, memo_id: &str) -> Option<UnresolvedJob> {
        self.unresolved_jobs.remove(memo_id)
    }

    pub fn unresolved_job_for(&self, memo_id: &str) -> Option<&UnresolvedJob> {
        self.unresolved_jobs.get(memo_id)
    }

    pub fn fail_pending_rewrite(&mut self, job_id: &str, tone: StatusTone, message: String) -> bool {
        if !self
            .pending_rewrite
            .as_ref()
            .is_some_and(|p| p.job_id == job_id)
        {
            return false;
        }
        self.pending_rewrite = None;
        self.status_notice = Some((tone, message));
        true
    }

    /// Commits a server-verified output onto the target memo and clears matching pending/unresolved gates.
    pub fn record_remote_output(
        &mut self,
        expected_job_id: Option<&str>,
        memo_id: &str,
        output: MemoOutput,
        remote_memo_id: Option<String>,
        remote_revision: Option<u64>,
        now: u64,
    ) {
        if let Some(expected) = expected_job_id {
            if self
                .pending_rewrite
                .as_ref()
                .is_some_and(|p| p.job_id == expected)
            {
                self.pending_rewrite = None;
            }
        }
        self.unresolved_jobs.remove(memo_id);
        if let Some(memo) = self.memos.iter_mut().find(|m| m.id == memo_id) {
            if let Some(rid) = remote_memo_id {
                memo.remote_id = Some(rid);
            }
            if let Some(rev) = remote_revision {
                memo.remote_revision = rev;
            }
            if !memo.outputs.iter().any(|existing| existing.id == output.id) {
                memo.outputs.push(output.clone());
            }
            memo.active_output_id = Some(output.id);
            memo.updated_at = now;
        }
        self.status_notice = None;
    }

    /// Adopts the server-assigned ID for a newly created custom profile so subsequent
    /// edits, target updates, and deletes reference the exact remote profile ID.
    pub fn rekey_custom_profile(&mut self, local_id: &str, remote_id: &str) -> bool {
        if !is_profile_preference_id(remote_id)
            || is_builtin_profile_id(remote_id)
            || remote_id == FREEFORM_PROFILE_ID
            || self.custom_profiles.iter().any(|p| p.id == remote_id && p.id != local_id)
        {
            return false;
        }
        let Some(profile) = self.custom_profiles.iter_mut().find(|p| p.id == local_id) else {
            return false;
        };
        profile.id = remote_id.to_string();
        if self.last_compose_profile_id == local_id {
            self.last_compose_profile_id = remote_id.to_string();
        }
        if let Some(target_id) = self.last_compose_target_ids.remove(local_id) {
            self.last_compose_target_ids.insert(remote_id.to_string(), target_id);
        }
        for memo in &mut self.memos {
            if memo.selected_profile_id == local_id {
                memo.selected_profile_id = remote_id.to_string();
            }
        }
        true
    }

    pub fn find_profile(&self, profile_id: &str) -> Option<ScribeProfile> {
        if profile_id == FREEFORM_PROFILE_ID {
            return None;
        }
        self.all_profiles().into_iter().find(|p| p.id == profile_id)
    }

    pub fn selected_profile_is_available(&self) -> bool {
        let profile_id = &self.active_memo().selected_profile_id;
        profile_id == FREEFORM_PROFILE_ID || self.find_profile(profile_id).is_some()
    }

    pub fn find_target(&self, target_id: &str) -> Option<ModelTarget> {
        self.all_targets().into_iter().find(|t| t.id == target_id)
    }

    /// An empty or incomplete catalog cannot supply a model for History or Settings.
    pub fn default_target(&self) -> Option<ModelTarget> {
        self.find_target(&self.settings.default_target_id)
    }

    pub fn effective_target_for_profile(&self, profile_id: &str) -> Option<ModelTarget> {
        self.find_target(&self.configured_target_id_for_profile(profile_id))
    }

    fn configured_target_id_for_profile(&self, profile_id: &str) -> String {
        self.find_profile(profile_id)
            .and_then(|profile| profile.default_target)
            .unwrap_or_else(|| self.settings.default_target_id.clone())
    }

    fn preferred_target_id_for_profile(&self, profile_id: &str) -> String {
        self.last_compose_target_ids
            .get(profile_id)
            .cloned()
            .unwrap_or_else(|| self.configured_target_id_for_profile(profile_id))
    }

    fn remembered_profile_is_available(&self) -> bool {
        self.last_compose_profile_id == FREEFORM_PROFILE_ID
            || self.find_profile(&self.last_compose_profile_id).is_some()
    }

    fn apply_last_compose_selection(&mut self, now: u64) {
        let profile_id = if self.remembered_profile_is_available() {
            self.last_compose_profile_id.clone()
        } else {
            FREEFORM_PROFILE_ID.to_string()
        };
        let target_id = self.preferred_target_id_for_profile(&profile_id);
        let memo = self.active_memo_mut();
        memo.selected_profile_id = profile_id;
        memo.updated_at = now;
        self.compose_target_id = target_id;
    }

    /// Restores local, non-content Compose choices from persisted device preferences.
    pub fn restore_compose_selection(
        &mut self,
        profile_id: &str,
        target_ids: HashMap<String, String>,
        now: u64,
    ) {
        self.last_compose_profile_id = profile_id.to_string();
        self.last_compose_target_ids = target_ids;
        self.apply_last_compose_selection(now);
    }

    /// Returns the deliberately selected Compose target only when it is available.
    pub fn selected_compose_target(&self) -> Option<ModelTarget> {
        self.find_target(&self.compose_target_id)
    }

    pub fn active_memo(&self) -> &MemoRecord {
        self.memos
            .iter()
            .find(|m| m.id == self.active_memo_id)
            .unwrap_or_else(|| self.memos.first().expect("workspace always has one memo"))
    }

    fn active_memo_mut(&mut self) -> &mut MemoRecord {
        let active_id = self.active_memo_id.clone();
        if let Some(idx) = self.memos.iter().position(|m| m.id == active_id) {
            &mut self.memos[idx]
        } else {
            &mut self.memos[0]
        }
    }

    pub fn is_recording(&self) -> bool {
        matches!(self.recording, RecordingState::Recording { .. })
    }

    pub fn recording_elapsed_label(&self) -> Option<String> {
        match &self.recording {
            RecordingState::Idle => None,
            RecordingState::Recording { elapsed_ms, .. } => Some(format_elapsed_mm_ss(*elapsed_ms)),
        }
    }

    /// 4-bar animated waveform heights (`0.18..=1.0`) for the active REC indicator.
    ///
    /// Uses live RMS levels when capturing from a native microphone, falling back to
    /// deterministic animated bars in offline synthetic mode.
    pub fn recording_waveform_levels(&self) -> [f32; 4] {
        let (tick, live) = match &self.recording {
            RecordingState::Idle => return [0.25, 0.25, 0.25, 0.25],
            RecordingState::Recording {
                tick_index,
                live_levels_pct,
                ..
            } => (*tick_index, *live_levels_pct),
        };
        if let Some(pct) = live {
            return [
                (pct[0] as f32 / 100.0).clamp(0.18, 1.0),
                (pct[1] as f32 / 100.0).clamp(0.18, 1.0),
                (pct[2] as f32 / 100.0).clamp(0.18, 1.0),
                (pct[3] as f32 / 100.0).clamp(0.18, 1.0),
            ];
        }
        const FRAMES: [[f32; 4]; 6] = [
            [0.35, 0.85, 0.55, 0.30],
            [0.65, 0.45, 0.95, 0.50],
            [0.90, 0.70, 0.40, 0.80],
            [0.45, 1.00, 0.65, 0.40],
            [0.75, 0.50, 0.85, 0.95],
            [0.30, 0.60, 0.45, 0.70],
        ];
        FRAMES[tick % FRAMES.len()]
    }

    pub fn recording_pulse_bright(&self) -> bool {
        match &self.recording {
            RecordingState::Idle => false,
            RecordingState::Recording { tick_index, .. } => tick_index % 2 == 0,
        }
    }

    pub fn workspace_locked(&self) -> bool {
        self.pending_rewrite.is_some() || self.is_recording() || self.audio_upload_in_flight
    }

    pub fn active_transcript_bytes(&self) -> usize {
        utf8_byte_len(&self.active_memo().transcript)
    }

    /// A preset is already resolved by the server. Only user instructions count.
    pub fn active_steering_bytes(&self) -> usize {
        utf8_byte_len(self.active_memo().steering.trim())
    }

    pub fn rewrite_blocker(&self) -> Option<RewriteBlocker> {
        let memo = self.active_memo();
        self.rewrite_blocker_for(memo, &memo.selected_profile_id, &memo.steering)
            .or_else(|| {
                self.find_target(&self.compose_target_id)
                    .is_none()
                    .then_some(RewriteBlocker::TargetUnavailable)
            })
    }

    pub fn rewrite_blocker_for(
        &self,
        memo: &MemoRecord,
        profile_id: &str,
        user_steering: &str,
    ) -> Option<RewriteBlocker> {
        if self.pending_rewrite.is_some() {
            return Some(RewriteBlocker::Pending);
        }
        if self.is_recording() {
            return Some(RewriteBlocker::Recording);
        }
        if self.audio_upload_in_flight {
            return Some(RewriteBlocker::UploadingAudio);
        }
        if self.unresolved_jobs.contains_key(&memo.id) {
            return Some(RewriteBlocker::UnresolvedOutcome);
        }
        if profile_id != FREEFORM_PROFILE_ID && self.find_profile(profile_id).is_none() {
            return Some(RewriteBlocker::ProfileUnavailable);
        }
        if memo.transcript.trim().is_empty() {
            return Some(RewriteBlocker::EmptyTranscript);
        }
        if utf8_byte_len(&memo.transcript) > FIXTURE_LIMITS.transcript_bytes {
            return Some(RewriteBlocker::TranscriptTooLarge);
        }
        if utf8_byte_len(user_steering.trim()) > FIXTURE_LIMITS.steering_bytes {
            return Some(RewriteBlocker::SteeringTooLarge);
        }
        None
    }

    /// Computes the live status icon, tone, and message shown at the bottom of the Source pane.
    pub fn source_status(&self) -> (&'static str, StatusTone, String) {
        if let RecordingState::Recording {
            live_levels_pct, consecutive_preview_failures, ..
        } = &self.recording
        {
            if *consecutive_preview_failures > 0 {
                let message = if self.live_preview_paused() {
                    "Live draft paused. Still recording. Stop to retry the remaining audio."
                } else {
                    "Live draft delayed. Still recording and retrying."
                };
                return ("\u{26a0}", StatusTone::Warning, message.to_string());
            }
            let msg = if live_levels_pct.is_some() {
                "Listening \u{2014} live transcript preview. Stop to keep or Cancel to discard."
            } else {
                "Listening \u{2014} live transcript (synthetic preview). Stop to keep or Cancel to discard."
            };
            return ("\u{25cf}", StatusTone::Warning, msg.to_string());
        }
        if self.pending_rewrite.is_some() {
            return (
                "\u{2026}",
                StatusTone::Info,
                RewriteBlocker::Pending.message().to_string(),
            );
        }
        if let Some((tone, ref msg)) = self.status_notice {
            let icon = match tone {
                StatusTone::Success => "\u{2713}",
                StatusTone::Warning => "\u{26a0}",
                StatusTone::Info => "\u{24d8}",
            };
            return (icon, tone, msg.clone());
        }
        if self.candidate_transcript.is_some() {
            return (
                "\u{24d8}",
                StatusTone::Info,
                "A transcript from the audio is ready. Replace your text with it, or keep your text."
                    .to_string(),
            );
        }
        if let Some(blocker) = self.rewrite_blocker() {
            let (icon, tone) = if blocker.is_warning() {
                ("\u{26a0}", StatusTone::Warning)
            } else {
                ("\u{24d8}", StatusTone::Info)
            };
            return (icon, tone, blocker.message().to_string());
        }
        let memo = self.active_memo();
        if let Some(out) = memo.active_output() {
            if !memo.output_is_stale(out) {
                return (
                    "\u{2713}",
                    StatusTone::Success,
                    "Notebook updated.".to_string(),
                );
            }
        }
        (
            "\u{24d8}",
            StatusTone::Info,
            "Ready to rewrite.".to_string(),
        )
    }

    // -----------------------------------------------------------------------
    // Memo operations

    /// Non-destructive Compose stage clear.
    ///
    /// If the active memo holds recorded/imported audio, saved outputs, or non-empty
    /// text worth preserving in History, starts a fresh blank memo while preserving
    /// the prior memo in History. If the active memo is already blank scratch with
    /// no audio or outputs, resets it in place without cluttering History.
    pub fn clear_compose(&mut self, now: u64) {
        if self.workspace_locked() {
            return;
        }
        let current = self.active_memo();
        let worth_preserving = !current.is_blank() || self.sample_audio.is_some();

        if worth_preserving {
            let id = self.alloc_id("memo");
            let fresh = MemoRecord::empty(id.clone(), now, MemoOrigin::DesktopTyped);
            self.memos.insert(0, fresh);
            self.memos.truncate(MAX_SESSION_MEMOS);
            self.active_memo_id = id;
        } else {
            let memo = self.active_memo_mut();
            memo.transcript.clear();
            memo.raw_transcript.clear();
            memo.steering.clear();
            memo.selected_profile_id = FREEFORM_PROFILE_ID.to_string();
            memo.updated_at = now;
        }

        self.apply_last_compose_selection(now);
        self.sample_audio = None;
        self.candidate_transcript = None;
        self.status_notice = None;
        self.last_error = None;
    }

    pub fn new_memo(&mut self, now: u64) {
        self.clear_compose(now);
    }

    pub fn select_memo(&mut self, memo_id: &str) {
        if self.workspace_locked() {
            return;
        }
        if memo_id == self.active_memo_id || !self.memos.iter().any(|m| m.id == memo_id) {
            return;
        }
        self.active_memo_id = memo_id.to_string();
        let prof_id = self.active_memo().selected_profile_id.clone();
        self.compose_target_id = self.preferred_target_id_for_profile(&prof_id);
        self.sample_audio = None;
        self.candidate_transcript = None;
        self.status_notice = None;
        self.last_error = None;
    }

    pub fn delete_memo(&mut self, memo_id: &str, now: u64) {
        if self.workspace_locked() {
            return;
        }
        let prev_len = self.memos.len();
        self.memos.retain(|m| m.id != memo_id);
        if self.memos.len() == prev_len {
            return;
        }
        if self.memos.is_empty() {
            let id = self.alloc_id("memo");
            self.memos
                .push(MemoRecord::empty(id.clone(), now, MemoOrigin::DesktopTyped));
            self.active_memo_id = id;
        } else if self.active_memo_id == memo_id {
            self.active_memo_id = self.memos[0].id.clone();
        }
        let prof_id = self.active_memo().selected_profile_id.clone();
        self.compose_target_id = self.preferred_target_id_for_profile(&prof_id);
        self.sample_audio = None;
        self.candidate_transcript = None;
        self.status_notice = None;
        self.last_error = None;
    }

    /// Deletes a single output page from a memo without deleting the memo or its transcript.
    pub fn delete_output(&mut self, memo_id: &str, output_id: &str) -> bool {
        let Some(memo) = self.memos.iter_mut().find(|m| m.id == memo_id) else {
            return false;
        };
        let Some(pos) = memo.outputs.iter().position(|o| o.id == output_id) else {
            return false;
        };
        memo.outputs.remove(pos);
        if memo.active_output_id.as_deref() == Some(output_id) {
            memo.active_output_id = if memo.outputs.is_empty() {
                None
            } else {
                let next_idx = pos.saturating_sub(1).min(memo.outputs.len() - 1);
                Some(memo.outputs[next_idx].id.clone())
            };
        }
        true
    }

    pub fn update_transcript(&mut self, text: String, now: u64) {
        let memo = self.active_memo_mut();
        if memo.transcript == text {
            return;
        }
        if memo.raw_transcript.is_empty() && !text.trim().is_empty() {
            memo.raw_transcript = text.clone();
        }
        memo.transcript = text;
        memo.source_revision += 1;
        memo.updated_at = now;
        // Glasses provenance is strictly immutable: never alter memo.origin or training_policy here.
        self.status_notice = None;
    }

    pub fn update_steering(&mut self, text: String, now: u64) {
        let memo = self.active_memo_mut();
        if memo.steering == text {
            return;
        }
        memo.steering = text;
        memo.steering_revision += 1;
        memo.updated_at = now;
        self.status_notice = None;
    }

    /// Selects a profile in Compose and restores its last deliberate model selection.
    pub fn select_profile(&mut self, profile_id: &str, now: u64) {
        let valid =
            profile_id == FREEFORM_PROFILE_ID || self.find_profile(profile_id).is_some();
        if !valid {
            return;
        }
        self.compose_target_id = self.preferred_target_id_for_profile(profile_id);
        self.last_compose_profile_id = profile_id.to_string();

        let memo = self.active_memo_mut();
        if memo.selected_profile_id == profile_id {
            return;
        }
        memo.selected_profile_id = profile_id.to_string();
        memo.steering_revision += 1;
        memo.updated_at = now;
        self.status_notice = None;
    }

    /// Remember this model locally without mutating the shared profile or app default.
    pub fn select_compose_target(&mut self, target_id: &str) {
        if self.find_target(target_id).is_some() {
            self.compose_target_id = target_id.to_string();
            let profile_id = self.active_memo().selected_profile_id.clone();
            self.last_compose_profile_id = profile_id.clone();
            self.last_compose_target_ids
                .insert(profile_id, target_id.to_string());
            self.last_error = None;
        }
    }

    /// Updates origin unless the memo is permanently classified as Glasses / excluded.
    pub fn set_memo_origin(&mut self, origin: MemoOrigin, now: u64) {
        let memo = self.active_memo_mut();
        if memo.origin == MemoOrigin::Glasses
            || memo.training_policy == TrainingPolicy::ExcludedDeviceTerms
        {
            memo.origin = MemoOrigin::Glasses;
            memo.training_policy = TrainingPolicy::ExcludedDeviceTerms;
            return;
        }
        memo.origin = origin;
        memo.training_policy = origin.training_policy();
        memo.updated_at = now;
    }

    /// Imports an external memo (such as a smart-glasses memo) with fail-closed provenance.
    #[allow(dead_code)]
    pub fn import_external_memo(
        &mut self,
        id: impl Into<String>,
        origin: MemoOrigin,
        raw_transcript: impl Into<String>,
        created_at: u64,
    ) {
        let id = id.into();
        if self.memos.iter().any(|m| m.id == id) {
            return;
        }
        let raw = raw_transcript.into();
        let memo = MemoRecord {
            id,
            remote_id: None,
            remote_revision: 0,
            origin,
            training_policy: origin.training_policy(),
            created_at,
            updated_at: created_at,
            raw_transcript: raw.clone(),
            transcript: raw,
            steering: String::new(),
            selected_profile_id: FREEFORM_PROFILE_ID.to_string(),
            source_revision: 1,
            steering_revision: 0,
            outputs: Vec::new(),
            active_output_id: None,
        };
        self.memos.insert(0, memo);
        self.memos.truncate(MAX_SESSION_MEMOS);
        self.last_error = None;
    }

    pub fn filtered_memos(&self) -> Vec<&MemoRecord> {
        let q = self.search_query.trim().to_lowercase();
        if q.is_empty() {
            return self.memos.iter().collect();
        }
        self.memos
            .iter()
            .filter(|memo| {
                memo.transcript.to_lowercase().contains(&q)
                    || memo.steering.to_lowercase().contains(&q)
                    || memo.outputs.iter().any(|out| {
                        out.text.to_lowercase().contains(&q)
                            || out.profile_label.to_lowercase().contains(&q)
                            || out.target_model.to_lowercase().contains(&q)
                    })
            })
            .collect()
    }

    // -----------------------------------------------------------------------
    // Live recording & streaming transcript preview

    /// Enters live recording state (offline synthetic preview), snapshotting the prior
    /// transcript so Cancel can restore it.
    pub fn start_recording(&mut self) -> bool {
        if self.workspace_locked() {
            return false;
        }
        let prior_transcript = self.active_memo().transcript.clone();
        self.candidate_transcript = None;
        self.status_notice = None;
        self.recording = RecordingState::Recording {
            elapsed_ms: 0,
            tick_index: 0,
            prior_transcript,
            live_preview: String::new(),
            live_draft: String::new(),
            accepted_preview_revision: 0,
            consecutive_preview_failures: 0,
            live_levels_pct: None,
        };
        true
    }

    /// Enters native live-microphone recording state with live RMS metering enabled from tick 0.
    pub fn start_live_mic_recording(&mut self) -> bool {
        if !self.start_recording() {
            return false;
        }
        if let RecordingState::Recording {
            live_levels_pct, ..
        } = &mut self.recording
        {
            *live_levels_pct = Some([20, 20, 20, 20]);
        }
        true
    }

    /// Restores a previously snapshotted transcript on a specific memo ID.
    pub fn restore_memo_transcript(&mut self, memo_id: &str, prior_transcript: String, now: u64) {
        if let Some(memo) = self.memos.iter_mut().find(|m| m.id == memo_id) {
            if memo.transcript != prior_transcript {
                memo.transcript = prior_transcript;
                memo.source_revision = memo.source_revision.saturating_add(1);
                memo.updated_at = now;
            }
        }
    }

    /// Completes a connected microphone upload by restoring the original memo's
    /// `prior_transcript` before upserting and selecting the server-transcribed memo.
    ///
    /// - If recording started on a blank local memo, restoring `""` discards that blank
    ///   placeholder cleanly so no duplicate preview ghost memo lingers in History.
    /// - If recording started on an existing memo, its original transcript is preserved
    ///   intact in History while the new server memo becomes active in Compose.
    pub fn complete_remote_recording_memo(
        &mut self,
        original_memo_id: &str,
        prior_transcript: String,
        remote_memo: MemoRecord,
        notice: String,
        now: u64,
    ) {
        let keep_current_selection = self.active_memo_id != original_memo_id;
        let selected_before_completion = self.active_memo_id.clone();
        if original_memo_id != remote_memo.id {
            self.restore_memo_transcript(original_memo_id, prior_transcript, now);
            let orig_is_blank_local = self
                .memos
                .iter()
                .find(|m| m.id == original_memo_id)
                .is_some_and(|m| {
                    m.remote_id.is_none()
                        && m.transcript.trim().is_empty()
                        && m.steering.trim().is_empty()
                        && m.outputs.is_empty()
                });
            if orig_is_blank_local {
                self.memos.retain(|m| m.id != original_memo_id);
            }
        }
        self.upsert_remote_memo_and_select(remote_memo, notice);
        if keep_current_selection
            && self.memos.iter().any(|memo| memo.id == selected_before_completion)
        {
            self.active_memo_id = selected_before_completion;
            let profile_id = self.active_memo().selected_profile_id.clone();
            self.compose_target_id = self.preferred_target_id_for_profile(&profile_id);
        }
    }

    /// Updates elapsed duration and live RMS waveform bars during native microphone capture.
    pub fn update_live_recording_meter(&mut self, elapsed_ms: u64, levels: [f32; 4]) -> bool {
        let RecordingState::Recording {
            elapsed_ms: cur_elapsed,
            tick_index,
            live_levels_pct,
            ..
        } = &mut self.recording
        else {
            return false;
        };
        *cur_elapsed = elapsed_ms;
        *tick_index = tick_index.saturating_add(1);
        *live_levels_pct = Some([
            (levels[0].clamp(0.0, 1.0) * 100.0).round() as u8,
            (levels[1].clamp(0.0, 1.0) * 100.0).round() as u8,
            (levels[2].clamp(0.0, 1.0) * 100.0).round() as u8,
            (levels[3].clamp(0.0, 1.0) * 100.0).round() as u8,
        ]);
        true
    }

    /// A failed chunk stays at the cursor. Bound repeat submissions without
    /// skipping any speech. Stop still submits the entire unaccepted tail.
    pub fn live_preview_paused(&self) -> bool {
        matches!(self.recording, RecordingState::Recording {
            consecutive_preview_failures: 3.., ..
        })
    }

    pub fn note_live_preview_failure(&mut self) {
        if let RecordingState::Recording { consecutive_preview_failures, .. } = &mut self.recording {
            *consecutive_preview_failures = consecutive_preview_failures.saturating_add(1);
        }
    }

    /// Returns the current ephemeral formatted draft to send with the next preview segment.
    pub fn live_preview_draft(&self) -> String {
        match &self.recording {
            RecordingState::Recording { live_draft, .. } => live_draft.clone(),
            RecordingState::Idle => String::new(),
        }
    }

    pub fn accepted_live_preview_revision(&self) -> u64 {
        match &self.recording {
            RecordingState::Recording {
                accepted_preview_revision,
                ..
            } => *accepted_preview_revision,
            RecordingState::Idle => 0,
        }
    }

    /// Applies a formatted draft returned by `/v1/memos/preview` exactly once.
    ///
    /// The raw capture remains separate until the complete recording is uploaded, so a
    /// partial preview can never become a memo's preserved raw transcript.
    pub fn set_live_preview_result(
        &mut self,
        transcript_segment: &str,
        draft: &str,
        client_revision: u64,
        now: u64,
    ) -> bool {
        let transcript_segment = transcript_segment.trim();
        let draft = draft.trim();
        let RecordingState::Recording {
            live_preview,
            live_draft,
            accepted_preview_revision,
            consecutive_preview_failures,
            ..
        } = &mut self.recording
        else {
            return false;
        };
        let initial_silence = transcript_segment.is_empty() && draft.is_empty() && live_draft.is_empty();
        if client_revision != accepted_preview_revision.saturating_add(1)
            || (draft.is_empty() && !initial_silence)
        {
            return false;
        }
        if !transcript_segment.is_empty() {
            if !live_preview.is_empty() {
                live_preview.push(' ');
            }
            live_preview.push_str(transcript_segment);
        }
        *live_draft = draft.to_string();
        *accepted_preview_revision = client_revision;
        *consecutive_preview_failures = 0;
        let memo = self.active_memo_mut();
        if memo.transcript != draft {
            memo.transcript = draft.to_string();
            memo.source_revision = memo.source_revision.saturating_add(1);
            memo.updated_at = now;
        }
        true
    }

    /// Applies the latest trailing-window preview transcript returned by `/v1/memos/preview`.
    /// Kept for the plain-transcript preview used by offline fixture tests.
    pub fn set_live_preview_transcript(&mut self, text: &str, now: u64) -> bool {
        let trimmed = text.trim();
        let RecordingState::Recording { live_preview, .. } = &mut self.recording else {
            return false;
        };
        if trimmed.is_empty() {
            return true;
        }
        *live_preview = trimmed.to_string();
        self.update_transcript(trimmed.to_string(), now);
        true
    }

    /// Exits live recording state when handing off captured WAV bytes to `POST /v1/memos`,
    /// returning `(prior_transcript, live_preview)` so error paths can restore cleanly.
    pub fn finish_remote_recording_capture(&mut self) -> Option<(String, String)> {
        let state = std::mem::take(&mut self.recording);
        match state {
            RecordingState::Recording {
                prior_transcript,
                live_preview,
                live_draft,
                ..
            } => Some((prior_transcript, if live_draft.is_empty() { live_preview } else { live_draft })),
            RecordingState::Idle => None,
        }
    }

    /// Inserts or updates a server-transcribed audio memo and selects it in Compose.
    ///
    /// Preserves any previous meaningful memo in History, while discarding an unsynced
    /// blank Compose placeholder so History stays uncluttered.
    pub fn upsert_remote_memo_and_select(&mut self, remote_memo: MemoRecord, notice: String) {
        let active_is_blank_local = self
            .memos
            .iter()
            .find(|m| m.id == self.active_memo_id)
            .is_some_and(|m| {
                m.remote_id.is_none()
                    && m.transcript.trim().is_empty()
                    && m.steering.trim().is_empty()
                    && m.outputs.is_empty()
            });
        if active_is_blank_local && self.active_memo_id != remote_memo.id {
            let old_id = self.active_memo_id.clone();
            self.memos.retain(|m| m.id != old_id);
        }

        let target_id = remote_memo.id.clone();
        let selected_profile = remote_memo.selected_profile_id.clone();
        if let Some(slot) = self.memos.iter_mut().find(|m| {
            m.id == target_id
                || (m.remote_id.is_some() && m.remote_id == remote_memo.remote_id)
        }) {
            *slot = remote_memo;
        } else {
            self.memos.push(remote_memo);
        }
        self.active_memo_id = target_id;
        self.compose_target_id = self.preferred_target_id_for_profile(&selected_profile);
        self.sample_audio = None;
        self.candidate_transcript = None;
        self.status_notice = Some((StatusTone::Success, notice));
    }

    /// Appends a streamed transcript chunk into the active recording preview and updates the
    /// active memo's transcript live. Designed for both offline synthetic ticks and Phase 2
    /// `/v1/memos/preview` streaming chunks.
    pub fn push_live_transcript_chunk(&mut self, chunk: &str, delta_ms: u64, now: u64) -> bool {
        let updated_text = match &mut self.recording {
            RecordingState::Idle => return false,
            RecordingState::Recording {
                elapsed_ms,
                tick_index,
                live_preview,
                ..
            } => {
                *elapsed_ms = elapsed_ms.saturating_add(delta_ms);
                *tick_index = tick_index.saturating_add(1);
                let trimmed = chunk.trim();
                if !trimmed.is_empty() {
                    if !live_preview.is_empty() {
                        live_preview.push(' ');
                    }
                    live_preview.push_str(trimmed);
                }
                live_preview.clone()
            }
        };

        if !updated_text.is_empty() {
            self.update_transcript(updated_text, now);
        }
        true
    }

    /// Advances the offline synthetic live-recording timer and streams the next phrase chunk.
    pub fn tick_synthetic_recording(&mut self, delta_ms: u64, now: u64) -> bool {
        let next_tick = match &self.recording {
            RecordingState::Idle => return false,
            RecordingState::Recording { tick_index, .. } => *tick_index,
        };
        // Stream a new phrase chunk on even ticks (every ~700ms) while animating waveform every tick.
        let chunk = if next_tick % 2 == 0 {
            let chunk_idx = next_tick / 2;
            SYNTHETIC_LIVE_CHUNKS.get(chunk_idx).copied().unwrap_or("")
        } else {
            ""
        };
        self.push_live_transcript_chunk(chunk, delta_ms, now)
    }

    /// Stops live recording, finalizes the streamed transcript into the memo (`DesktopMic`),
    /// and leaves it ready to edit or rewrite immediately.
    pub fn stop_recording(&mut self, now: u64) -> bool {
        let state = std::mem::take(&mut self.recording);
        let RecordingState::Recording {
            prior_transcript,
            live_preview,
            ..
        } = state
        else {
            return false;
        };

        if !live_preview.trim().is_empty() {
            self.update_transcript(live_preview, now);
            self.set_memo_origin(MemoOrigin::DesktopMic, now);
            self.status_notice = Some((
                StatusTone::Success,
                "Recording saved to transcript. Review or rewrite when ready.".to_string(),
            ));
        } else {
            self.update_transcript(prior_transcript, now);
            self.status_notice = Some((
                StatusTone::Info,
                "Recording stopped before speech arrived. Earlier transcript kept.".to_string(),
            ));
        }
        true
    }

    /// Cancels active live recording and restores `prior_transcript` untouched.
    pub fn cancel_recording(&mut self, now: u64) -> bool {
        let state = std::mem::take(&mut self.recording);
        let RecordingState::Recording {
            prior_transcript, ..
        } = state
        else {
            return false;
        };
        self.update_transcript(prior_transcript, now);
        self.status_notice = Some((
            StatusTone::Info,
            "Recording cancelled. Earlier transcript kept.".to_string(),
        ));
        true
    }

    // -----------------------------------------------------------------------
    // Sample audio capture & synthetic transcription

    pub fn load_sample_audio(&mut self, now: u64) {
        self.sample_audio = Some(SampleAudio {
            label: "sample-16k-mono.wav".to_string(),
            duration_ms: 2400,
        });
        self.set_memo_origin(MemoOrigin::DesktopImport, now);
        self.status_notice = None;
    }

    pub fn transcribe_sample_audio(&mut self, now: u64) -> bool {
        if self.sample_audio.is_none() || self.pending_rewrite.is_some() {
            return false;
        }
        if self.candidate_transcript.is_some() {
            return false;
        }
        let existing_empty = self.active_memo().transcript.trim().is_empty();
        if existing_empty {
            self.update_transcript(FIXTURE_TRANSCRIPT.to_string(), now);
            self.status_notice = Some((
                StatusTone::Success,
                "Transcript added from the audio. Review it before you rewrite.".to_string(),
            ));
        } else {
            self.candidate_transcript = Some(CandidateTranscript {
                mode: RouteMode::Fixture,
                identity: FIXTURE_TRANSCRIBE_IDENTITY.to_string(),
                text: FIXTURE_TRANSCRIPT.to_string(),
            });
            self.status_notice = None;
        }
        true
    }

    pub fn accept_candidate(&mut self, now: u64) {
        if let Some(candidate) = self.candidate_transcript.take() {
            self.update_transcript(candidate.text, now);
            self.status_notice = Some((
                StatusTone::Success,
                "Transcript added from the audio. Review it before you rewrite.".to_string(),
            ));
        }
    }

    pub fn keep_existing_transcript(&mut self) {
        if self.candidate_transcript.take().is_some() {
            self.status_notice = None;
        }
    }

    // -----------------------------------------------------------------------
    // Synthetic rewrite, History re-encoding & multi-output management

    /// Begins an in-flight synthetic rewrite job for the active Compose memo.
    pub fn begin_rewrite(&mut self) -> Result<PendingRewrite, RewriteBlocker> {
        let memo_id = self.active_memo_id.clone();
        let profile_id = self.active_memo().selected_profile_id.clone();
        let target_id = self.compose_target_id.clone();
        let steering = self.active_memo().steering.clone();
        self.begin_rewrite_for_memo(&memo_id, &profile_id, &target_id, &steering)
    }

    /// Begins an in-flight synthetic rewrite job for any memo (active Compose or History row).
    pub fn begin_rewrite_for_memo(
        &mut self,
        memo_id: &str,
        profile_id: &str,
        target_id: &str,
        user_steering: &str,
    ) -> Result<PendingRewrite, RewriteBlocker> {
        let Some(memo) = self.memos.iter().find(|m| m.id == memo_id).cloned() else {
            return Err(RewriteBlocker::MemoNotFound);
        };
        if let Some(blocker) = self.rewrite_blocker_for(&memo, profile_id, user_steering) {
            return Err(blocker);
        }
        let Some(target) = self.find_target(target_id) else {
            return Err(RewriteBlocker::TargetUnavailable);
        };
        let profile = self.find_profile(profile_id);
        let job_id = self.alloc_id("job");
        let pending = PendingRewrite {
            job_id,
            memo_id: memo.id,
            profile_id: profile
                .as_ref()
                .map(|p| p.id.clone())
                .unwrap_or_else(|| FREEFORM_PROFILE_ID.to_string()),
            profile_label: profile
                .as_ref()
                .map(|p| p.label.clone())
                .unwrap_or_else(|| "Freeform".to_string()),
            target_id: target.id,
            target_label: target.label,
            target_model: target.model,
            transcript: memo.transcript,
            user_steering: user_steering.to_string(),
            source_revision: memo.source_revision,
            steering_revision: memo.steering_revision,
        };
        self.pending_rewrite = Some(pending.clone());
        self.status_notice = None;
        Ok(pending)
    }

    /// Completes an in-flight synthetic rewrite job if it is still current and not cancelled.
    pub fn complete_rewrite(&mut self, job_id: &str, now: u64) -> Option<MemoOutput> {
        let pending = self.pending_rewrite.as_ref()?;
        if pending.job_id != job_id {
            return None;
        }
        let pending = self.pending_rewrite.take()?;

        let memo_idx = self.memos.iter().position(|m| m.id == pending.memo_id)?;
        if self.memos[memo_idx].source_revision != pending.source_revision
            || self.memos[memo_idx].steering_revision != pending.steering_revision
        {
            self.status_notice = Some((
                StatusTone::Warning,
                "Output not applied because the text changed while it was being written. Your edits and earlier pages are kept."
                    .to_string(),
            ));
            return None;
        }

        let rewritten = fixture_rewrite(&pending.transcript);
        let out_id = format!("out-{}", pending.job_id);
        let handle = format!("draft-{}", pending.job_id);
        let output = MemoOutput {
            id: out_id.clone(),
            job_id: pending.job_id,
            draft_handle: handle,
            profile_id: pending.profile_id,
            profile_label: pending.profile_label,
            target_id: pending.target_id,
            target_label: pending.target_label,
            target_model: pending.target_model,
            steering: pending.user_steering,
            mode: RouteMode::Fixture,
            identity: FIXTURE_IDENTITY.to_string(),
            text: rewritten,
            source_revision: pending.source_revision,
            steering_revision: pending.steering_revision,
            created_at: now,
        };

        let memo = &mut self.memos[memo_idx];
        memo.outputs.push(output.clone());
        memo.active_output_id = Some(out_id);
        memo.updated_at = now;
        self.status_notice = None;
        Some(output)
    }

    /// Immediately re-encodes any memo (including historical memos) with the chosen profile
    /// and model target, appending a fresh output while preserving all prior outputs.
    pub fn reencode_memo(
        &mut self,
        memo_id: &str,
        profile_id: &str,
        target_id: &str,
        steering: &str,
        now: u64,
    ) -> Result<MemoOutput, RewriteBlocker> {
        let pending = self.begin_rewrite_for_memo(memo_id, profile_id, target_id, steering)?;
        self.complete_rewrite(&pending.job_id, now)
            .ok_or(RewriteBlocker::MemoNotFound)
    }

    /// Cancels any active in-flight rewrite while preserving user edits and previous outputs.
    pub fn cancel_rewrite(&mut self) -> bool {
        if self.pending_rewrite.take().is_some() {
            self.status_notice = Some((
                StatusTone::Info,
                "Rewrite cancelled. Your edits and earlier pages are kept.".to_string(),
            ));
            true
        } else {
            false
        }
    }

    pub fn select_output(&mut self, output_id: &str) {
        let memo = self.active_memo_mut();
        if memo.outputs.iter().any(|o| o.id == output_id) {
            memo.active_output_id = Some(output_id.to_string());
        }
    }

    pub fn select_output_for_memo(&mut self, memo_id: &str, output_id: &str) {
        if let Some(memo) = self.memos.iter_mut().find(|m| m.id == memo_id) {
            if memo.outputs.iter().any(|o| o.id == output_id) {
                memo.active_output_id = Some(output_id.to_string());
            }
        }
    }

    // -----------------------------------------------------------------------
    // Profile CRUD & per-profile default model target

    pub(crate) fn validate_profile_fields(label: &str, description: &str, prompt: &str) -> Option<&'static str> {
        if label.trim().is_empty() {
            return Some("Give the profile a name.");
        }
        if label.trim().chars().count() > 48 {
            return Some("Keep the profile name under 48 characters.");
        }
        if description.trim().chars().count() > 160 {
            return Some("Keep the description under 160 characters.");
        }
        if prompt.trim().is_empty() {
            return Some("Add rewrite instructions for this profile.");
        }
        if prompt.trim().chars().count() > 1600 {
            return Some("Keep profile instructions under 1,600 characters.");
        }
        None
    }

    pub(crate) fn normalize_optional_target(&self, target_id: Option<String>) -> Result<Option<String>, String> {
        match target_id {
            None => Ok(None),
            Some(ref id) if id.trim().is_empty() => Ok(None),
            Some(id) => {
                let trimmed = id.trim().to_string();
                if self.find_target(&trimmed).is_some() {
                    Ok(Some(trimmed))
                } else {
                    Err("Selected default model does not exist.".to_string())
                }
            }
        }
    }

    /// Assigns or clears the preferred default model target for ANY profile (built-in or custom).
    /// Built-in prompts remain strictly read-only.
    pub fn set_profile_default_target(
        &mut self,
        profile_id: &str,
        target_id: Option<String>,
    ) -> Result<(), String> {
        let normalized = self.normalize_optional_target(target_id)?;
        if is_builtin_profile_id(profile_id) {
            match normalized {
                Some(tid) => {
                    self.builtin_default_targets
                        .insert(profile_id.to_string(), tid);
                }
                None => {
                    self.builtin_default_targets.remove(profile_id);
                }
            }
        } else if let Some(custom) = self.custom_profiles.iter_mut().find(|p| p.id == profile_id) {
            custom.default_target = normalized;
        } else {
            let msg = "Profile not found.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }

        // A device's explicit Compose selection takes precedence over a profile default.
        if self.active_memo().selected_profile_id == profile_id {
            self.compose_target_id = self.preferred_target_id_for_profile(profile_id);
        }
        self.last_error = None;
        Ok(())
    }

    fn unique_custom_slug(&self, base: &str) -> String {
        let mut taken: HashSet<String> = builtin_profiles().into_iter().map(|p| p.id).collect();
        taken.insert(FREEFORM_PROFILE_ID.to_string());
        for p in &self.custom_profiles {
            taken.insert(p.id.clone());
        }
        if !taken.contains(base) {
            return base.to_string();
        }
        for i in 2..=99 {
            let suffix = format!("-{i}");
            let max_prefix = 32usize.saturating_sub(suffix.len());
            let prefix: String = base.chars().take(max_prefix).collect();
            let candidate = format!("{}{}", prefix.trim_end_matches(['-', '_']), suffix);
            if !taken.contains(&candidate) && is_valid_slug(&candidate) {
                return candidate;
            }
        }
        format!(
            "{}-{}",
            base.chars().take(26).collect::<String>(),
            self.custom_profiles.len() + 1
        )
    }

    pub fn create_custom_profile(&mut self, input: ProfileInput) -> Result<ScribeProfile, String> {
        if self.custom_profiles.len() >= MAX_CUSTOM_PROFILES {
            let msg = format!("You can keep up to {MAX_CUSTOM_PROFILES} custom profiles.");
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        if let Some(err) =
            Self::validate_profile_fields(&input.label, &input.description, &input.prompt)
        {
            self.last_error = Some(err.to_string());
            return Err(err.to_string());
        }
        let default_target = match self.normalize_optional_target(input.default_target) {
            Ok(val) => val,
            Err(msg) => {
                self.last_error = Some(msg.clone());
                return Err(msg);
            }
        };

        let requested_slug = match &input.id {
            Some(explicit) => explicit.trim().to_ascii_lowercase(),
            None => slugify_profile_label(&input.label),
        };
        if !is_valid_slug(&requested_slug) {
            let msg =
                "Profile IDs use lowercase letters, digits, hyphens or underscores.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        if is_builtin_profile_id(&requested_slug) || requested_slug == FREEFORM_PROFILE_ID {
            if input.id.is_some() {
                let msg = "Built-in profile IDs are reserved.".to_string();
                self.last_error = Some(msg.clone());
                return Err(msg);
            }
        }
        let id = if input.id.is_some() {
            requested_slug
        } else {
            self.unique_custom_slug(&requested_slug)
        };
        if self.custom_profiles.iter().any(|p| p.id == id) {
            let msg = "A custom profile with that ID already exists.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        let created = ScribeProfile {
            id,
            label: input.label.trim().to_string(),
            description: input.description.trim().to_string(),
            prompt: input.prompt.trim().to_string(),
            builtin: false,
            default_target,
        };
        self.custom_profiles.push(created.clone());
        self.last_error = None;
        Ok(created)
    }

    pub fn update_custom_profile(
        &mut self,
        id: &str,
        label: &str,
        description: &str,
        prompt: &str,
        default_target: Option<String>,
    ) -> Result<(), String> {
        if is_builtin_profile_id(id) {
            let msg =
                "Built-in profiles are read-only. Duplicate one to customize it.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        let normalized_target = match self.normalize_optional_target(default_target) {
            Ok(val) => val,
            Err(msg) => {
                self.last_error = Some(msg.clone());
                return Err(msg);
            }
        };
        let Some(pos) = self.custom_profiles.iter().position(|p| p.id == id) else {
            return Ok(());
        };
        if let Some(err) = Self::validate_profile_fields(label, description, prompt) {
            self.last_error = Some(err.to_string());
            return Err(err.to_string());
        }
        let profile = &mut self.custom_profiles[pos];
        profile.label = label.trim().to_string();
        profile.description = description.trim().to_string();
        profile.prompt = prompt.trim().to_string();
        profile.default_target = normalized_target;

        if self.active_memo().selected_profile_id == id {
            self.compose_target_id = self.preferred_target_id_for_profile(id);
        }
        self.last_error = None;
        Ok(())
    }

    pub fn delete_custom_profile(&mut self, id: &str) -> Result<(), String> {
        if is_builtin_profile_id(id) {
            let msg = "Built-in profiles can\u{2019}t be deleted.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        let prev = self.custom_profiles.len();
        self.custom_profiles.retain(|p| p.id != id);
        if self.custom_profiles.len() == prev {
            return Ok(());
        }
        let active_was_deleted = self.active_memo().selected_profile_id == id;
        self.last_compose_target_ids.remove(id);
        if self.last_compose_profile_id == id {
            self.last_compose_profile_id = FREEFORM_PROFILE_ID.to_string();
        }
        for memo in &mut self.memos {
            if memo.selected_profile_id == id {
                memo.selected_profile_id = FREEFORM_PROFILE_ID.to_string();
                memo.steering_revision += 1;
            }
        }
        if active_was_deleted {
            self.compose_target_id = self.preferred_target_id_for_profile(FREEFORM_PROFILE_ID);
        }
        self.last_error = None;
        Ok(())
    }

    pub fn duplicate_profile(&mut self, source_id: &str) -> Result<ScribeProfile, String> {
        let Some(source) = self.find_profile(source_id) else {
            return Err("Profile not found.".to_string());
        };
        let label: String = format!("{} (custom)", source.label)
            .chars()
            .take(48)
            .collect();
        self.create_custom_profile(ProfileInput {
            id: None,
            label,
            description: source.description,
            prompt: source.prompt,
            default_target: source.default_target,
        })
    }

    // -----------------------------------------------------------------------
    // Settings & model targets

    #[allow(dead_code)]
    pub fn update_connection(&mut self, mode: ConnectionMode, server_url: &str) -> Result<(), String> {
        let trimmed = server_url.trim();
        if !trimmed.is_empty() && !is_valid_http_url(trimmed) {
            let msg = "Enter an http:// or https:// server URL.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        self.settings.connection_mode = mode;
        self.settings.server_url = trimmed.to_string();
        self.last_error = None;
        Ok(())
    }

    /// Sets the app-level default model target in Settings.
    pub fn select_default_target(&mut self, target_id: &str) {
        self.set_default_target(target_id, false, true);
    }

    /// Legacy settings saved automatic server defaults without a marker. Only an
    /// explicit choice should block recording when its model leaves the catalog.
    pub fn restore_default_target(&mut self, target_id: &str, explicit: Option<bool>) {
        self.set_default_target(target_id, true, explicit.unwrap_or(false));
    }

    fn set_default_target(
        &mut self,
        target_id: &str,
        allow_unavailable: bool,
        explicit: bool,
    ) {
        let trimmed = target_id.trim();
        if trimmed.is_empty() || (!allow_unavailable && self.find_target(trimmed).is_none()) {
            return;
        }
        self.settings.default_target_id = trimmed.to_string();
        self.settings.default_target_is_explicit = explicit;
        let active_profile_id = self.active_memo().selected_profile_id.clone();
        self.compose_target_id = self.preferred_target_id_for_profile(&active_profile_id);
        self.last_error = None;
    }

    fn unique_target_slug(&self, base: &str) -> String {
        let mut taken: HashSet<String> = builtin_targets().into_iter().map(|t| t.id).collect();
        for t in &self.settings.custom_targets {
            taken.insert(t.id.clone());
        }
        if !taken.contains(base) {
            return base.to_string();
        }
        for i in 2..=99 {
            let suffix = format!("-{i}");
            let max_prefix = 32usize.saturating_sub(suffix.len());
            let prefix: String = base.chars().take(max_prefix).collect();
            let candidate = format!("{}{}", prefix.trim_end_matches(['-', '_']), suffix);
            if !taken.contains(&candidate) && is_valid_slug(&candidate) {
                return candidate;
            }
        }
        format!(
            "{}-{}",
            base.chars().take(26).collect::<String>(),
            self.settings.custom_targets.len() + 1
        )
    }

    pub fn add_custom_target(&mut self, input: TargetInput) -> Result<ModelTarget, String> {
        if self.settings.custom_targets.len() >= MAX_CUSTOM_TARGETS {
            let msg = format!("You can keep up to {MAX_CUSTOM_TARGETS} custom models.");
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        let label = input.label.trim();
        let model = input.model.trim();
        let endpoint_url = input.endpoint_url.trim();
        let detail = input.detail.trim();

        if label.is_empty() {
            let msg = "Give the model a label.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        if label.chars().count() > 48 {
            let msg = "Keep the model label under 48 characters.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        if model.is_empty() {
            let msg = "Enter the exact model ID.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        if model.chars().count() > 128 {
            let msg = "Keep the model ID under 128 characters.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        if endpoint_url.is_empty() || !is_valid_http_url(endpoint_url) {
            let msg = "Enter a valid http:// or https:// endpoint URL.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        let credential_ref = match validate_credential_ref(&input.credential_ref) {
            Ok(val) => val,
            Err(err) => {
                let msg = err.to_string();
                self.last_error = Some(msg.clone());
                return Err(msg);
            }
        };

        let id = self.unique_target_slug(&slugify_profile_label(label));
        let created = ModelTarget {
            id: id.clone(),
            label: label.to_string(),
            detail: if detail.is_empty() {
                "Custom model endpoint".to_string()
            } else {
                detail.chars().take(120).collect()
            },
            model: model.to_string(),
            provider: ModelProvider::Custom,
            endpoint_url: endpoint_url.to_string(),
            credential_ref,
            builtin: false,
        };
        self.settings.custom_targets.push(created.clone());
        self.select_default_target(&id);
        self.last_error = None;
        Ok(created)
    }

    pub fn delete_custom_target(&mut self, target_id: &str) -> Result<(), String> {
        if is_builtin_target_id(target_id) {
            let msg = "Built-in Anvil Serving targets can\u{2019}t be deleted.".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        let prev = self.settings.custom_targets.len();
        self.settings.custom_targets.retain(|t| t.id != target_id);
        if self.settings.custom_targets.len() == prev {
            return Ok(());
        }
        if self.settings.default_target_id == target_id {
            self.settings.default_target_id = self
                .all_targets()
                .into_iter()
                .next()
                .map(|target| target.id)
                .unwrap_or_else(|| DEFAULT_TARGET_ID.to_string());
            self.settings.default_target_is_explicit = false;
        }
        self.last_compose_target_ids.retain(|_, target| target != target_id);
        self.builtin_default_targets.retain(|_, target| target != target_id);
        for profile in &mut self.custom_profiles {
            if profile.default_target.as_deref() == Some(target_id) {
                profile.default_target = None;
            }
        }
        if self.compose_target_id == target_id {
            let active_profile_id = &self.active_memo().selected_profile_id;
            self.compose_target_id = self.preferred_target_id_for_profile(active_profile_id);
        }
        self.last_error = None;
        Ok(())
    }

    pub fn clear_error(&mut self) {
        self.last_error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_profiles_catalog_has_all_eight_read_only_profiles() {
        let profiles = builtin_profiles();
        assert_eq!(profiles.len(), 8);
        let ids: Vec<&str> = profiles.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "note",
                "email",
                "message",
                "technical-doc",
                "minutes",
                "tasks",
                "clarify",
                "summary"
            ]
        );
        for profile in &profiles {
            assert!(profile.builtin);
            assert!(profile.default_target.is_none());
            assert!(!profile.label.is_empty());
            assert!(!profile.description.is_empty());
            assert!(!profile.prompt.is_empty());
            assert!(is_valid_slug(&profile.id));
        }

        let mut ws = WorkspaceState::new(100);
        assert!(ws.update_custom_profile("email", "Hack", "d", "p", None).is_err());
        assert!(ws.delete_custom_profile("email").is_err());
        assert!(ws.last_error.is_some());
    }

    #[test]
    fn task_list_profile_uses_the_revised_checklist_contract() {
        let task_list = builtin_profiles()
            .into_iter()
            .find(|profile| profile.id == "tasks")
            .expect("task list profile");
        assert!(task_list.prompt.contains("Maintain a checklist of requests."));
        assert!(task_list.prompt.contains("\n- [ ] Action | Deadline\n"));
        assert!(task_list.prompt.contains("Do not invent details."));
        assert!(task_list.prompt.contains("Keep existing checkboxes as they are"));
        assert!(task_list.prompt.starts_with("Return the updated checklist once. Do not echo any instructions."));
    }

    #[test]
    fn persisted_remote_default_waits_for_hydration_and_blocks_when_absent() {
        let remote_target = |id: &str| ModelTarget {
            id: id.into(),
            label: format!("Target {id}"),
            detail: "Remote target".into(),
            model: format!("model-{id}"),
            provider: ModelProvider::AnvilServing,
            endpoint_url: String::new(),
            credential_ref: String::new(),
            builtin: false,
        };

        let mut ws = WorkspaceState::new(100);
        ws.settings.server_url = "https://example.test".into();
        ws.builtin_default_targets
            .insert("email".into(), "profile-target".into());
        ws.select_profile("email", 101);
        ws.restore_default_target("app-target", Some(true));

        // A cold launch has not fetched remote targets, so retain the setting
        // while Compose waits for the server catalog.
        assert_eq!(ws.settings.default_target_id, "app-target");
        assert!(ws.selected_compose_target().is_none());

        let email = ScribeProfile {
            id: "email".into(),
            label: "Email".into(),
            description: String::new(),
            prompt: String::new(),
            builtin: true,
            default_target: Some("profile-target".into()),
        };
        ws.apply_remote_sync(
            "https://example.test".into(),
            vec![remote_target("app-target"), remote_target("profile-target")],
            vec![email],
            Vec::new(),
            102,
        );

        // The remembered app default resolves after hydration, while the
        // profile target remains stronger and a per-turn selection still wins.
        assert_eq!(ws.settings.default_target_id, "app-target");
        ws.select_profile("email", 103);
        assert_eq!(ws.selected_compose_target().unwrap().id, "profile-target");
        ws.select_compose_target("app-target");
        assert_eq!(ws.selected_compose_target().unwrap().id, "app-target");

        let mut unavailable = WorkspaceState::new(200);
        unavailable.settings.server_url = "https://example.test".into();
        unavailable.restore_default_target("missing-target", Some(true));
        unavailable.apply_remote_sync(
            "https://example.test".into(),
            vec![remote_target("available-target")],
            Vec::new(),
            Vec::new(),
            201,
        );
        assert_eq!(unavailable.settings.default_target_id, "missing-target");
        assert_eq!(unavailable.compose_target_id, "missing-target");
        assert!(unavailable.selected_compose_target().is_none());
        unavailable.update_transcript("Book a room.".into(), 202);
        assert_eq!(
            unavailable.rewrite_blocker(),
            Some(RewriteBlocker::TargetUnavailable)
        );
    }

    #[test]
    fn per_profile_default_targets_work_for_builtin_custom_and_deleted_fallback() {
        let mut ws = WorkspaceState::new(100);

        // App default starts as llm.voice ("voice")
        assert_eq!(ws.effective_target_for_profile("email").unwrap().model, "llm.voice");

        // Assign "primary" (llm.primary) to built-in Email profile without mutating prompt
        let orig_prompt = ws.find_profile("email").unwrap().prompt;
        ws.set_profile_default_target("email", Some("primary".into()))
            .expect("set builtin profile default target");
        let email = ws.find_profile("email").unwrap();
        assert_eq!(email.prompt, orig_prompt);
        assert_eq!(email.default_target.as_deref(), Some("primary"));
        assert_eq!(ws.effective_target_for_profile("email").unwrap().model, "llm.primary");

        // Selecting Email in Compose auto-updates compose_target to llm.primary
        ws.select_profile("email", 101);
        assert_eq!(ws.selected_compose_target().unwrap().model, "llm.primary");

        // Manual override in Compose stays local to this device.
        ws.select_compose_target("secondary");
        assert_eq!(ws.selected_compose_target().unwrap().model, "llm.secondary");
        assert_eq!(
            ws.find_profile("email").unwrap().default_target.as_deref(),
            Some("primary")
        );

        // Switching to Summary (no profile default) falls back to app default (llm.voice)
        ws.select_profile("summary", 102);
        assert_eq!(ws.selected_compose_target().unwrap().model, "llm.voice");

        // Create a custom model and assign it to a custom profile, then delete the custom model -> graceful fallback!
        let custom_model = ws
            .add_custom_target(TargetInput {
                label: "Fast Cloud".into(),
                detail: "Test".into(),
                model: "gpt-4.1-mini".into(),
                endpoint_url: "https://api.example.test/v1".into(),
                credential_ref: "keychain:fast-cloud".into(),
            })
            .expect("custom model added");

        // Reset app default to voice so we test profile-specific fallback cleanly
        ws.select_default_target("voice");

        let custom_prof = ws
            .create_custom_profile(ProfileInput {
                id: None,
                label: "Exec brief".into(),
                description: "Short bullets".into(),
                prompt: "Three bullets.".into(),
                default_target: Some(custom_model.id.clone()),
            })
            .expect("custom profile with default target");

        assert_eq!(
            ws.effective_target_for_profile(&custom_prof.id).unwrap().model,
            "gpt-4.1-mini"
        );
        ws.select_profile(&custom_prof.id, 103);
        assert_eq!(ws.selected_compose_target().unwrap().model, "gpt-4.1-mini");

        // Deleting the custom model gracefully falls back to app default without error
        ws.delete_custom_target(&custom_model.id)
            .expect("deleted custom target");
        assert_eq!(
            ws.effective_target_for_profile(&custom_prof.id).unwrap().model,
            "llm.voice"
        );
        assert_eq!(ws.selected_compose_target().unwrap().model, "llm.voice");
    }

    #[test]
    fn task_list_rewrite_sends_only_user_instructions_and_allows_the_full_budget() {
        let mut ws = WorkspaceState::new(100);
        ws.select_profile("tasks", 101);
        ws.update_transcript("Call on Friday.".to_string(), 102);
        assert_eq!(ws.active_steering_bytes(), 0);
        let instructions = "é".repeat(FIXTURE_LIMITS.steering_bytes / 2);
        ws.update_steering(format!("{instructions}x"), 103);
        assert_eq!(ws.rewrite_blocker(), Some(RewriteBlocker::SteeringTooLarge));
        ws.update_steering(instructions.clone(), 104);
        assert_eq!(ws.active_steering_bytes(), FIXTURE_LIMITS.steering_bytes);
        let pending = ws.begin_rewrite().unwrap();
        assert_eq!(pending.profile_id, "tasks");
        assert_eq!(pending.user_steering, instructions);
    }

    #[test]
    fn failed_previews_pause_without_losing_the_last_accepted_revision() {
        let mut ws = WorkspaceState::new(100);
        assert!(ws.start_live_mic_recording());
        ws.note_live_preview_failure();
        ws.note_live_preview_failure();
        assert!(!ws.live_preview_paused());
        assert!(ws.source_status().2.contains("retrying"));
        assert!(ws.set_live_preview_result("Call", "Call on Friday", 1, 101));
        for _ in 0..2 {
            ws.note_live_preview_failure();
        }
        assert!(!ws.live_preview_paused());
        ws.note_live_preview_failure();
        assert!(ws.live_preview_paused());
        assert!(ws.source_status().2.contains("Still recording"));
        assert_eq!(ws.accepted_live_preview_revision(), 1);
        assert_eq!(ws.live_preview_draft(), "Call on Friday");
        assert!(ws.cancel_recording(102));
        assert!(ws.start_live_mic_recording());
        assert!(!ws.live_preview_paused());
    }

    #[test]
    fn glasses_excluded_device_terms_is_strictly_immutable() {
        let mut ws = WorkspaceState::new(100);
        ws.import_external_memo("glasses-1", MemoOrigin::Glasses, "Raw glasses note", 200);
        ws.select_memo("glasses-1");

        assert_eq!(ws.active_memo().origin, MemoOrigin::Glasses);
        assert_eq!(
            ws.active_memo().training_policy,
            TrainingPolicy::ExcludedDeviceTerms
        );
        assert!(ws.active_memo().is_training_excluded());

        ws.update_transcript("Edited glasses memo".into(), 210);
        ws.update_steering("Tighten".into(), 211);
        ws.select_profile("summary", 212);
        ws.set_memo_origin(MemoOrigin::DesktopTyped, 213);
        ws.load_sample_audio(214);

        assert_eq!(ws.active_memo().origin, MemoOrigin::Glasses);
        assert_eq!(
            ws.active_memo().training_policy,
            TrainingPolicy::ExcludedDeviceTerms
        );
        assert!(ws.active_memo().is_training_excluded());
    }

    #[test]
    fn multi_output_attribution_delete_output_and_history_reencode() {
        let mut ws = WorkspaceState::new(100);
        ws.update_transcript("  Meet   at\nnoon.  ".into(), 101);
        let memo1_id = ws.active_memo_id.clone();

        ws.select_profile("email", 102);
        let job1 = ws.begin_rewrite().expect("first rewrite");
        let out1 = ws.complete_rewrite(&job1.job_id, 103).expect("done");
        assert_eq!(out1.text, "Meet at noon.");
        assert_eq!(out1.target_id, "voice");
        assert_eq!(out1.target_model, "llm.voice");
        assert_eq!(out1.tab_label(), "Email \u{00b7} llm.voice");

        // Re-run same profile on Primary model (distinct tab attribution!)
        ws.select_compose_target("primary");
        let job2 = ws.begin_rewrite().expect("second rewrite");
        let out2 = ws.complete_rewrite(&job2.job_id, 104).expect("done");
        assert_eq!(out2.target_id, "primary");
        assert_eq!(out2.target_model, "llm.primary");
        assert_eq!(out2.tab_label(), "Email \u{00b7} llm.primary");
        assert_eq!(ws.active_memo().outputs.len(), 2);

        // Clear Compose -> starts fresh memo #2 while memo #1 stays in History
        ws.clear_compose(105);
        assert_ne!(ws.active_memo_id, memo1_id);
        assert_eq!(ws.memos.len(), 2);

        // Re-encode historical memo #1 directly from History without switching active Compose memo!
        let out3 = ws
            .reencode_memo(&memo1_id, "tasks", "secondary", "", 106)
            .expect("history reencode succeeds");
        assert_eq!(out3.profile_label, "Task list");
        assert_eq!(out3.target_model, "llm.secondary");

        let memo1 = ws.memos.iter().find(|m| m.id == memo1_id).unwrap();
        assert_eq!(memo1.outputs.len(), 3);
        assert_eq!(memo1.generated_profile_labels(), vec!["Email", "Task list"]);

        // Delete one individual output without deleting the memo or its transcript
        assert!(ws.delete_output(&memo1_id, &out2.id));
        let memo1_after = ws.memos.iter().find(|m| m.id == memo1_id).unwrap();
        assert_eq!(memo1_after.outputs.len(), 2);
        assert_eq!(memo1_after.transcript, "  Meet   at\nnoon.  ");
        assert!(memo1_after.outputs.iter().all(|o| o.id != out2.id));
    }

    #[test]
    fn clear_compose_preserves_meaningful_memos_and_avoids_blank_clutter() {
        let mut ws = WorkspaceState::new(100);
        assert_eq!(ws.memos.len(), 1);

        // Clearing an already blank memo resets in place without adding empty memos to History
        // and retains the last deliberate Compose profile.
        ws.select_profile("summary", 101);
        ws.clear_compose(102);
        assert_eq!(ws.memos.len(), 1);
        assert_eq!(ws.active_memo().selected_profile_id, "summary");

        // Loading sample audio makes the memo worth preserving
        ws.load_sample_audio(103);
        ws.clear_compose(104);
        assert_eq!(ws.memos.len(), 2);
        assert!(ws.sample_audio.is_none());
        assert!(ws.active_memo().is_blank());

        // Clearing again while blank does not add a 3rd memo
        ws.clear_compose(105);
        assert_eq!(ws.memos.len(), 2);
    }

    #[test]
    fn compose_selection_remembers_each_profile_and_new_memos_restore_it() {
        let mut ws = WorkspaceState::new(100);
        ws.settings.server_url = "https://scribe.example.test".into();

        ws.select_profile("tasks", 101);
        ws.select_compose_target("secondary");
        ws.select_profile("email", 102);
        ws.select_compose_target("primary");

        ws.select_profile("tasks", 103);
        assert_eq!(ws.compose_target_id, "secondary");

        ws.new_memo(104);
        assert_eq!(ws.active_memo().selected_profile_id, "tasks");
        assert_eq!(ws.compose_target_id, "secondary");
        let mut history = MemoRecord::empty("saved", 99, MemoOrigin::DesktopTyped);
        history.remote_id = Some("saved".into());
        history.transcript = "Earlier note".into();
        ws.apply_remote_sync(
            "https://scribe.example.test".into(), builtin_targets(), Vec::new(), vec![history], 105,
        );
        assert!(ws.active_memo().is_blank());
        assert_eq!(ws.active_memo().selected_profile_id, "tasks");
        assert_eq!(ws.compose_target_id, "secondary");
    }

    #[test]
    fn remote_sync_preserves_unavailable_saved_defaults_and_selection() {
        let mut ws = WorkspaceState::new(100);
        ws.settings.server_url = "https://scribe.example.test".to_string();
        ws.restore_default_target("saved-remote", Some(true));
        ws.restore_compose_selection(
            "tasks",
            HashMap::from([("tasks".to_string(), "saved-remote".to_string())]),
            101,
        );

        ws.apply_remote_sync(
            "https://scribe.example.test".to_string(),
            vec![ModelTarget {
                id: "published-remote".to_string(),
                label: "Published remote".to_string(),
                detail: "Synthetic target".to_string(),
                model: "synthetic-model".to_string(),
                provider: ModelProvider::AnvilServing,
                endpoint_url: "https://scribe.example.test/v1".to_string(),
                credential_ref: String::new(),
                builtin: false,
            }],
            Vec::new(),
            Vec::new(),
            102,
        );

        assert_eq!(ws.settings.default_target_id, "saved-remote");
        assert_eq!(
            ws.last_compose_target_ids.get("tasks").map(String::as_str),
            Some("saved-remote")
        );
        assert_ne!(ws.settings.default_target_id, "published-remote");
    }

    #[test]
    fn remote_only_first_launch_uses_the_declared_target_once() {
        let mut ws = WorkspaceState::new(100);
        ws.select_profile("tasks", 100);
        ws.select_compose_target("secondary");
        ws.restore_default_target("secondary", Some(true));
        assert_eq!(ws.last_compose_target_ids.get("tasks").unwrap(), "secondary");
        assert!(!ws.server_changed(""));
        assert!(ws.server_changed("https://scribe.example.test"));
        ws.apply_remote_sync(
            "https://scribe.example.test".to_string(),
            vec![ModelTarget {
                id: "remote-only".to_string(),
                label: "Remote only".to_string(),
                detail: "Synthetic target".to_string(),
                model: "synthetic-model".to_string(),
                provider: ModelProvider::AnvilServing,
                endpoint_url: "https://scribe.example.test/v1".to_string(),
                credential_ref: String::new(),
                builtin: false,
            }],
            Vec::new(),
            Vec::new(),
            101,
        );

        assert_eq!(ws.settings.default_target_id, "remote-only");
        assert_eq!(ws.active_memo().selected_profile_id, "tasks");
        assert!(!ws.last_compose_target_ids.contains_key("tasks"));
        assert_eq!(ws.compose_target_id, "remote-only");
        assert!(ws.selected_compose_target().is_some());
    }

    #[test]
    fn remote_catalog_default_does_not_override_an_explicit_voice_choice() {
        let target = |id: &str| ModelTarget {
            id: id.to_string(),
            label: id.to_string(),
            detail: "Synthetic target".to_string(),
            model: id.to_string(),
            provider: ModelProvider::AnvilServing,
            endpoint_url: String::new(),
            credential_ref: String::new(),
            builtin: false,
        };
        let mut neutral = WorkspaceState::new(100);
        neutral.apply_remote_sync(
            "https://scribe.example.test".to_string(),
            vec![target("declared-default"), target(DEFAULT_TARGET_ID)],
            Vec::new(),
            Vec::new(),
            101,
        );
        assert_eq!(neutral.settings.default_target_id, "declared-default");

        let mut legacy = WorkspaceState::new(150);
        legacy.settings.server_url = "https://scribe.example.test".into();
        legacy.restore_default_target("old-default", None);
        legacy.apply_remote_sync(
            "https://scribe.example.test".into(),
            vec![target("new-default")],
            Vec::new(),
            Vec::new(),
            151,
        );
        assert_eq!(legacy.selected_compose_target().unwrap().id, "new-default");
        assert!(!legacy.settings.default_target_is_explicit);

        let mut explicit = WorkspaceState::new(200);
        explicit.settings.server_url = "https://scribe.example.test".to_string();
        explicit.restore_default_target(DEFAULT_TARGET_ID, Some(true));
        explicit.apply_remote_sync(
            "https://scribe.example.test".to_string(),
            vec![target("declared-default"), target(DEFAULT_TARGET_ID)],
            Vec::new(),
            Vec::new(),
            201,
        );
        assert_eq!(explicit.settings.default_target_id, DEFAULT_TARGET_ID);
        assert!(explicit.settings.default_target_is_explicit);
    }

    #[test]
    fn empty_remote_catalog_blocks_builtin_targets_and_retires_old_catalogs() {
        let remote_target = |id: &str| ModelTarget {
            id: id.to_string(),
            label: id.to_string(),
            detail: "Synthetic target".to_string(),
            model: id.to_string(),
            provider: ModelProvider::AnvilServing,
            endpoint_url: String::new(),
            credential_ref: String::new(),
            builtin: false,
        };
        let remote_profile = ScribeProfile {
            id: "remote-profile".to_string(),
            label: "Remote profile".to_string(),
            description: String::new(),
            prompt: String::new(),
            builtin: false,
            default_target: None,
        };
        let mut ws = WorkspaceState::new(100);
        ws.apply_remote_sync(
            "https://first.example.test".to_string(),
            vec![remote_target("first-target")],
            vec![remote_profile],
            Vec::new(),
            101,
        );
        assert!(ws.find_target("first-target").is_some());
        assert!(ws.find_profile("remote-profile").is_some());

        ws.apply_remote_sync(
            "https://second.example.test".to_string(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            102,
        );
        ws.update_transcript("Draft".to_string(), 103);
        assert!(ws.find_target("first-target").is_none());
        assert!(ws.default_target().is_none());
        assert!(ws.effective_target_for_profile("tasks").is_none());
        assert!(ws.find_profile("remote-profile").is_none());
        assert!(ws.selected_compose_target().is_none());
        assert_eq!(ws.rewrite_blocker(), Some(RewriteBlocker::TargetUnavailable));
    }

    #[test]
    fn deleting_active_custom_target_uses_an_available_remote_fallback() {
        let mut ws = WorkspaceState::new(100);
        ws.apply_remote_sync(
            "https://scribe.example.test".to_string(),
            vec![ModelTarget {
                id: "remote-default".to_string(),
                label: "Remote default".to_string(),
                detail: "Synthetic target".to_string(),
                model: "synthetic-model".to_string(),
                provider: ModelProvider::AnvilServing,
                endpoint_url: String::new(),
                credential_ref: String::new(),
                builtin: false,
            }],
            Vec::new(),
            Vec::new(),
            101,
        );
        let custom = ws
            .add_custom_target(TargetInput {
                label: "Temporary".to_string(),
                detail: String::new(),
                model: "temporary-model".to_string(),
                endpoint_url: "https://temporary.example.test/v1".to_string(),
                credential_ref: String::new(),
            })
            .unwrap();
        ws.select_compose_target(&custom.id);
        ws.delete_custom_target(&custom.id).unwrap();

        assert_eq!(ws.compose_target_id, "remote-default");
        assert!(ws.selected_compose_target().is_some());
        ws.new_memo(102);
        assert_eq!(ws.compose_target_id, "remote-default");
    }

    #[test]
    fn deleting_one_of_two_custom_targets_uses_the_remaining_target() {
        let mut ws = WorkspaceState::new(100);
        ws.apply_remote_sync(
            "https://scribe.example.test".to_string(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            101,
        );
        let first = ws
            .add_custom_target(TargetInput {
                label: "First".to_string(),
                detail: String::new(),
                model: "first-model".to_string(),
                endpoint_url: "https://first.example.test/v1".to_string(),
                credential_ref: String::new(),
            })
            .unwrap();
        let second = ws
            .add_custom_target(TargetInput {
                label: "Second".to_string(),
                detail: String::new(),
                model: "second-model".to_string(),
                endpoint_url: "https://second.example.test/v1".to_string(),
                credential_ref: String::new(),
            })
            .unwrap();
        ws.select_default_target(&first.id);
        ws.select_compose_target(&first.id);
        ws.delete_custom_target(&first.id).unwrap();

        assert_eq!(ws.settings.default_target_id, second.id);
        assert_eq!(ws.compose_target_id, second.id);
        assert!(ws.selected_compose_target().is_some());
    }

    #[test]
    fn empty_same_server_profile_catalog_retires_all_profile_metadata() {
        let mut ws = WorkspaceState::new(100);
        let mut remote_memo = MemoRecord::empty("remote-memo".to_string(), 100, MemoOrigin::DesktopTyped);
        remote_memo.remote_id = Some("remote-memo".to_string());
        remote_memo.transcript = "Draft".to_string();
        ws.apply_remote_sync(
            "https://scribe.example.test".to_string(),
            builtin_targets(),
            vec![
                ScribeProfile {
                    id: "email".to_string(),
                    label: "Email".to_string(),
                    description: String::new(),
                    prompt: String::new(),
                    builtin: true,
                    default_target: Some("primary".to_string()),
                },
                ScribeProfile {
                    id: "remote-profile".to_string(),
                    label: "Remote profile".to_string(),
                    description: String::new(),
                    prompt: String::new(),
                    builtin: false,
                    default_target: None,
                },
            ],
            vec![remote_memo.clone()],
            101,
        );
        assert!(ws.find_profile("remote-profile").is_some());
        assert_eq!(ws.builtin_default_targets.get("email").map(String::as_str), Some("primary"));
        ws.select_memo("remote-memo");
        ws.select_profile("remote-profile", 101);
        ws.select_compose_target("secondary");
        assert!(ws.last_compose_target_ids.contains_key("remote-profile"));
        ws.last_compose_target_ids.insert("tasks".to_string(), "offline-model".to_string());

        ws.apply_remote_sync(
            "https://scribe.example.test".to_string(),
            builtin_targets(),
            Vec::new(),
            vec![remote_memo],
            102,
        );
        assert!(ws.find_profile("remote-profile").is_none());
        assert!(ws.builtin_default_targets.is_empty());
        assert!(!ws.last_compose_target_ids.contains_key("remote-profile"));
        assert_eq!(ws.last_compose_target_ids.get("tasks").map(String::as_str), Some("offline-model"));
        assert_eq!(ws.active_memo().selected_profile_id, "remote-profile");
        assert_eq!(ws.rewrite_blocker(), Some(RewriteBlocker::ProfileUnavailable));
    }

    #[test]
    fn server_switch_keeps_the_active_memo_profile_but_forgets_old_target_choices() {
        let target = |id: &str| ModelTarget {
            id: id.to_string(),
            label: id.to_string(),
            detail: "Synthetic target".to_string(),
            model: id.to_string(),
            provider: ModelProvider::AnvilServing,
            endpoint_url: String::new(),
            credential_ref: String::new(),
            builtin: false,
        };
        let mut ws = WorkspaceState::new(100);
        ws.apply_remote_sync(
            "https://first.example.test".to_string(),
            vec![target("first-target")],
            Vec::new(),
            Vec::new(),
            101,
        );
        ws.select_profile("tasks", 102);
        ws.select_default_target("first-target");
        ws.select_compose_target("first-target");
        ws.update_transcript("Keep this memo.".to_string(), 103);

        ws.apply_remote_sync(
            "https://second.example.test".to_string(),
            vec![target("second-target")],
            Vec::new(),
            Vec::new(),
            104,
        );

        assert_eq!(ws.active_memo().selected_profile_id, "tasks");
        assert!(!ws.last_compose_target_ids.contains_key("tasks"));
        assert_eq!(ws.settings.default_target_id, "second-target");
        assert_ne!(ws.compose_target_id, "first-target");
    }

    #[test]
    fn reconnect_keeps_the_previous_binding_until_sync_can_retire_the_session() {
        let mut ws = WorkspaceState::new(100);
        ws.settings.server_url = "https://first.example.test".to_string();
        ws.settings.default_target_id = "first-target".to_string();
        ws.select_profile("tasks", 101);
        ws.last_compose_target_ids
            .insert("tasks".to_string(), "first-target".to_string());
        ws.compose_target_id = "first-target".to_string();

        ws.remote_send_confirmed_url = Some(ws.settings.server_url.clone());
        let next_url = "https://second.example.test";
        ws.set_connection_connecting(next_url.to_string());
        assert!(ws.server_changed(next_url));
        ws.set_connection_error("Unavailable".to_string());
        assert!(ws.server_changed(next_url));
        assert!(!ws.server_changed("https://first.example.test/"));
        ws.set_connection_connecting(next_url.to_string());
        ws.apply_remote_sync(next_url.to_string(), vec![], vec![], vec![], 102);

        assert_eq!(ws.settings.server_url, "https://second.example.test");
        assert!(ws.remote_send_confirmed_url.is_none());
        assert!(!ws.server_changed(next_url));
        assert_eq!(ws.settings.default_target_id, DEFAULT_TARGET_ID);
        assert!(ws.last_compose_target_ids.is_empty());
        assert_eq!(ws.compose_target_id, DEFAULT_TARGET_ID);
    }

    #[test]
    fn synthetic_fixture_rewrite_normalizes_whitespace_and_respects_cancel_and_edits() {
        assert_eq!(
            fixture_rewrite("  hello\t\tworld\n\n  now  "),
            "hello world now"
        );

        let mut ws = WorkspaceState::new(100);
        ws.update_transcript("Alpha   beta".into(), 101);

        let job = ws.begin_rewrite().unwrap();
        assert_eq!(ws.rewrite_blocker(), Some(RewriteBlocker::Pending));
        assert!(ws.cancel_rewrite());
        assert!(ws.complete_rewrite(&job.job_id, 102).is_none());
        assert_eq!(ws.active_memo().outputs.len(), 0);

        let job2 = ws.begin_rewrite().unwrap();
        ws.update_transcript("Alpha beta gamma".into(), 103);
        assert!(ws.complete_rewrite(&job2.job_id, 104).is_none());
        assert_eq!(ws.active_memo().outputs.len(), 0);
        assert!(ws.status_notice.is_some());
    }

    #[test]
    fn utf8_byte_limits_count_bytes_not_chars() {
        let mut ws = WorkspaceState::new(100);
        let over_transcript = "€".repeat(5_462);
        assert!(over_transcript.chars().count() < FIXTURE_LIMITS.transcript_bytes);
        assert!(utf8_byte_len(&over_transcript) > FIXTURE_LIMITS.transcript_bytes);

        ws.update_transcript(over_transcript, 101);
        assert_eq!(ws.rewrite_blocker(), Some(RewriteBlocker::TranscriptTooLarge));

        ws.update_transcript("Short note".into(), 102);
        let over_steering = "€".repeat(683);
        ws.update_steering(over_steering, 103);
        assert_eq!(ws.rewrite_blocker(), Some(RewriteBlocker::SteeringTooLarge));

        ws.update_steering("Keep crisp".into(), 104);
        assert_eq!(ws.rewrite_blocker(), None);
    }

    #[test]
    fn custom_profile_crud_duplicate_and_deletion_resets_selection() {
        let mut ws = WorkspaceState::new(100);

        let created = ws
            .create_custom_profile(ProfileInput {
                id: None,
                label: "Standup update".into(),
                description: "Yesterday, today, blockers.".into(),
                prompt: "Format as three bullet sections.".into(),
                default_target: Some("primary".into()),
            })
            .expect("custom profile created");
        assert_eq!(created.id, "standup-update");
        assert!(!created.builtin);
        assert_eq!(created.default_target.as_deref(), Some("primary"));

        ws.select_profile(&created.id, 101);
        assert_eq!(ws.active_memo().selected_profile_id, "standup-update");
        assert_eq!(ws.selected_compose_target().unwrap().model, "llm.primary");

        ws.update_custom_profile(
            &created.id,
            "Daily standup",
            "Concise team update",
            "Use Yesterday / Today / Blockers headings.",
            Some("secondary".into()),
        )
        .expect("custom profile updated");
        assert_eq!(ws.find_profile(&created.id).unwrap().label, "Daily standup");
        assert_eq!(ws.selected_compose_target().unwrap().model, "llm.secondary");

        let dup = ws.duplicate_profile("email").expect("duplicated email");
        assert!(!dup.builtin);
        assert_eq!(dup.label, "Email (custom)");
        assert_ne!(dup.id, "email");

        ws.delete_custom_profile(&created.id)
            .expect("deleted custom profile");
        assert_eq!(ws.active_memo().selected_profile_id, FREEFORM_PROFILE_ID);
        assert_eq!(ws.selected_compose_target().unwrap().model, "llm.voice");
    }

    #[test]
    fn settings_targets_and_credential_ref_reject_raw_secret_prefixes() {
        let mut ws = WorkspaceState::new(100);

        let targets = ws.all_targets();
        assert_eq!(targets.len(), 3);
        assert_eq!(targets[0].model, "llm.voice");
        assert_eq!(targets[1].model, "llm.primary");
        assert_eq!(targets[2].model, "llm.secondary");
        assert!(ws.delete_custom_target("voice").is_err());

        assert!(ws.update_connection(ConnectionMode::Scribe, "ftp://bad").is_err());
        assert!(
            ws.update_connection(ConnectionMode::Scribe, "https://scribe.example.test")
                .is_ok()
        );
        assert_eq!(ws.settings.connection_mode, ConnectionMode::Scribe);

        // Raw secret prefixes must be rejected
        for bad in ["sk-live-example", "gho_example", "Bearer example"] {
            assert!(validate_credential_ref(bad).is_err());
            assert!(
                ws.add_custom_target(TargetInput {
                    label: "Blocked".into(),
                    detail: "Should fail".into(),
                    model: "model-x".into(),
                    endpoint_url: "https://api.example.test/v1".into(),
                    credential_ref: bad.into(),
                })
                .is_err()
            );
        }

        // Non-secret credential_ref label is accepted cleanly
        let added = ws
            .add_custom_target(TargetInput {
                label: "External Writer".into(),
                detail: "OpenAI-compatible test endpoint".into(),
                model: "gpt-4.1-mini".into(),
                endpoint_url: "https://api.example.test/v1".into(),
                credential_ref: "keychain:external-writer".into(),
            })
            .expect("custom target added");

        assert_eq!(added.credential_ref, "keychain:external-writer");

        ws.delete_custom_target(&added.id)
            .expect("custom target deleted");
        assert_eq!(ws.settings.default_target_id, DEFAULT_TARGET_ID);
    }

    #[test]
    fn sample_audio_transcription_fills_empty_or_creates_candidate() {
        let mut ws = WorkspaceState::new(100);
        ws.load_sample_audio(101);
        assert_eq!(ws.active_memo().origin, MemoOrigin::DesktopImport);
        assert!(ws.transcribe_sample_audio(102));
        assert_eq!(ws.active_memo().transcript, FIXTURE_TRANSCRIPT);
        assert!(ws.candidate_transcript.is_none());

        ws.update_transcript("My custom draft".into(), 103);
        assert!(ws.transcribe_sample_audio(104));
        assert!(ws.candidate_transcript.is_some());
        assert_eq!(ws.active_memo().transcript, "My custom draft");

        ws.keep_existing_transcript();
        assert!(ws.candidate_transcript.is_none());
        assert_eq!(ws.active_memo().transcript, "My custom draft");

        assert!(ws.transcribe_sample_audio(105));
        ws.accept_candidate(106);
        assert_eq!(ws.active_memo().transcript, FIXTURE_TRANSCRIPT);
    }

    #[test]
    fn history_search_and_relative_time_formatting() {
        let mut ws = WorkspaceState::new(1_000);
        ws.update_transcript("Quarterly budget review notes".into(), 1_001);
        let first_id = ws.active_memo_id.clone();

        ws.new_memo(2_000);
        ws.update_transcript("Grocery list for Saturday".into(), 2_001);
        assert_eq!(ws.memos.len(), 2);

        ws.search_query = "budget".into();
        let matches = ws.filtered_memos();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id, first_id);

        assert_eq!(format_relative_time(10_000, 30_000), "Just now");
        assert_eq!(format_relative_time(0, 120_000), "2m ago");
        assert_eq!(format_relative_time(0, 7_200_000), "2h ago");
        assert_eq!(format_relative_time(0, 259_200_000), "3d ago");
    }

    #[test]
    fn formatting_and_model_identity_helpers() {
        assert_eq!(format_bytes(0), "0");
        assert_eq!(format_bytes(999), "999");
        assert_eq!(format_bytes(16384), "16,384");
        assert_eq!(
            RouteMode::Fixture.format_model_identity("fixture-v1"),
            "Model: fixture-v1 (synthetic)"
        );
        assert_eq!(
            RouteMode::Base.format_model_identity("llm.voice"),
            "Model: llm.voice"
        );
        assert_eq!(
            RouteMode::Personalized.format_model_identity("adapter-v2"),
            "Model: adapter-v2"
        );
        assert_eq!(RouteMode::Personalized.label(), "Personalized model");
        assert_eq!(MemoOrigin::DesktopMic.label(), "Mic");
        assert_eq!(
            MemoOrigin::DesktopMic.training_policy(),
            TrainingPolicy::NonTrainingDefault
        );
    }

    #[test]
    fn slug_validation_and_credential_ref_handle_edge_cases() {
        assert_eq!(validate_credential_ref("  ").unwrap(), "");
        assert_eq!(
            validate_credential_ref(" keychain:my-provider ").unwrap(),
            "keychain:my-provider"
        );
        assert!(validate_credential_ref("key with spaces").is_err());

        assert_eq!(
            slugify_profile_label("  My Fancy Profile!!  "),
            "my-fancy-profile"
        );
        assert_eq!(slugify_profile_label("!!!"), "custom-profile");
        assert!(is_valid_slug("a_b-1"));
        assert!(!is_valid_slug("-bad"));
        assert!(!is_valid_slug(""));
    }

    #[test]
    fn live_recording_streams_chunks_finalizes_on_stop_and_restores_on_cancel() {
        let mut ws = WorkspaceState::new(100);
        ws.update_transcript("Existing draft note".into(), 101);

        // Start recording -> locks workspace & blocks rewrite
        assert!(ws.start_recording());
        assert!(ws.is_recording());
        assert!(ws.workspace_locked());
        assert_eq!(ws.rewrite_blocker(), Some(RewriteBlocker::Recording));
        assert_eq!(ws.recording_elapsed_label().as_deref(), Some("0:00"));

        // Stream chunks live directly into transcript
        assert!(ws.tick_synthetic_recording(350, 102));
        assert_eq!(ws.active_memo().transcript, SYNTHETIC_LIVE_CHUNKS[0]);
        assert!(ws.tick_synthetic_recording(350, 103));
        assert!(ws.tick_synthetic_recording(350, 104));
        assert_eq!(
            ws.active_memo().transcript,
            format!("{} {}", SYNTHETIC_LIVE_CHUNKS[0], SYNTHETIC_LIVE_CHUNKS[1])
        );
        assert_eq!(ws.recording_elapsed_label().as_deref(), Some("0:01"));
        let bars = ws.recording_waveform_levels();
        assert!(bars.iter().all(|&v| (0.25..=1.0).contains(&v)));

        // Cancel restores prior_transcript untouched and leaves origin unchanged
        assert!(ws.cancel_recording(105));
        assert!(!ws.is_recording());
        assert_eq!(ws.active_memo().transcript, "Existing draft note");
        assert_eq!(ws.active_memo().origin, MemoOrigin::DesktopTyped);

        // Start again, push custom live chunk (Phase 2 preview hook), and Stop -> finalizes as DesktopMic
        assert!(ws.start_recording());
        assert!(ws.push_live_transcript_chunk("Hello team,", 500, 106));
        assert!(ws.push_live_transcript_chunk("shipping Friday.", 500, 107));
        assert!(ws.stop_recording(108));
        assert!(!ws.is_recording());
        assert_eq!(ws.active_memo().transcript, "Hello team, shipping Friday.");
        assert_eq!(ws.active_memo().origin, MemoOrigin::DesktopMic);
        assert_eq!(ws.rewrite_blocker(), None);
    }

    #[test]
    fn live_recording_preserves_glasses_excluded_provenance_on_stop() {
        let mut ws = WorkspaceState::new(100);
        ws.import_external_memo("glasses-rec", MemoOrigin::Glasses, "Original glasses", 101);
        ws.select_memo("glasses-rec");

        assert!(ws.start_recording());
        assert!(ws.push_live_transcript_chunk("Follow-up thought.", 400, 102));
        assert!(ws.stop_recording(103));

        assert_eq!(ws.active_memo().origin, MemoOrigin::Glasses);
        assert_eq!(
            ws.active_memo().training_policy,
            TrainingPolicy::ExcludedDeviceTerms
        );
    }

    #[test]
    fn remote_sync_first_send_gate_and_unresolved_reconciliation_gate() {
        let mut ws = WorkspaceState::new(100);
        assert!(!ws.is_remote_connected());
        assert!(!ws.needs_first_send_confirmation());

        // Hydrate from remote Scribe server
        let remote_memo = MemoRecord {
            id: "srv-g1".into(),
            remote_id: Some("srv-g1".into()),
            remote_revision: 3,
            origin: MemoOrigin::Glasses,
            training_policy: TrainingPolicy::NonTrainingDefault, // deliberately weak to test fail-closed!
            created_at: 500,
            updated_at: 500,
            raw_transcript: "Glasses memo".into(),
            transcript: "Glasses memo".into(),
            steering: String::new(),
            selected_profile_id: FREEFORM_PROFILE_ID.into(),
            source_revision: 3,
            steering_revision: 0,
            outputs: Vec::new(),
            active_output_id: None,
        };
        let mut email_prof = builtin_profiles().into_iter().find(|p| p.id == "email").unwrap();
        email_prof.default_target = Some("primary".into());

        ws.apply_remote_sync(
            "http://127.0.0.1:8787".into(),
            builtin_targets(),
            vec![email_prof],
            vec![remote_memo],
            600,
        );

        assert!(ws.is_remote_connected());
        assert!(ws.needs_first_send_confirmation());
        assert_eq!(
            ws.effective_target_for_profile("email").unwrap().model,
            "llm.primary"
        );
        // Fail-closed Glasses provenance enforced on sync
        let synced = ws.memos.iter().find(|m| m.id == "srv-g1").unwrap();
        assert_eq!(synced.training_policy, TrainingPolicy::ExcludedDeviceTerms);
        assert!(synced.is_training_excluded());

        // Confirming send clears first-send gate for this server URL
        ws.confirm_remote_send();
        assert!(!ws.needs_first_send_confirmation());

        // Unknown-outcome gate blocks rewrites on that memo until reconciled
        ws.select_memo("srv-g1");
        ws.mark_job_unresolved(
            None,
            UnresolvedJob {
                memo_id: "srv-g1".into(),
                remote_memo_id: "srv-g1".into(),
                idempotency_key: "idem-1".into(),
                profile_id: "email".into(),
                profile_label: "Email".into(),
                target_id: "primary".into(),
                target_label: "Primary".into(),
                target_model: "llm.primary".into(),
                steering: String::new(),
                source_revision: 3,
                steering_revision: 0,
                live_draft_request: None,
            },
        );
        assert_eq!(ws.rewrite_blocker(), Some(RewriteBlocker::UnresolvedOutcome));

        // Recording reconciled output clears gate
        ws.record_remote_output(
            None,
            "srv-g1",
            MemoOutput {
                id: "out-99".into(),
                job_id: "job-99".into(),
                draft_handle: "remote-out-99".into(),
                profile_id: "email".into(),
                profile_label: "Email".into(),
                target_id: "primary".into(),
                target_label: "Primary".into(),
                target_model: "llm.primary".into(),
                steering: String::new(),
                mode: RouteMode::Base,
                identity: "llm.primary".into(),
                text: "Subject: Update\n\nHi,\n\nGlasses memo.\n\nBest,".into(),
                source_revision: 3,
                steering_revision: 0,
                created_at: 610,
            },
            Some("srv-g1".into()),
            Some(3),
            610,
        );
        assert_eq!(ws.rewrite_blocker(), None);
        assert_eq!(ws.active_memo().outputs.len(), 1);

        // Switching servers clears unresolved_jobs and pending_rewrite
        ws.mark_job_unresolved(
            None,
            UnresolvedJob {
                memo_id: "srv-g1".into(),
                remote_memo_id: "srv-g1".into(),
                idempotency_key: "idem-server-a".into(),
                profile_id: "email".into(),
                profile_label: "Email".into(),
                target_id: "primary".into(),
                target_label: "Primary".into(),
                target_model: "llm.primary".into(),
                steering: String::new(),
                source_revision: 3,
                steering_revision: 0,
                live_draft_request: None,
            },
        );
        assert!(!ws.unresolved_jobs.is_empty());
        ws.apply_remote_sync(
            "https://other.example.test".into(),
            builtin_targets(),
            Vec::new(),
            Vec::new(),
            700,
        );
        assert!(ws.unresolved_jobs.is_empty());
        assert!(ws.pending_rewrite.is_none());
        assert!(ws.needs_first_send_confirmation());

        // Disconnect clears pending_rewrite and resets cleanly to offline
        ws.update_transcript("Temp text".into(), 701);
        let _ = ws.begin_rewrite().unwrap();
        assert!(ws.pending_rewrite.is_some());
        ws.disconnect_remote();
        assert!(!ws.is_remote_connected());
        assert!(ws.pending_rewrite.is_none());
        assert_eq!(ws.settings.connection_mode, ConnectionMode::Offline);
        assert!(ws.remote_send_confirmed_url.is_none());
    }

    #[test]
    fn locally_edited_memo_remote_output_is_fresh_and_rekey_custom_profile_updates_selection() {
        let mut ws = WorkspaceState::new(100);
        // Edit locally 4 times before first remote rewrite -> source_revision = 4
        ws.update_transcript("v1".into(), 101);
        ws.update_transcript("v2".into(), 102);
        ws.update_transcript("v3".into(), 103);
        ws.update_transcript("v4 final".into(), 104);
        assert_eq!(ws.active_memo().source_revision, 4);

        let local_id = ws.active_memo_id.clone();
        let pending = ws.begin_rewrite().unwrap();
        assert_eq!(pending.source_revision, 4);

        // Stale/wrong job_id cannot clear pending_rewrite
        assert!(!ws.fail_pending_rewrite("wrong-job", StatusTone::Warning, "nope".into()));
        assert!(ws.pending_rewrite.is_some());

        // Remote output stamped with local pending.source_revision is NOT falsely stale!
        let out = crate::scribe_client::RemoteOutput {
            id: "out-remote-1".into(),
            job_id: "srv-job-1".into(),
            profile_id: FREEFORM_PROFILE_ID.into(),
            profile_label: "Freeform".into(),
            target_id: "voice".into(),
            target_label: "Voice LLM".into(),
            target_model: "llm.voice".into(),
            model: "llm.voice".into(),
            mode: "base".into(),
            source: String::new(),
            idempotency_key: String::new(),
            steering: String::new(),
            text: "v4 final polished".into(),
            source_revision: 1, // server starts at revision 1!
            steering_revision: 0,
            created_at: 105,
        }
        .into_memo_output(
            &pending.profile_id,
            &pending.profile_label,
            &pending.target_id,
            &pending.target_label,
            &pending.target_model,
            pending.source_revision,
            pending.steering_revision,
            true,
        );

        ws.record_remote_output(
            Some(&pending.job_id),
            &local_id,
            out.clone(),
            Some("srv-m1".into()),
            Some(1),
            106,
        );
        assert!(ws.pending_rewrite.is_none());
        assert!(!ws.active_memo().output_is_stale(&out));

        // Rekeying custom profile adopts server-assigned ID across catalog & active memo
        let created = ws
            .create_custom_profile(ProfileInput {
                id: None,
                label: "Team Sync".into(),
                description: "Notes".into(),
                prompt: "Summarize".into(),
                default_target: None,
            })
            .unwrap();
        ws.select_profile(&created.id, 107);
        ws.select_compose_target("primary");
        let other = ws.duplicate_profile("tasks").unwrap();
        for invalid_id in ["", " ", "bad/id", "email", FREEFORM_PROFILE_ID, &other.id] {
            assert!(!ws.rekey_custom_profile(&created.id, invalid_id));
            assert_eq!(ws.last_compose_profile_id, created.id);
            assert!(ws.find_profile(&created.id).is_some());
        }
        assert!(ws.rekey_custom_profile(&created.id, "srv-prof-42"));
        assert!(ws.find_profile(&created.id).is_none());
        assert!(ws.find_profile("srv-prof-42").is_some());
        assert_eq!(ws.active_memo().selected_profile_id, "srv-prof-42");
        assert_eq!(ws.last_compose_profile_id, "srv-prof-42");
        assert_eq!(
            ws.last_compose_target_ids
                .get("srv-prof-42")
                .map(String::as_str),
            Some("primary")
        );

        ws.delete_custom_profile("srv-prof-42").unwrap();
        assert_eq!(ws.last_compose_profile_id, FREEFORM_PROFILE_ID);
        assert!(!ws.last_compose_target_ids.contains_key("srv-prof-42"));
    }

    #[test]
    fn live_mic_meter_preview_audio_upload_lock_and_server_auth_ref() {
        let mut ws = WorkspaceState::new(100);
        // Server auth ref accepts non-secret keychain label and rejects raw keys.
        assert_eq!(
            ws.set_server_auth_ref("  keychain:scribe-token  ").unwrap(),
            "keychain:scribe-token"
        );
        assert_eq!(ws.settings.server_auth_ref, "keychain:scribe-token");
        assert!(ws.set_server_auth_ref("sk-raw-secret").is_err());

        // Offline synthetic recording labels itself as synthetic preview.
        assert!(ws.start_recording());
        assert!(ws.source_status().2.contains("(synthetic preview)"));
        assert!(ws.cancel_recording(100));

        // Live mic recording labels itself as live preview from tick 0 and overrides waveform.
        assert!(ws.start_live_mic_recording());
        assert!(ws.source_status().2.contains("live transcript preview"));
        assert!(!ws.source_status().2.contains("synthetic"));
        assert!(ws.update_live_recording_meter(2_400, [0.25, 0.50, 0.75, 1.0]));
        assert_eq!(ws.recording_elapsed_label().as_deref(), Some("0:02"));
        let lv = ws.recording_waveform_levels();
        assert!((lv[0] - 0.25).abs() < 0.02);
        assert!((lv[3] - 1.0).abs() < 0.02);

        // Trailing preview replaces live preview cleanly without duplicating phrases.
        assert!(ws.set_live_preview_transcript("First pass", 101));
        assert_eq!(ws.active_memo().transcript, "First pass");
        assert!(ws.set_live_preview_transcript("First pass refined", 102));
        assert_eq!(ws.active_memo().transcript, "First pass refined");

        // A formatted preview is what the person sees while recording. It retains raw
        // segments separately and refuses a replayed or out-of-order response.
        assert!(ws.set_live_preview_result(
            "Buy milk.",
            "- [ ] Buy milk.",
            1,
            103,
        ));
        assert_eq!(ws.active_memo().transcript, "- [ ] Buy milk.");
        assert_eq!(ws.live_preview_draft(), "- [ ] Buy milk.");
        assert!(!ws.set_live_preview_result(
            "Actually buy tea.",
            "- [ ] Buy tea.",
            1,
            104,
        ));
        assert!(ws.set_live_preview_result(
            "Actually buy tea.",
            "- [ ] Buy tea.",
            2,
            105,
        ));
        assert_eq!(ws.active_memo().transcript, "- [ ] Buy tea.");

        let (prior, preview) = ws.finish_remote_recording_capture().expect("capture state");
        assert_eq!(prior, "");
        assert_eq!(preview, "- [ ] Buy tea.");
        assert!(!ws.is_recording());

        // Audio upload lock blocks both new recordings and Rewrite (RewriteBlocker::UploadingAudio).
        ws.audio_upload_in_flight = true;
        assert!(ws.workspace_locked());
        assert!(!ws.start_recording());
        assert_eq!(ws.rewrite_blocker(), Some(RewriteBlocker::UploadingAudio));
        ws.disconnect_remote();
        assert!(!ws.audio_upload_in_flight);

        // Case A: Recording from a blank local memo with live preview leaves ZERO ghost duplicate.
        let mut blank_ws = WorkspaceState::new(200);
        let blank_id = blank_ws.active_memo_id.clone();
        assert!(blank_ws.start_live_mic_recording());
        assert!(blank_ws.set_live_preview_transcript("Live preview snippet", 201));
        let (blank_prior, _) = blank_ws.finish_remote_recording_capture().unwrap();
        assert_eq!(blank_prior, "");
        let mut srv_a = MemoRecord::empty("srv-mic-9", 202, MemoOrigin::DesktopMic);
        srv_a.remote_id = Some("srv-mic-9".into());
        srv_a.remote_revision = 1;
        srv_a.transcript = "Server transcribed memo".into();
        srv_a.raw_transcript = "Server transcribed memo".into();
        blank_ws.complete_remote_recording_memo(
            &blank_id,
            blank_prior,
            srv_a,
            "Transcribed.".into(),
            202,
        );
        assert_eq!(blank_ws.active_memo_id, "srv-mic-9");
        assert_eq!(blank_ws.memos.len(), 1);

        // Case B: Recording while viewing an existing memo preserves its original transcript in History.
        let mut existing_ws = WorkspaceState::new(300);
        let orig_id = existing_ws.active_memo_id.clone();
        existing_ws.update_transcript("Original important note".into(), 301);
        assert!(existing_ws.start_live_mic_recording());
        assert!(existing_ws.set_live_preview_transcript("Live mic preview text", 302));
        let (orig_prior, _) = existing_ws.finish_remote_recording_capture().unwrap();
        assert_eq!(orig_prior, "Original important note");
        let mut srv_b = MemoRecord::empty("srv-mic-10", 303, MemoOrigin::DesktopMic);
        srv_b.remote_id = Some("srv-mic-10".into());
        srv_b.remote_revision = 1;
        srv_b.transcript = "Final server mic transcript".into();
        srv_b.raw_transcript = "Final server mic transcript".into();
        existing_ws.complete_remote_recording_memo(
            &orig_id,
            orig_prior,
            srv_b,
            "Transcribed.".into(),
            303,
        );
        assert_eq!(existing_ws.active_memo_id, "srv-mic-10");
        assert_eq!(existing_ws.memos.len(), 2);
        let restored = existing_ws
            .memos
            .iter()
            .find(|m| m.id == orig_id)
            .expect("original memo preserved in History");
        assert_eq!(restored.transcript, "Original important note");
    }
}
