const SAMPLE_RATE = 16_000;
const MAX_SAMPLES = SAMPLE_RATE * 60 * 5;
const SPEECH_THRESHOLD = 140;
const PAUSE_SAMPLES = Math.round(SAMPLE_RATE * 0.65);
const MAX_PREVIEW_SAMPLES = SAMPLE_RATE * 12;

function browserError(message, properties = {}) {
  return Object.assign(new Error(message), properties);
}

function sleep(milliseconds) {
  return new Promise(resolve => setTimeout(resolve, milliseconds));
}

function wavBlob(chunks) {
  const samples = chunks.reduce((sum, chunk) => sum + chunk.length, 0);
  const header = new ArrayBuffer(44);
  const data = new DataView(header);
  const text = (offset, value) => {
    for (const character of value) data.setUint8(offset++, character.charCodeAt(0));
  };
  text(0, 'RIFF');
  data.setUint32(4, 36 + samples * 2, true);
  text(8, 'WAVEfmt ');
  data.setUint32(16, 16, true);
  data.setUint16(20, 1, true);
  data.setUint16(22, 1, true);
  data.setUint32(24, SAMPLE_RATE, true);
  data.setUint32(28, SAMPLE_RATE * 2, true);
  data.setUint16(32, 2, true);
  data.setUint16(34, 16, true);
  text(36, 'data');
  data.setUint32(40, samples * 2, true);
  return new Blob([header, ...chunks], { type: 'audio/wav' });
}

function rms(chunk) {
  let total = 0;
  for (const sample of chunk) total += sample * sample;
  return Math.sqrt(total / chunk.length);
}

function validatePreview(preview, revision, session) {
  if (preview?.clientRevision !== revision || typeof preview.draft !== 'string' || typeof preview.transcript !== 'string'
    || preview.profile !== session.profile || preview.target !== session.target) {
    throw browserError('Scribe returned an unexpected live revision.');
  }
  const transcript = preview.transcript;
  if ((transcript.trim() && !preview.draft.trim()) || (!transcript.trim() && preview.draft !== session.draft)) {
    throw browserError('Scribe returned an invalid live draft.');
  }
}

function isRetryable(error) {
  return error?.status === 503 || error?.status === 504 || !Number.isInteger(error?.status);
}

export function validateMemo(memo, expectedId = null) {
  if (typeof memo?.id !== 'string' || !/^[a-zA-Z0-9_-]+$/.test(memo.id)
    || (expectedId !== null && expectedId !== memo.id)
    || !Number.isInteger(memo.transcriptRevision) || memo.transcriptRevision < 1
    || (memo.transcript !== null && typeof memo.transcript !== 'string')
    || !Array.isArray(memo.outputs) || !memo.outputs.every(output =>
      typeof output?.id === 'string' && !!output.id && typeof output.text === 'string'
      && typeof output.profile === 'string' && typeof output.target === 'string'
      && (output.steering == null || typeof output.steering === 'string'))) {
    throw browserError('Scribe returned an invalid memo.');
  }
  return memo;
}

// A busy or failed transcription can still leave a durable recording on the server.
export async function uploadAudioMemo(api, form, timeoutMs) {
  let memo;
  try {
    memo = await api('/v1/memos', { method: 'POST', body: form, timeoutMs });
  } catch (error) {
    const id = error?.data?.id;
    if (![502, 503].includes(error.status) || typeof id !== 'string' || !/^[a-zA-Z0-9_-]+$/.test(id)) throw error;
    memo = await api(`/v1/memos/${encodeURIComponent(id)}`, { timeoutMs: 30_000 });
    return validateMemo(memo, id);
  }
  return validateMemo(memo);
}

export async function listMicrophones() {
  if (!navigator.mediaDevices?.getUserMedia) {
    throw browserError('This browser cannot record from a microphone.');
  }
  const stream = await navigator.mediaDevices.getUserMedia({ audio: true, video: false });
  try {
    const devices = await navigator.mediaDevices.enumerateDevices();
    return devices
      .filter(device => device.kind === 'audioinput' && device.deviceId)
      .map(device => ({ deviceId: device.deviceId, label: device.label || 'Microphone' }));
  } finally {
    stream.getTracks().forEach(track => track.stop());
  }
}

export async function createBrowserDictation({
  api,
  profile,
  target,
  steering = '',
  deviceId = '',
  onUpdate = () => {},
  onLevel = () => {},
  onError = () => {},
  onEnded = () => {},
}) {
  if (!navigator.mediaDevices?.getUserMedia || typeof MediaStreamTrackProcessor !== 'function') {
    throw browserError('This browser does not support live microphone capture.');
  }
  if (!profile || !target) throw browserError('Choose a profile and model before recording.');
  if (new TextEncoder().encode(steering).length > 2048) {
    throw browserError('Instructions exceed the 2048-byte limit.');
  }

  const session = {
    active: true,
    cancelled: false,
    stopped: false,
    stopping: false,
    stream: null,
    source: null,
    monoTrack: null,
    context: null,
    reader: null,
    previewController: null,
    reading: null,
    full: [],
    pending: [],
    queue: [],
    pendingSamples: 0,
    quietSamples: 0,
    hasSpeech: false,
    sampleCount: 0,
    revision: 0,
    draft: '',
    transcript: '',
    profile,
    target,
    steering,
    busy: false,
    pausedError: null,
    captureError: null,
    uploaded: false,
    memo: null,
    endedNotified: false,
    idempotencyKey: crypto.randomUUID(),
  };

  const stopTracks = () => session.stream?.getTracks().forEach(track => track.stop());
  const notifyEnded = () => {
    if (session.endedNotified) return;
    session.endedNotified = true;
    onEnded();
  };

  async function submitPreview() {
    if (session.busy || session.pausedError || !session.queue.length || session.cancelled) return;
    session.busy = true;
    try {
      while (session.queue.length && !session.cancelled) {
        const revision = session.revision + 1;
        const form = new FormData();
        form.append('audio', session.queue[0], 'preview.wav');
        form.append('profile', session.profile);
        form.append('target', session.target);
        form.append('steering', session.steering);
        form.append('priorDraft', session.draft);
        form.append('clientRevision', String(revision));
        let preview;
        for (let attempt = 0; ; attempt += 1) {
          if (session.cancelled) return;
          try {
            session.previewController = new AbortController();
            preview = await api('/v1/memos/preview', {
              method: 'POST', body: form, timeoutMs: 100_000, controller: session.previewController,
            });
            break;
          } catch (error) {
            if (error?.status !== 503 || attempt >= 2) throw error;
            await sleep(700 * (attempt + 1));
          }
        }
        if (session.cancelled) return;
        validatePreview(preview, revision, session);
        session.queue.shift();
        session.revision = revision;
        session.draft = preview.draft;
        if (preview.transcript.trim()) {
          session.transcript = [session.transcript, preview.transcript].filter(Boolean).join('\n');
        }
        if (!session.cancelled) onUpdate({ transcript: session.transcript, draft: session.draft });
      }
    } catch (error) {
      if (session.cancelled) return;
      session.pausedError = error;
      onError(error);
    } finally {
      session.busy = false;
    }
  }

  function queuePending() {
    if (session.cancelled) return;
    if (session.hasSpeech && session.pending.length) session.queue.push(wavBlob(session.pending));
    session.pending = [];
    session.pendingSamples = 0;
    session.quietSamples = 0;
    session.hasSpeech = false;
    void submitPreview();
  }

  function accept(chunk) {
    if (!session.active || session.cancelled || !chunk.length) return;
    session.full.push(chunk);
    session.sampleCount += chunk.length;
    const level = rms(chunk);
    if (!session.cancelled) onLevel(Math.min(1, level / 4000));
    session.pending.push(chunk);
    session.pendingSamples += chunk.length;
    if (level > SPEECH_THRESHOLD) {
      session.hasSpeech = true;
      session.quietSamples = 0;
    } else {
      session.quietSamples += chunk.length;
    }
    if (!session.hasSpeech && session.pendingSamples > SAMPLE_RATE / 2) {
      session.pendingSamples -= session.pending.shift().length;
    }
    if (session.hasSpeech && (session.quietSamples >= PAUSE_SAMPLES || session.pendingSamples >= MAX_PREVIEW_SAMPLES)) {
      queuePending();
    }
    if (session.sampleCount >= MAX_SAMPLES) notifyEnded();
  }

  try {
    session.context = new AudioContext({ sampleRate: SAMPLE_RATE, sinkId: { type: 'none' } });
    await session.context.resume();
    session.stream = await navigator.mediaDevices.getUserMedia({
      audio: { deviceId: deviceId ? { exact: deviceId } : undefined, channelCount: 1 },
      video: false,
    });
    session.source = session.context.createMediaStreamSource(session.stream);
    const destination = session.context.createMediaStreamDestination();
    destination.channelCount = 1;
    session.source.connect(destination);
    session.monoTrack = destination.stream.getAudioTracks()[0];
    session.reader = new MediaStreamTrackProcessor({ track: session.monoTrack }).readable.getReader();
    const label = session.stream.getAudioTracks()[0].label || 'Microphone';
    session.reading = (async () => {
      try {
        while (session.active) {
          const { value: frame, done } = await session.reader.read();
          if (done) break;
          try {
            if (frame.sampleRate !== SAMPLE_RATE || frame.numberOfChannels !== 1) {
              throw browserError('Browser returned an unsupported audio format.');
            }
            const chunk = new Int16Array(frame.numberOfFrames);
            frame.copyTo(chunk, { planeIndex: 0, format: 's16-planar' });
            accept(chunk);
          } finally {
            frame.close();
          }
        }
        if (session.active && !session.cancelled && !session.stopping) notifyEnded();
      } catch (error) {
        if (session.active && !session.cancelled && !session.stopping) {
          session.captureError = error;
          onError(error);
          notifyEnded();
        }
      }
    })();
    session.stream.getAudioTracks()[0].onended = () => {
      if (session.active && !session.stopped) notifyEnded();
    };

    async function stopCapture() {
      if (session.stopped) return;
      session.stopped = true;
      session.stopping = true;
      stopTracks();
      await sleep(80);
      session.source?.disconnect();
      await session.reader?.cancel().catch(() => {});
      await session.reading;
      session.active = false;
      session.monoTrack?.stop();
      await session.context?.close();
      queuePending();
    }

    async function readSavedMemo() {
      const id = session.memo.id;
      return validateMemo(await api(`/v1/memos/${encodeURIComponent(id)}`, { timeoutMs: 30_000 }), id);
    }

    async function finishSave() {
      while (session.busy) await sleep(100);
      if (session.captureError) {
        throw Object.assign(session.captureError, { retryable: false, capturedAudio: session.sampleCount > 0 });
      }
      if (session.pausedError) throw Object.assign(session.pausedError, { retryable: true });
      if (!session.sampleCount) return { memo: null, draft: '' };
      try {
        if (!session.memo) {
          if (session.uploaded) throw browserError('Check History before trying to save again.', { retryable: false });
          session.uploaded = true;
          const upload = new FormData();
          upload.append('audio', wavBlob(session.full), 'recording.wav');
          upload.append('durationMs', String(Math.round(session.sampleCount * 1000 / SAMPLE_RATE)));
          upload.append('origin', 'web');
          session.memo = await uploadAudioMemo(api, upload, 100_000);
        }
        if (!session.draft.trim()) {
          const memo = await readSavedMemo();
          session.full = [];
          return { memo, draft: '' };
        }
        const expectedRevision = session.memo.transcriptRevision;
        const saved = await api(`/v1/memos/${encodeURIComponent(session.memo.id)}/live-draft`, {
          method: 'POST',
          headers: { 'Idempotency-Key': session.idempotencyKey },
          json: {
            profile: session.profile,
            target: session.target,
            steering: session.steering,
            draft: session.draft,
            expectedRevision,
            clientRevision: session.revision,
          },
          timeoutMs: 100_000,
        });
        const matchesDraft = output => output?.text === session.draft && output.profile === session.profile
          && output.target === session.target && output.idempotencyKey === session.idempotencyKey
          && output.transcriptRevision === expectedRevision && output.clientRevision === session.revision;
        if (!matchesDraft(saved?.output)) throw browserError('Saved draft did not match the visible draft.');
        const memo = await readSavedMemo();
        if (!memo.outputs.some(output => output.id === saved.output.id && matchesDraft(output))) {
          throw browserError('Cannot verify the saved draft in History.');
        }
        session.full = [];
        return { memo, draft: session.draft };
      } catch (error) {
        if (session.uploaded && !session.memo) {
          throw browserError('Upload unconfirmed. Check History before uploading again.', { retryable: false });
        }
        throw Object.assign(error, { retryable: error.retryable ?? isRetryable(error) });
      }
    }

    return {
      label,
      get ended() { return session.endedNotified || session.stream.getAudioTracks()[0].readyState === 'ended'; },
      stop: async () => {
        await stopCapture();
        return finishSave();
      },
      recoverAudio: () => wavBlob(session.full),
      retry: async () => {
        session.pausedError = null;
        await submitPreview();
        return finishSave();
      },
      cancel: async () => {
        session.cancelled = true;
        session.previewController?.abort('cancel');
        await stopCapture();
        session.full = [];
        session.queue = [];
      },
    };
  } catch (error) {
    session.active = false;
    stopTracks();
    await session.context?.close().catch(() => {});
    throw error;
  }
}
