import { pageText, paginate } from './paging.js';
import {
  CONFIG_STORAGE_KEY,
  KEY_STORAGE_KEY,
  TEXT_SCALE_VALUES,
  buildAuthHeaders,
  formatHostLabel,
  normalizeConfig,
  urlOrigin,
  validateApiKey,
  validateServerUrl,
} from './config.js';

const MAX_MEMO_MS = 5 * 60 * 1000;
const UPLOAD_TIMEOUT_MS = 90_000;
const PROCESS_TIMEOUT_MS = 60_000; // server bounds the LLM at 45 s
const PREVIEW_EVERY_MS = 2000;
const PREVIEW_WINDOW_FRAMES = 1500;
const PREVIEW_TIMEOUT_MS = 8000;
const GLASSES_CHARS = 280; // live text only: ~7 wrapped lines on the 600x350 card; results page instead
const HUD_MAX_RETRIES = 6;

const studio = new URLSearchParams(location.search).get('studio') === '1';
document.documentElement.classList.toggle('studio', studio);
let gm, opusRecordingToOgg;
let dictation = null;
let studioAudio;
let provisionedProfile = null;
let provisionedUrl = '';
let preferredProfile = null;
const preferredTargets = new Map();
let theme = 'system';
const $ = (id) => document.getElementById(id);

const PILL_TEXT = {
  idle: 'Ready',
  unconfigured: 'Setup needed',
  recording: 'Recording',
  uploading: 'Working',
  starting: 'Starting',
  error: 'Error',
  connecting: 'Connecting',
};

const CAN_SHARE = typeof navigator !== 'undefined' && typeof navigator.share === 'function';

// Config & display preferences
let config = normalizeConfig({});
let apiKey = '';
let pendingClearKey = false;
let storageAvailable = false;
let settingsOpen = false;
let userMutatedSettings = false;
let activeTab = 'compose';
let configGeneration = 0;
let captureToken = 0;
let lifecycleState = 'running';

// Recording state: starting -> idle -> starting -> recording -> uploading -> idle
let state = 'starting';
let capture = null;
let consumer = null;
let frames = []; // one Uint8Array per 20 ms Opus frame
let droppedFrames = 0;
let previewTimer = null;
let previewBusy = false;
let previewedFrames = 0;
let previewAbort = null;
let uploadAbort = null;
let loadProfilesAbort = null;
let loadHistoryAbort = null;
let rewriteAbort = null;
let clockTimer = null;
let startedAt = 0;
let cancelled = false;
let closed = false;
let pendingUpload = null; // { ogg, durationMs, droppedFrames } kept after a failed upload so it can be retried

// Scribe state (profiles, targets, active memo + notebook page, history).
let scribeServer = false;
let profiles = [];
let targets = [];
let historyCount = 0;
let selectedProfile = null;
let currentMemo = null; // { id, transcript, outputs: [] }
let notebookEntries = []; // [{ profile, profileLabel, target, text, ms, state?: 'pending'|'failed' }]
let activeOutputIndex = -1;
let pager = null; // the result on the glasses, split into pages: { pages, index }
let glassesOpen = true; // false after Hold closes the glasses view

// Serialized HUD writer state
let pageCreated = false;
let hudRetryTimer = null;
let hudRetryCount = 0;
let lastHud = null; // { text, paging } for bounded retry when web_bridge.gmp is still booting
let hudInFlight = false;
let hudQueued = null;

// Copy sheet focus restore
let copySheetOpener = null;

// SDK teardown handles
const sdkUnsubs = [];
let deviceSubId = null;

const tail = (text, n) => (text.length > n ? `…${text.slice(-n)}` : text);
const clock = (ms) => `${Math.floor(ms / 60000)}:${String(Math.floor(ms / 1000) % 60).padStart(2, '0')}`;
const when = (iso) => new Date(iso || Date.now()).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
const NO_TRANSCRIPT = 'Transcription failed. The audio is kept on your server.';
const memoText = (memo) => (memo?.outputs?.length ? memo.outputs[memo.outputs.length - 1].text
  : memo?.transcript == null ? NO_TRANSCRIPT : memo.transcript || '(empty transcript)');
const isConfigured = () => Boolean(config.serverUrl);

// ---------- safe storage & display preferences ----------

async function storageGet(key) {
  if (!storageAvailable) return null;
  try {
    if (studio) return JSON.parse(localStorage.getItem(key));
    const res = await gm.storage.get(key);
    return res?.value ?? null;
  } catch {
    return null;
  }
}

async function storageSet(key, value) {
  if (!storageAvailable) return false;
  try {
    if (studio) {
      if (key !== CONFIG_STORAGE_KEY) return false;
      localStorage.setItem(key, JSON.stringify({
        ...value, theme, preferredProfile, preferredTargets: Object.fromEntries(preferredTargets),
      }));
    } else await gm.storage.set(key, value);
    return true;
  } catch {
    return false;
  }
}

async function storageRemove(key) {
  if (!storageAvailable) return false;
  try {
    if (studio) localStorage.removeItem(key);
    else await gm.storage.remove(key);
    return true;
  } catch {
    return false;
  }
}

function showGlassesConnection(connected) {
  const el = $('glasses-state');
  el.textContent = connected === true ? 'Connected' : connected === false ? 'Disconnected' : 'Unknown';
  el.dataset.tone = connected === true ? 'ok' : connected === false ? 'bad' : 'muted';
}

function applyDisplayPreferences() {
  if (studio) {
    const preferDark = matchMedia('(prefers-color-scheme: dark)').matches;
    document.documentElement.dataset.theme = theme === 'system' ? (preferDark ? 'dark' : 'light') : theme;
    $('browser-theme').value = theme;
  }
  const scale = TEXT_SCALE_VALUES[config.textScale] || '1';
  document.documentElement.style.setProperty('--text-scale', scale);
  $('rewrite').dataset.ruled = String(config.ruledPaper !== false);
  $('cfg-ruled-paper').checked = config.ruledPaper !== false;
  for (const button of $('cfg-text-scale').querySelectorAll('button')) {
    const selected = button.dataset.scale === config.textScale;
    button.setAttribute('aria-checked', String(selected));
    button.tabIndex = selected ? 0 : -1;
  }
}

function updateConnectionChrome(status = null) {
  const dot = $('conn-dot');
  const sub = $('conn-sub');
  const foot = $('foot');
  if (!isConfigured()) {
    dot.dataset.state = 'unconfigured';
    sub.textContent = studio ? 'Offline' : 'Offline · configure your server';
    foot.textContent = 'Configure your own Anvil Scribe server in Settings. Nothing is sent until you connect.';
    return;
  }
  const host = formatHostLabel(config.serverUrl);
  if (status === 'error') {
    dot.dataset.state = 'error';
    sub.textContent = studio ? 'Disconnected' : `Unable to reach ${host}`;
  } else {
    dot.dataset.state = 'connected';
    sub.textContent = studio ? 'Connected' : `Connected · ${host}`;
  }
  foot.textContent = studio ? `Audio and text go to ${host}.`
    : `Audio and text go only to ${host}. Nothing is sent to MemoMind or a third-party cloud.`;
}

function updateTabCounts() {
  $('tab-history-count').textContent = historyCount > 0 ? `(${historyCount})` : '';
  $('tab-profiles-count').textContent = profiles.length > 0 ? `(${profiles.length})` : '';
}

// ---------- small helpers ----------

async function api(path, {
  method = 'GET',
  json,
  body,
  headers = {},
  timeoutMs = 15000,
  baseUrl = config.serverUrl,
  token = apiKey,
  controller = new AbortController(),
} = {}) {
  if (!baseUrl) throw new Error('No Anvil Scribe server configured.');
  const timer = setTimeout(() => controller.abort('timeout'), timeoutMs);
  try {
    const extra = json !== undefined ? { 'Content-Type': 'application/json' } : {};
    const init = {
      method,
      credentials: 'omit',
      redirect: 'error',
      headers: buildAuthHeaders(token, { ...headers, ...extra }),
      signal: controller.signal,
    };
    if (json !== undefined) init.body = JSON.stringify(json);
    else if (body) init.body = body;
    const response = await fetch(baseUrl + path, init);
    const data = response.status === 204 ? null : await response.json().catch(() => null);
    if (!response.ok) {
      const error = new Error(data?.error || `server answered HTTP ${response.status}`);
      error.status = response.status;
      error.data = data;
      throw error;
    }
    return data;
  } catch (error) {
    if (controller.signal.reason === 'timeout') {
      throw new Error('The server did not answer in time. Check History before repeating a save.');
    }
    throw error;
  } finally {
    clearTimeout(timer);
  }
}

let toastTimer = null;
function toast(message) {
  const node = $('toast');
  node.textContent = message;
  node.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { node.hidden = true; }, 1600);
}

function openCopySheet(text) {
  copySheetOpener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const sheet = $('copy-sheet');
  $('app-main').inert = true;
  $('copy-text').value = text;
  sheet.hidden = false;
  $('copy-text').focus();
  $('copy-text').select();
}

function closeCopySheet() {
  const sheet = $('copy-sheet');
  if (sheet.hidden) return;
  sheet.hidden = true;
  $('app-main').inert = false;
  copySheetOpener?.focus();
  copySheetOpener = null;
}

async function copyText(text, what) {
  try {
    await navigator.clipboard.writeText(text);
    return toast(`Copied ${what}`);
  } catch {
    // Older WebViews: try the legacy copy command on a hidden textarea.
  }
  const area = Object.assign(document.createElement('textarea'), { value: text });
  area.setAttribute('readonly', '');
  area.style.position = 'fixed';
  area.style.opacity = '0';
  document.body.append(area);
  area.select();
  let ok = false;
  try { ok = document.execCommand('copy'); } catch { ok = false; }
  area.remove();
  if (ok) return toast(`Copied ${what}`);
  openCopySheet(text);
}

async function shareText(text, title) {
  if (!CAN_SHARE || !text) return;
  try {
    await navigator.share({ title: title || 'Anvil Scribe', text });
  } catch (error) {
    if (error?.name !== 'AbortError') toast('Share unavailable');
  }
}

function copyButton(getText, what) {
  const button = Object.assign(document.createElement('button'), { type: 'button', className: 'btn-ghost', textContent: 'Copy' });
  button.addEventListener('click', () => void copyText(getText(), what));
  return button;
}

function clearHudRetry() {
  clearTimeout(hudRetryTimer);
  hudRetryTimer = null;
}

// Serialized single text card on the glasses. Failures here must never lose the recording itself.
function showOnGlasses(text, paging = false) {
  if (studio) return Promise.resolve();
  if (!paging) pager = null;
  lastHud = { text, paging };
  if (closed) return Promise.resolve();
  if (!glassesOpen) { // anything new to show reopens the view closed by Hold
    glassesOpen = true;
    pageCreated = false;
  }
  hudQueued = { text, paging };
  if (hudInFlight) return Promise.resolve();
  return drainHudQueue();
}

async function drainHudQueue() {
  hudInFlight = true;
  try {
    while (hudQueued !== null && !closed && glassesOpen) {
      const next = hudQueued;
      hudQueued = null;
      try {
        if (!pageCreated) {
          await gm.display.createPage();
          if (closed || !glassesOpen) return;
          pageCreated = true;
        }
        await gm.display.updateText({ id: 1, x: 20, y: 20, width: 560, height: 310, border: 1, radius: 8, text: next.text });
        hudRetryCount = 0;
        clearHudRetry();
      } catch (error) {
        pageCreated = false;
        console.warn('glasses display failed', error);
        if (error?.code === 'CAPABILITY_UNAVAILABLE' && glassesOpen && !closed && lifecycleState === 'running' && hudRetryCount < HUD_MAX_RETRIES && !hudRetryTimer) {
          const waitMs = Math.min(4000, 800 * (2 ** hudRetryCount));
          hudRetryCount += 1;
          hudRetryTimer = setTimeout(() => {
            hudRetryTimer = null;
            if (!closed && glassesOpen && lifecycleState === 'running' && lastHud) {
              void showOnGlasses(lastHud.text, lastHud.paging);
            }
          }, waitMs);
        }
        break;
      }
    }
  } finally {
    hudInFlight = false;
  }
}

function showResult(text) {
  pager = { pages: paginate(text), index: 0 };
  return showOnGlasses(pageText(pager.pages, 0), true);
}

// ---------- recording ----------

function oggFromFrames(start = 0) {
  const slice = frames.slice(start);
  const data = new Uint8Array(slice.reduce((n, f) => n + f.length, 0));
  let offset = 0;
  for (const f of slice) { data.set(f, offset); offset += f.length; }
  return opusRecordingToOgg({ data, frameLengths: slice.map((f) => f.length) });
}

function setLive(text, mode) {
  if (studio) {
    $('browser-transcript').value = mode === 'placeholder' ? '' : text;
    if (mode !== 'streaming') $('browser-transcript').scrollTop = 0;
    return;
  }
  const live = $('live');
  live.textContent = text;
  live.className = `live-text ${mode}`;
}

function setState(next, message, pillState = next) {
  state = next;
  const button = $('record');
  button.dataset.state = next;
  button.disabled = closed || !isConfigured() || next === 'uploading' || next === 'starting';
  button.setAttribute('aria-label', next === 'recording' ? 'Stop and transcribe' : 'Start recording');
  if (studio) {
    button.setAttribute('aria-pressed', String(next === 'recording'));
    button.title = next === 'recording' ? 'Stop and save' : 'Start recording';
    button.setAttribute('aria-label', button.title);
    $('view-compose').dataset.state = next;
    $('browser-import').hidden = $('new-memo').hidden = next === 'recording';
    $('timer').parentElement.hidden = next !== 'recording';
    $('browser-cancel').hidden = next !== 'recording';
    $('browser-level').hidden = next !== 'recording';
  }
  $('rec-wave').hidden = next !== 'recording';
  $('pill').dataset.state = pillState;
  $('pill').textContent = PILL_TEXT[pillState] ?? pillState;
  if (message !== undefined) $('status').textContent = message;
  if (studio) $('status').toggleAttribute('data-quiet', message === 'Ready');
  updateRunButton();
  updateRerunButton();
}

function startClock() {
  startedAt = Date.now();
  $('timer').textContent = '0:00';
  clearInterval(clockTimer);
  clockTimer = setInterval(() => { $('timer').textContent = clock(Date.now() - startedAt); }, 250);
}

function stopTimers() {
  clearInterval(previewTimer);
  clearInterval(clockTimer);
  previewTimer = null;
  clockTimer = null;
}

async function teardownActiveWork() {
  captureToken += 1;
  cancelled = true;
  stopTimers();
  previewAbort?.abort('reset');
  previewAbort = null;
  uploadAbort?.abort('reset');
  uploadAbort = null;
  loadProfilesAbort?.abort('reset');
  loadProfilesAbort = null;
  loadHistoryAbort?.abort('reset');
  loadHistoryAbort = null;
  rewriteAbort?.abort('reset');
  rewriteAbort = null;
  pendingUpload = null;
  $('retry').hidden = true;
  if (capture) {
    await endCapture();
  }
  frames = [];
  droppedFrames = 0;
  previewedFrames = 0;
}

// Best effort: a slow or failed preview never blocks recording or the final upload.
async function preview() {
  if (previewBusy || state !== 'recording' || !isConfigured() || lifecycleState !== 'running' || frames.length === previewedFrames) return;
  previewBusy = true;
  previewedFrames = frames.length;
  const session = capture;
  const gen = configGeneration;
  const controller = new AbortController();
  previewAbort = controller;
  try {
    const form = new FormData();
    form.append('audio', oggFromFrames(Math.max(0, frames.length - PREVIEW_WINDOW_FRAMES)), 'preview.ogg');
    const { transcript } = await api('/v1/memos/preview', {
      method: 'POST', body: form, timeoutMs: PREVIEW_TIMEOUT_MS, controller,
    });
    if (gen === configGeneration && state === 'recording' && capture === session && transcript) {
      setLive(transcript, 'streaming');
      void showOnGlasses(`REC · ${tail(transcript, GLASSES_CHARS)}`);
    }
  } catch {
    // keep recording; the next tick tries again
  } finally {
    if (previewAbort === controller) previewAbort = null;
    previewBusy = false;
  }
}

async function startRecording() {
  if (!isConfigured() || closed) return;
  const token = ++captureToken;
  const gen = configGeneration;
  frames = [];
  droppedFrames = 0;
  previewedFrames = 0;
  cancelled = false;
  setState('starting', 'Starting microphone…', 'starting');
  let session;
  try {
    session = await gm.audio.openCapture({
      codec: 'opus',
      sampleRate: 16000,
      channels: 1,
      profile: 'reliable',
      maxDurationMs: MAX_MEMO_MS,
      pickupMode: 'frontFocus',
      noiseReduction: true,
    });
  } catch (error) {
    if (closed || cancelled || gen !== configGeneration || token !== captureToken) return;
    throw error;
  }
  if (closed || cancelled || lifecycleState !== 'running' || gen !== configGeneration || token !== captureToken) {
    await session.stop().catch(() => {});
    return;
  }
  capture = session;
  setState('recording', 'Listening… press again to stop, double-press to cancel.');
  setLive('Listening…', 'placeholder');
  $('copy-raw').hidden = true;
  $('share-raw').hidden = true;
  startClock();
  void showOnGlasses('REC · Recording\nPress to stop · double-press to cancel');
  consumer = (async () => {
    const reader = session.stream.getReader();
    try {
      while (true) {
        const { value: chunk, done: ended } = await reader.read();
        if (ended) break;
        let offset = 0;
        for (const length of chunk.frameLengths) {
          frames.push(chunk.data.subarray(offset, offset + length));
          offset += length;
        }
        droppedFrames += chunk.droppedFrameCount;
      }
    } finally {
      reader.releaseLock();
    }
  })();
  previewTimer = setInterval(() => void preview(), PREVIEW_EVERY_MS);
  consumer.then(() => { if (state === 'recording' && capture === session && gen === configGeneration) void stopRecording(); },
    (error) => {
      if (capture !== session || state !== 'recording' || gen !== configGeneration) return;
      if (frames.length) void stopRecording();
      else fail(error);
    });
}

async function endCapture() {
  const session = capture;
  const activeConsumer = consumer;
  capture = null;
  consumer = null;
  stopTimers();
  previewAbort?.abort('capture-end');
  previewAbort = null;
  let result = { durationMs: frames.length * 20 };
  if (session) {
    try {
      result = await session.stop();
    } catch {
      result = { durationMs: frames.length * 20 };
    }
  }
  if (activeConsumer) await activeConsumer.catch(() => {});
  return result;
}

async function stopRecording() {
  if (!capture) return;
  const gen = configGeneration;
  setState('uploading', 'Finishing recording…');
  try {
    const result = await endCapture();
    if (cancelled || closed || gen !== configGeneration) return;
    if (frames.length === 0) {
      setState('idle', 'Nothing was recorded.');
      void showOnGlasses('No audio captured');
      return;
    }
    const ogg = oggFromFrames(0);
    await upload(ogg, result.durationMs, droppedFrames);
  } catch (error) {
    if (!closed && gen === configGeneration) fail(error);
  }
}

async function cancelRecording() {
  if (state !== 'recording' || !capture) return;
  const gen = configGeneration;
  cancelled = true;
  setState('uploading', 'Cancelling…');
  await endCapture();
  if (closed || gen !== configGeneration) return;
  frames = [];
  setState('idle', 'Cancelled. Nothing was saved.');
  setLive('Recording cancelled.', 'placeholder');
  $('timer').textContent = '0:00';
  void showOnGlasses('Recording cancelled\nNothing was saved');
}

async function upload(ogg, durationMs, dropped = 0) {
  if (!isConfigured() || closed) return;
  const gen = configGeneration;
  setState('uploading', `Transcribing ${(durationMs / 1000).toFixed(1)} s on your server…`);
  void showOnGlasses('Transcribing…');
  const form = new FormData();
  form.append('audio', ogg, `scribe-${Date.now()}.ogg`);
  form.append('durationMs', String(durationMs));
  form.append('droppedFrames', String(dropped));
  const controller = new AbortController();
  uploadAbort = controller;
  try {
    const memo = await api('/v1/memos', { method: 'POST', body: form, timeoutMs: UPLOAD_TIMEOUT_MS, controller });
    if (closed || gen !== configGeneration) return;
    pendingUpload = null;
    $('retry').hidden = true;
    memo.outputs = memo.outputs || [];
    loadIntoComposeView(memo);
    setState('idle', scribeServer ? 'Saved. Rewrite it in the Notebook, or copy as is.' : 'Saved to your server.');
    void (memo.transcript == null ? showOnGlasses('Transcription failed\nAudio kept on your server') : showResult(memo.transcript || '(empty transcript)'));
    if (scribeServer) void loadHistory(gen);
  } catch (error) {
    if (closed || gen !== configGeneration || controller.signal.reason === 'reset') return;
    pendingUpload = { ogg, durationMs, droppedFrames: dropped };
    fail(error);
    $('status').textContent += ' The recording is kept here: tap Retry upload.';
    $('retry').hidden = false;
  } finally {
    if (uploadAbort === controller) uploadAbort = null;
  }
}

function fail(error) {
  stopTimers();
  previewAbort?.abort('fail');
  previewAbort = null;
  if (capture) {
    const activeCapture = capture;
    capture = null;
    void activeCapture.stop().catch(() => {});
  }
  setState('idle', `${error?.code ? `${error.code}: ` : ''}${error?.message || String(error)}`, 'error');
  void showOnGlasses(`Failed\n${error?.message || String(error)}`);
}

async function toggleRecording() {
  if (state !== 'idle' && state !== 'recording') return;
  if (!isConfigured()) return;
  if (studio) return state === 'recording' ? finishDictation() : startDictation();
  try {
    if (state === 'recording') await stopRecording();
    else await startRecording();
  } catch (error) {
    fail(error);
  }
}

// ---------- Compose Source & Notebook (desktop studio parity) ----------

function profileLabel(output) {
  if (output.profileLabel && output.profileLabel !== output.profile) return output.profileLabel;
  if (output.profile === 'freeform') return 'Freeform';
  return profiles.find(profile => profile.id === output.profile)?.label || output.profile || 'Rewrite';
}

function targetLabel(targetId) {
  return targets.find((t) => t.id === targetId)?.label || targetId || '';
}

function updateRerunButton() {
  const entry = notebookEntries[activeOutputIndex];
  if (studio) {
    const remove = $('browser-delete-output');
    remove.hidden = !entry?.id || !!entry.state;
    remove.disabled = state !== 'idle' || transcriptEdited() || !!dictation || !scribeServer;
  }
  $('nb-rerun').disabled = (studio && (transcriptEdited() || !!dictation)) || !entry || entry.state === 'pending' || state !== 'idle' || !isConfigured();
}

function renderNotebook({ preserveFocus = false } = {}) {
  const container = $('notebook-pages');
  if (studio) {
    $('browser-draft').hidden = notebookEntries.length > 0;
    $('browser-draft-copy').hidden = notebookEntries.length > 0 || !$('browser-draft-text').textContent;
  }
  if (!notebookEntries.length) {
    container.hidden = true;
    $('notebook-tabs').replaceChildren();
    $('nb-title').textContent = '';
    $('nb-meta').textContent = '';
    $('nb-text').textContent = '';
    $('notebook-sheet').removeAttribute('aria-labelledby');
    activeOutputIndex = -1;
    return;
  }
  if (activeOutputIndex < 0 || activeOutputIndex >= notebookEntries.length) {
    activeOutputIndex = notebookEntries.length - 1;
  }
  container.hidden = false;
  const tabs = $('notebook-tabs');
  tabs.replaceChildren(...notebookEntries.map((entry, idx) => {
    const label = profileLabel(entry);
    const tLabel = targetLabel(entry.target);
    const selected = idx === activeOutputIndex;
    const tab = Object.assign(document.createElement('button'), {
      id: `nb-tab-${idx}`,
      type: 'button',
      title: tLabel ? `${label} · ${tLabel}` : label,
      textContent: studio ? `${idx + 1} · ${label}` : tLabel ? `${label} · ${tLabel}` : label,
    });
    tab.setAttribute('role', 'tab');
    tab.setAttribute('aria-selected', String(selected));
    tab.setAttribute('aria-controls', 'notebook-sheet');
    tab.tabIndex = selected ? 0 : -1;
    tab.addEventListener('click', () => {
      activeOutputIndex = idx;
      renderNotebook({ preserveFocus: true });
    });
    return tab;
  }));

  if (preserveFocus) {
    tabs.children[activeOutputIndex]?.focus();
  }

  const current = notebookEntries[activeOutputIndex];
  const sheet = $('notebook-sheet');
  sheet.setAttribute('aria-labelledby', `nb-tab-${activeOutputIndex}`);
  sheet.dataset.state = current.state || 'ready';
  $('nb-title').textContent = studio ? targetLabel(current.target) : profileLabel(current);
  $('nb-meta').textContent = [studio ? '' : targetLabel(current.target), current.ms ? `${(current.ms / 1000).toFixed(1)} s` : ''].filter(Boolean).join(' · ');
  $('nb-text').textContent = current.text || '';
  const ready = !current.state;
  $('nb-copy').hidden = !ready;
  $('nb-share').hidden = !(ready && CAN_SHARE);
  $('nb-hud').hidden = studio || !ready;
  $('nb-rerun').hidden = current.state === 'pending' || !current.profile;
  updateRerunButton();
}

function loadIntoComposeView(memo) {
  if (studio) studioAudio.validateMemo(memo);
  currentMemo = memo;
  memo.outputs ??= [];
  // Historic output settings belong to Re-run, never to the next recording.
  if (studio) $('browser-draft-text').textContent = '';
  $('new-memo').hidden = false;
  setLive(memo.transcript ?? NO_TRANSCRIPT, memo.transcript == null ? 'placeholder' : 'final');
  $('copy-raw').hidden = !memo.transcript;
  $('share-raw').hidden = !(memo.transcript && CAN_SHARE);
  $('rewrite').hidden = !scribeServer || (!studio && memo.transcript == null);
  notebookEntries = (memo.outputs || []).map((o) => ({ ...o }));
  activeOutputIndex = notebookEntries.length - 1;
  renderNotebook();
  updateRunButton();
}

function resetComposeView({ updateGlasses = true } = {}) {
  currentMemo = null;
  pendingUpload = null;
  $('retry').hidden = true;
  $('new-memo').hidden = !studio;
  if (studio) {
    $('browser-draft-text').textContent = '';
    $('browser-download').hidden = true;
  }
  $('timer').textContent = '0:00';
  setLive('Your words appear here as you speak.', 'placeholder');
  $('copy-raw').hidden = true;
  $('share-raw').hidden = true;
  $('rewrite').hidden = !studio || !scribeServer;
  notebookEntries = [];
  activeOutputIndex = -1;
  renderNotebook();
  updateRunButton();
  if (updateGlasses && state === 'idle' && isConfigured()) {
    if (studio) setState('idle', 'Ready');
    else $('status').textContent = 'Tap the mic or press the glasses button.';
    void showReady();
  }
}

function outputCard(output) {
  const li = Object.assign(document.createElement('li'), { className: 'output' });
  const head = Object.assign(document.createElement('div'), { className: 'output-head' });
  const title = document.createElement('div');
  title.append(Object.assign(document.createElement('strong'), { textContent: profileLabel(output) }));
  const meta = Object.assign(document.createElement('span'), { className: 'output-meta' });
  meta.textContent = [targetLabel(output.target), output.ms ? `${(output.ms / 1000).toFixed(1)} s` : ''].filter(Boolean).join(' · ');
  title.append(meta);
  const actions = Object.assign(document.createElement('div'), { className: 'btn-group' });
  const hudBtn = Object.assign(document.createElement('button'), { type: 'button', className: 'btn-ghost', textContent: 'HUD', title: 'Show on glasses' });
  hudBtn.addEventListener('click', () => { void showResult(output.text); toast('Shown on glasses'); });
  if (!studio) actions.append(hudBtn);
  actions.append(copyButton(() => output.text, output.profileLabel || 'text'));
  head.append(title, actions);
  li.append(head, Object.assign(document.createElement('p'), { className: 'output-text', textContent: output.text }));
  return li;
}

function renderProfileChips() {
  const list = $('profile-chips');
  list.replaceChildren(...profiles.map((profile, idx) => {
    const selected = profile.id === selectedProfile;
    const chip = Object.assign(document.createElement('button'), { type: 'button', textContent: profile.label });
    chip.setAttribute('role', 'radio');
    chip.setAttribute('aria-checked', String(selected));
    chip.tabIndex = selected || (!selectedProfile && idx === 0) ? 0 : -1;
    chip.title = profile.description || '';
    chip.addEventListener('click', () => {
      selectedProfile = selectedProfile === profile.id ? null : profile.id;
      if (selectedProfile && profile.target) $('target').value = profile.target;
      // Update aria-checked and roving tabindex in place to preserve focus.
      for (let i = 0; i < list.children.length; i += 1) {
        const b = list.children[i];
        const p = profiles[i];
        const isSel = p.id === selectedProfile;
        b.setAttribute('aria-checked', String(isSel));
        b.tabIndex = isSel || (!selectedProfile && i === 0) ? 0 : -1;
      }
      updateRunButton();
    });
    return chip;
  }));
}

function renderTargets(select, withDefault = false) {
  const options = targets.map((target) => Object.assign(document.createElement('option'), {
    value: target.id, title: target.detail || '', textContent: !studio && target.detail ? `${target.label} (${target.detail})` : target.label, selected: !withDefault && !!target.default,
  }));
  if (withDefault) options.unshift(Object.assign(document.createElement('option'), { value: '', textContent: 'Server default' }));
  select.replaceChildren(...options);
}

function updateRunButton() {
  if (studio) return updateStudioControls();
  $('run').disabled = !(currentMemo && selectedProfile && state === 'idle' && isConfigured());
}

async function runRewrite(memo = currentMemo, profileId = selectedProfile, targetId = $('target').value, replaceIndex = -1, steering) {
  if (!memo || !profileId || !isConfigured() || state !== 'idle') return;
  const gen = configGeneration;
  const profile = profiles.find((p) => p.id === profileId);
  const retry = studio && replaceIndex >= 0 ? notebookEntries[replaceIndex] : null;
  const payload = { profile: profileId, target: targetId };
  if (studio) {
    payload.steering = retry?.steering ?? steering ?? (profileId === 'freeform' ? $('browser-prompt').value.trim() : '');
    payload.expectedRevision = retry?.expectedRevision ?? memo.transcriptRevision;
    setState('uploading', 'Rewriting…');
  }
  const pendingEntry = {
    profile: profileId,
    profileLabel: profile?.label || profileId,
    steering: payload.steering,
    expectedRevision: payload.expectedRevision,
    idempotencyKey: studio ? (retry?.idempotencyKey ?? crypto.randomUUID()) : undefined,
    target: targetId,
    text: 'Rewriting on your server…',
    state: 'pending',
  };
  if (replaceIndex >= 0 && replaceIndex < notebookEntries.length) {
    notebookEntries[replaceIndex] = pendingEntry;
    activeOutputIndex = replaceIndex;
  } else {
    notebookEntries.push(pendingEntry);
    activeOutputIndex = notebookEntries.length - 1;
  }
  renderNotebook();
  $('run').disabled = true;
  void showOnGlasses(`Rewriting as ${pendingEntry.profileLabel}…`);
  const controller = new AbortController();
  rewriteAbort = controller;
  try {
    const path = `/v1/memos/${encodeURIComponent(memo.id)}`;
    let output;
    if (retry?.idempotencyKey) {
      // A lost reply may hide a committed output. Only a confirmed failed job
      // may start new model work on this page.
      const job = await api(`${path}/jobs/${encodeURIComponent(retry.idempotencyKey)}`, { controller });
      if (job?.memoId !== memo.id || job.idempotencyKey !== retry.idempotencyKey
        || !['failed', 'pending', 'succeeded', 'not_found'].includes(job.status)) {
        throw new Error('Cannot confirm the previous rewrite. Check History.');
      }
      if (job.status === 'pending') throw new Error('The previous rewrite is still running.');
      if (job.status !== 'not_found' && (job.profile !== profileId || job.target !== targetId
        || job.transcriptRevision !== payload.expectedRevision)) {
        throw new Error('The previous job does not match this page.');
      }
      if (job.status === 'failed') {
        pendingEntry.idempotencyKey = crypto.randomUUID();
      } else {
        // The server can prune a receipt while retaining the saved output.
        const saved = studioAudio.validateMemo(await api(path, { controller }), memo.id);
        const matches = saved.outputs.filter(page => page.idempotencyKey === retry.idempotencyKey);
        if (matches.length !== 1 || (job.status === 'succeeded' && matches[0].id !== job.outputId)) {
          throw new Error('Cannot confirm the previous rewrite. Check History before starting a new one.');
        }
        output = matches[0];
      }
    }
    if (!output) {
      const result = await api(`${path}/process`, {
        method: 'POST', json: payload, timeoutMs: PROCESS_TIMEOUT_MS, controller,
        headers: studio ? { 'Idempotency-Key': pendingEntry.idempotencyKey } : {},
      });
      output = result.output;
    }
    if (closed || gen !== configGeneration) return;
    if (studio && (typeof output?.id !== 'string' || !output.id || typeof output.text !== 'string'
      || !output.text.trim() || output.profile !== profileId || output.target !== targetId
      || output.idempotencyKey !== pendingEntry.idempotencyKey || output.transcriptRevision !== payload.expectedRevision)) {
      throw new Error('Scribe did not confirm the requested rewrite.');
    }
    memo.outputs.push(output);
    const idx = notebookEntries.indexOf(pendingEntry);
    if (currentMemo?.id === memo.id && idx >= 0) {
      notebookEntries[idx] = { ...output };
      activeOutputIndex = idx;
      renderNotebook();
    }
    if (state === 'idle' && currentMemo?.id === memo.id) void showResult(output.text);
    void loadHistory(gen);
  } catch (error) {
    if (closed || gen !== configGeneration || controller.signal.reason === 'reset') return;
    const idx = notebookEntries.indexOf(pendingEntry);
    if (currentMemo?.id === memo.id && idx >= 0) {
      notebookEntries[idx] = {
        ...pendingEntry,
        state: 'failed',
        text: `Rewrite failed. Your transcript is unchanged. ${error.message}`,
      };
      activeOutputIndex = idx;
      renderNotebook();
    }
    if (state === 'idle' && currentMemo?.id === memo.id) void showOnGlasses('Rewrite failed\nTranscript is unchanged');
  } finally {
    if (rewriteAbort === controller) rewriteAbort = null;
    if (gen === configGeneration && !closed) {
      if (studio) setState('idle', notebookEntries[activeOutputIndex]?.state === 'failed' ? 'Rewrite failed' : 'Saved');
      updateRunButton();
      updateRerunButton();
    }
  }
}

// ---------- history ----------

async function loadHistory(gen = configGeneration) {
  loadHistoryAbort?.abort('superseded');
  if (!scribeServer || !isConfigured()) return;
  const controller = new AbortController();
  loadHistoryAbort = controller;
  try {
    const { memos } = await api('/v1/memos?limit=50', { controller });
    if (closed || gen !== configGeneration) return;
    if (studio) {
      if (!Array.isArray(memos)) throw new Error('Scribe returned an invalid history.');
      for (const memo of memos) studioAudio.validateMemo(memo);
    }
    renderHistory(memos || []);
  } catch (error) {
    if (closed || gen !== configGeneration || controller.signal.reason === 'superseded' || controller.signal.reason === 'reset') return;
    $('history-empty').textContent = `Could not load history: ${error.message}`;
    $('history-empty').hidden = false;
  } finally {
    if (loadHistoryAbort === controller) loadHistoryAbort = null;
  }
}

function renderHistory(memos) {
  historyCount = memos.length;
  updateTabCounts();
  const list = $('history');
  list.replaceChildren(...memos.map((memo) => {
    memo.outputs = memo.outputs || [];
    const li = document.createElement('li');
    const details = document.createElement('details');
    const summary = document.createElement('summary');
    summary.append(
      Object.assign(document.createElement('span'), { className: 'h-first', textContent: memoText(memo) }),
    );
    if (memo.outputs.length) {
      const badges = Object.assign(document.createElement('span'), { className: 'h-badges' });
      const seen = new Set();
      for (const out of memo.outputs) {
        const label = profileLabel(out);
        if (!label || seen.has(label)) continue;
        seen.add(label);
        badges.append(Object.assign(document.createElement('span'), { className: 'badge', textContent: label }));
      }
      summary.append(badges);
    }
    summary.append(
      Object.assign(document.createElement('span'), {
        className: 'h-meta',
        textContent: [when(memo.createdAt), memo.durationMs ? clock(memo.durationMs) : '',
          memo.outputs.length ? `${memo.outputs.length} rewrite${memo.outputs.length > 1 ? 's' : ''}` : 'Original only'].filter(Boolean).join(' · '),
      }),
    );
    const body = Object.assign(document.createElement('div'), { className: 'h-body' });
    const outputs = Object.assign(document.createElement('ol'), { className: 'outputs' });
    outputs.append(memo.transcript == null
      ? Object.assign(document.createElement('li'), { className: 'output failed', textContent: NO_TRANSCRIPT })
      : outputCard({ profileLabel: 'Original transcript', target: '', text: memo.transcript }),
      ...memo.outputs.map(outputCard));
    const actions = Object.assign(document.createElement('div'), { className: 'h-actions' });
    const openCompose = Object.assign(document.createElement('button'), { type: 'button', className: 'btn-ghost', textContent: 'Open in Compose' });
    openCompose.disabled = memo.transcript == null;
    openCompose.addEventListener('click', () => {
      if (studio && !canReplaceMemo()) return;
      loadIntoComposeView(memo);
      showTab('compose');
    });
    const remove = Object.assign(document.createElement('button'), { type: 'button', className: 'btn-ghost danger', textContent: 'Delete' });
    remove.addEventListener('click', async () => {
      if (remove.dataset.armed !== 'true') { remove.dataset.armed = 'true'; remove.textContent = 'Confirm delete'; return; }
      if (studio && currentMemo?.id === memo.id && !canReplaceMemo()) return;
      const gen = configGeneration;
      remove.disabled = true;
      try {
        await api(`/v1/memos/${encodeURIComponent(memo.id)}`, { method: 'DELETE' });
        if (gen !== configGeneration) return;
        if (currentMemo?.id === memo.id) resetComposeView();
        toast('Deleted');
        void loadHistory(configGeneration);
      } catch (error) { toast(`Delete failed: ${error.message}`); }
      finally { remove.disabled = false; }
    });
    actions.append(openCompose, remove);
    body.append(outputs, actions);
    details.append(summary, body);
    li.append(details);
    return li;
  }));
  $('history-empty').textContent = 'No recordings yet.';
  $('history-empty').hidden = memos.length > 0;
}

// ---------- profiles ----------

let editing = null;

function renderProfileList() {
  $('profile-list').replaceChildren(...profiles.map((profile) => {
    const li = document.createElement('li');
    const rowBtn = Object.assign(document.createElement('button'), { type: 'button', className: 'profile-row' });
    const text = document.createElement('span');
    text.append(
      Object.assign(document.createElement('span'), { className: 'p-name', textContent: profile.label }),
      Object.assign(document.createElement('span'), { className: 'p-desc', textContent: profile.description || '' }),
    );
    rowBtn.append(text, Object.assign(document.createElement('span'), { className: 'badge', textContent: profile.builtin ? 'Built-in' : 'Custom' }));
    rowBtn.addEventListener('click', () => openProfileForm(profile));
    li.append(rowBtn);
    return li;
  }));
}

function openProfileForm(profile = null) {
  editing = profile;
  if (studio) $('browser-new-profile-copy').hidden = !profile || !!profile.builtin;
  const builtin = !!profile?.builtin;
  $('form-title').textContent = !profile ? 'New profile' : builtin ? `${profile.label} (built-in — saves as custom copy)` : `Edit ${profile.label}`;
  $('f-label').value = profile ? (builtin ? `${profile.label} (copy)` : profile.label) : '';
  $('f-desc').value = profile?.description || '';
  $('f-prompt').value = profile?.prompt || '';
  $('f-prompt').readOnly = false; // editable so duplicating a built-in profile can be tailored in one step
  renderTargets($('f-target'), true);
  $('f-target').value = profile?.target || '';
  $('f-save').textContent = builtin ? 'Duplicate as custom' : 'Save';
  $('f-delete').hidden = !profile || builtin;
  $('f-delete').dataset.armed = 'false';
  $('f-delete').textContent = 'Delete';
  $('profile-form').hidden = false;
  $('profile-form').scrollIntoView({ behavior: 'smooth', block: 'start' });
  $('f-label').focus();
}

async function saveProfile(event) {
  event.preventDefault();
  const payload = { label: $('f-label').value.trim(), description: $('f-desc').value.trim(), prompt: $('f-prompt').value.trim(), target: $('f-target').value || null };
  if (!payload.label || !payload.prompt) return toast('Name and prompt are required');
  if ($('f-save').disabled) return;
  const gen = configGeneration;
  const original = editing;
  $('f-save').disabled = true;
  try {
    if (editing && !editing.builtin) await api(`/v1/memos/profiles/${encodeURIComponent(editing.id)}`, { method: 'PUT', json: payload });
    else await api('/v1/memos/profiles', { method: 'POST', json: payload });
    if (gen !== configGeneration) return;
    if (editing === original) $('profile-form').hidden = true;
    toast('Profile saved');
    await loadProfiles(gen);
  } catch (error) { toast(`Save failed: ${error.message}`); }
  finally { $('f-save').disabled = false; }
}

async function deleteProfile() {
  if (!editing || editing.builtin) return;
  const button = $('f-delete');
  if (button.dataset.armed !== 'true') { button.dataset.armed = 'true'; button.textContent = 'Confirm delete'; return; }
  const gen = configGeneration;
  const original = editing;
  button.disabled = true;
  try {
    await api(`/v1/memos/profiles/${encodeURIComponent(original.id)}`, { method: 'DELETE' });
    if (gen !== configGeneration) return;
    if (editing === original) {
      $('profile-form').hidden = true;
      editing = null;
    }
    if (selectedProfile === original.id) selectedProfile = null;
    if (studio) {
      if (preferredProfile === original.id) preferredProfile = null;
      preferredTargets.delete(original.id);
      void storageSet(CONFIG_STORAGE_KEY, config);
    }
    toast('Profile deleted');
    await loadProfiles(configGeneration);
  } catch (error) { toast(`Delete failed: ${error.message}`); }
  finally { button.disabled = false; button.dataset.armed = 'false'; button.textContent = 'Delete'; }
}

function clearServerLists() {
  profiles = [];
  targets = [];
  historyCount = 0;
  selectedProfile = null;
  editing = null;
  scribeServer = false;
  activeTab = 'compose';
  $('profile-form').hidden = true;
  $('profile-list').replaceChildren();
  $('profile-chips').replaceChildren();
  $('history').replaceChildren();
  $('history-empty').textContent = 'No recordings yet.';
  $('history-empty').hidden = false;
  for (const button of $('tabs').querySelectorAll('button')) {
    const isCompose = button.dataset.tab === 'compose';
    button.setAttribute('aria-selected', String(isCompose));
    button.tabIndex = isCompose ? 0 : -1;
  }
  updateTabCounts();
}

function validateCatalog(profileList, targetList) {
  const named = item => typeof item?.id === 'string' && item.id.trim()
    && typeof item.label === 'string' && item.label.trim();
  if (!Array.isArray(targetList) || !targetList.every(named)
    || !Array.isArray(profileList) || !profileList.every(profile => named(profile)
      && typeof profile.prompt === 'string' && (profile.target == null || typeof profile.target === 'string'))) {
    throw new Error('Scribe returned invalid profiles or model targets.');
  }
}

// Returns 'scribe' | 'basic' | 'error' | 'stale'
async function loadProfiles(gen = configGeneration) {
  loadProfilesAbort?.abort('superseded');
  if (!isConfigured()) {
    clearServerLists();
    $('tabs').hidden = true;
    $('rewrite').hidden = true;
    return 'error';
  }
  const controller = new AbortController();
  loadProfilesAbort = controller;
  let status = 'error';
  try {
    const [p, t] = await Promise.all([
      api('/v1/memos/profiles', { timeoutMs: 6000, controller }),
      api('/v1/memos/targets', { timeoutMs: 6000, controller }),
    ]);
    if (closed || gen !== configGeneration) return 'stale';
    validateCatalog(p?.profiles, t?.targets);
    const previousProfile = studio && profiles.find(profile => profile.id === selectedProfile);
    const refreshed = previousProfile && p?.profiles?.find(profile => profile.id === selectedProfile);
    if (refreshed && $('browser-prompt').value === previousProfile.prompt) {
      $('browser-prompt').value = refreshed.prompt;
    }
    profiles = p.profiles;
    targets = t.targets;
    scribeServer = profiles.length > 0 && targets.length > 0;
    status = scribeServer ? 'scribe' : 'basic';
    if (!(studio && selectedProfile === 'freeform') && !profiles.some((prof) => prof.id === selectedProfile)) selectedProfile = null;
    updateConnectionChrome('connected');
  } catch (error) {
    if (closed || gen !== configGeneration || controller.signal.reason === 'superseded' || controller.signal.reason === 'reset') {
      return 'stale';
    }
    clearServerLists();
    // 404 indicates a reachable basic-dictation server without Scribe v3 profiles.
    if (error?.status === 404) {
      status = 'basic';
      updateConnectionChrome('connected');
    } else {
      status = 'error';
      updateConnectionChrome('error');
    }
  } finally {
    if (loadProfilesAbort === controller) loadProfilesAbort = null;
  }
  if (!scribeServer) {
    activeTab = 'compose';
    for (const view of ['compose', 'history', 'profiles']) {
      $(`view-${view}`).hidden = settingsOpen || view !== 'compose';
    }
  }
  $('tabs').hidden = !scribeServer || settingsOpen;
  $('rewrite').hidden = !(scribeServer && (studio || currentMemo?.transcript != null));
  updateTabCounts();
  if (scribeServer) {
    renderTargets($('target'));
    if (studio) renderStudioProfiles();
    else renderProfileChips();
    renderProfileList();
  }
  updateRunButton();
  return status;
}

// ---------- Settings ----------

function setCfgFeedback(message, toneValue = '') {
  const el = $('cfg-feedback');
  if (!message) {
    el.hidden = true;
    el.textContent = '';
    el.dataset.tone = '';
    return;
  }
  el.textContent = message;
  el.dataset.tone = toneValue;
  el.hidden = false;
}

function syncKeyBadge() {
  const hasKey = Boolean(apiKey) && !pendingClearKey;
  $('cfg-key-badge').hidden = !hasKey;
  $('cfg-key-clear').hidden = !hasKey;
  $('cfg-api-key').placeholder = hasKey ? 'Key configured (enter new value to replace)' : 'Optional Bearer token';
}

function populateSettingsForm() {
  $('cfg-server-url').value = config.serverUrl || provisionedUrl;
  if (studio) $('cfg-server-url').readOnly = !!provisionedUrl;
  $('cfg-api-key').value = '';
  $('cfg-remember-key').checked = config.rememberKey;
  pendingClearKey = false;
  $('cfg-reset').dataset.armed = 'false';
  $('cfg-reset').textContent = 'Reset';
  setCfgFeedback('');
  syncKeyBadge();
  applyDisplayPreferences();
}

function openSettings(open) {
  settingsOpen = open;
  $('btn-settings').setAttribute('aria-expanded', String(open));
  $('view-settings').hidden = !open;
  $('tabs').hidden = open || !scribeServer;
  for (const view of ['compose', 'history', 'profiles']) {
    $(`view-${view}`).hidden = open || view !== activeTab;
  }
  if (open) {
    populateSettingsForm();
  } else {
    $('cfg-api-key').value = '';
    pendingClearKey = false;
  }
}

function showTab(name) {
  activeTab = name;
  if (settingsOpen) openSettings(false);
  for (const button of $('tabs').querySelectorAll('button')) {
    const selected = button.dataset.tab === name;
    button.setAttribute('aria-selected', String(selected));
    button.tabIndex = selected ? 0 : -1;
  }
  for (const view of ['compose', 'history', 'profiles']) $(`view-${view}`).hidden = view !== name;
  if (name === 'history') void loadHistory(configGeneration);
}

function readCandidateSettings() {
  const urlRes = validateServerUrl($('cfg-server-url').value, { required: true });
  if (!urlRes.ok) return { ok: false, error: urlRes.error };
  if (studio && provisionedUrl && provisionedUrl !== urlRes.url) return { ok: false, error: 'Use the configured Scribe server.' };
  const keyRes = validateApiKey(studio ? '' : $('cfg-api-key').value, { label: 'API key' });
  if (!keyRes.ok) return { ok: false, error: keyRes.error };
  // Never replay an existing secret across a different origin.
  const sameOrigin = Boolean(config.serverUrl) && urlOrigin(urlRes.url) === urlOrigin(config.serverUrl);
  const nextKey = keyRes.key || (pendingClearKey || !sameOrigin ? '' : apiKey);
  const nextConfig = {
    ...config,
    serverUrl: urlRes.url,
    rememberKey: !studio && $('cfg-remember-key').checked,
  };
  return { ok: true, config: nextConfig, key: nextKey };
}

async function testConnection() {
  const parsed = readCandidateSettings();
  if (!parsed.ok) return setCfgFeedback(parsed.error, 'bad');
  $('cfg-test').disabled = true;
  setCfgFeedback('Testing Scribe server…');
  try {
    const [p, t] = await Promise.all([
      api('/v1/memos/profiles', { timeoutMs: 8000, baseUrl: parsed.config.serverUrl, token: parsed.key }),
      api('/v1/memos/targets', { timeoutMs: 8000, baseUrl: parsed.config.serverUrl, token: parsed.key }),
    ]);
    validateCatalog(p?.profiles, t?.targets);
    const pCount = p.profiles.length;
    const tCount = t.targets.length;
    setCfgFeedback(`Connected (${pCount} profile${pCount === 1 ? '' : 's'}, ${tCount} model target${tCount === 1 ? '' : 's'}).`, 'ok');
  } catch (error) {
    setCfgFeedback(`Connection failed: ${error.message}`, 'bad');
  } finally {
    $('cfg-test').disabled = false;
  }
}

async function saveSettings(event) {
  event.preventDefault();
  const parsed = readCandidateSettings();
  if (!parsed.ok) return setCfgFeedback(parsed.error, 'bad');
  $('cfg-save').disabled = true;
  try {
    userMutatedSettings = true;
    const urlChanged = parsed.config.serverUrl !== config.serverUrl;
    if (studio && urlChanged && !canReplaceMemo()) return;
    const keyChanged = parsed.key !== apiKey;
    const needsReconnect = urlChanged || keyChanged || !scribeServer;
    let gen = configGeneration;

    if (needsReconnect) {
      configGeneration += 1;
      gen = configGeneration;
      await teardownActiveWork();
    }

    config = parsed.config;
    if (studio && urlChanged) forgetStudioChoices();
    apiKey = parsed.key;
    pendingClearKey = false;
    $('cfg-api-key').value = '';

    const cfgSaved = await storageSet(CONFIG_STORAGE_KEY, config);
    let keyPersistOk = true;
    if (config.rememberKey && apiKey) keyPersistOk = await storageSet(KEY_STORAGE_KEY, apiKey);
    else keyPersistOk = await storageRemove(KEY_STORAGE_KEY);
    if (closed || gen !== configGeneration) return;

    if (urlChanged) {
      clearServerLists();
      resetComposeView({ updateGlasses: false });
    }
    $('setup-banner').hidden = true;
    updateConnectionChrome();

    if (!needsReconnect) {
      openSettings(false);
      toast(!cfgSaved || !keyPersistOk ? 'Saved for this session (storage unavailable)' : 'Settings saved');
      return;
    }

    // Load server state before leaving Settings so a recording can't race with loadProfiles().
    setState('connecting', 'Connecting to server…', 'connecting');
    const status = await loadProfiles(gen);
    if (closed || gen !== configGeneration || status === 'stale') return;

    openSettings(false);
    if (!cfgSaved || !keyPersistOk) {
      toast('Connected (storage unavailable — active for this session)');
    } else {
      toast('Settings saved');
    }

    if (status === 'scribe') {
      void loadHistory(gen);
      setState('idle', studio ? 'Ready' : 'Tap the mic or press the glasses button.');
      void showReady();
    } else if (studio) {
      $('setup-banner').hidden = false;
      setState('idle', 'Check the Scribe server and its profiles in Settings.', 'error');
    } else if (status === 'basic') {
      setState('idle', 'Connected for voice dictation.');
      void showReady();
    } else {
      setState('idle', 'Could not reach server. Check Settings.', 'error');
      void showOnGlasses('Server unreachable\nCheck Settings on phone');
    }
  } finally {
    $('cfg-save').disabled = false;
  }
}

async function resetSettings() {
  const button = $('cfg-reset');
  if (button.dataset.armed !== 'true') {
    button.dataset.armed = 'true';
    button.textContent = 'Confirm reset';
    return;
  }
  if (studio && !canReplaceMemo()) { button.dataset.armed = 'false'; button.textContent = 'Reset'; return; }
  userMutatedSettings = true;
  configGeneration += 1;
  await teardownActiveWork();
  config = normalizeConfig({ textScale: config.textScale, ruledPaper: config.ruledPaper });
  apiKey = '';
  hudRetryCount = 0;
  clearHudRetry();
  clearServerLists();
  if (studio) forgetStudioChoices();
  await Promise.all([storageSet(CONFIG_STORAGE_KEY, config), storageRemove(KEY_STORAGE_KEY)]);
  resetComposeView({ updateGlasses: false });
  updateConnectionChrome();
  $('setup-banner').hidden = false;
  $('tabs').hidden = true;
  setState('idle', 'Configure your Anvil Scribe server in Settings.', 'unconfigured');
  void showOnGlasses('Anvil Scribe\nOpen Settings on phone\nto connect your server');
  populateSettingsForm();
  toast('Server disconnected');
}

// ---------- glasses button ----------

function onGlassesButton(action) {
  if (!isConfigured() || settingsOpen) return;
  if (state === 'recording') {
    if (action === 'single') void toggleRecording();
    if (action === 'double') void cancelRecording();
    return;
  }
  if (state !== 'idle') return;
  if (!glassesOpen) return void (action === 'single' && showReady());
  if (action === 'long') return void closeGlasses();
  if (pager) {
    if (action === 'single' && pager.index + 1 < pager.pages.length) return void showPage(pager.index + 1);
    if (action === 'single') return void showReady();
    if (action === 'double' && pager.index > 0) return void showPage(pager.index - 1);
    return;
  }
  if (action === 'single') return void toggleRecording();
  if (action === 'double') void showLatestOnGlasses();
}

function showPage(index) {
  pager.index = index;
  return showOnGlasses(pageText(pager.pages, index), true);
}

function showReady() {
  return showOnGlasses('Scribe ready\nPress: record\nDouble-press: latest result\nHold: close');
}

async function closeGlasses() {
  pager = null;
  glassesOpen = false;
  pageCreated = false;
  hudQueued = null;
  hudRetryCount = 0;
  clearHudRetry();
  try {
    await gm.display.closePage();
  } catch (error) {
    console.warn('glasses close failed', error);
  }
}

async function showLatestOnGlasses() {
  if (!isConfigured() || !glassesOpen || state !== 'idle') return;
  const gen = configGeneration;
  let memo = currentMemo;
  if (!memo && scribeServer) memo = (await api('/v1/memos?limit=1').catch(() => null))?.memos?.[0];
  if (closed || gen !== configGeneration || !isConfigured() || !glassesOpen || state !== 'idle') return;
  void (memo ? showResult(memoText(memo)) : showOnGlasses('Nothing yet\nPress: record\nHold: close'));
}

// ---------- keyboard arrow navigation helper ----------

function wireArrowNav(container, selector) {
  container.addEventListener('keydown', (event) => {
    if (event.key !== 'ArrowRight' && event.key !== 'ArrowLeft') return;
    const buttons = [...container.querySelectorAll(selector)];
    const idx = buttons.indexOf(document.activeElement);
    if (idx < 0 || buttons.length < 2) return;
    event.preventDefault();
    const next = buttons[(idx + (event.key === 'ArrowRight' ? 1 : buttons.length - 1)) % buttons.length];
    next.focus();
    next.click();
  });
}

// Browser Studio uses the same API, notebook, profiles and history as the glasses client.
function transcriptEdited() {
  return $('browser-transcript').value !== (currentMemo?.transcript ?? '');
}

function canReplaceMemo() {
  if (state !== 'idle') return false;
  if (dictation || transcriptEdited()) {
    if (!confirm('Discard unsaved changes to this memo?')) return false;
    if (dictation) void dictation.cancel();
    dictation = null;
    $('browser-download').hidden = true;
    $('retry').hidden = true;
  }
  return true;
}

function studioInstructions() {
  const prompt = $('browser-prompt').value.trim();
  const preset = profiles.find(p => p.id === selectedProfile);
  return preset && prompt === preset.prompt?.trim()
    ? { profile: preset.id, steering: '' }
    : { profile: 'freeform', steering: prompt };
}

function updateStudioControls() {
  const busy = state !== 'idle';
  const locked = busy || !!dictation;
  const connected = isConfigured() && scribeServer;
  const transcript = $('browser-transcript').value.trim();
  const instructions = studioInstructions();
  const tooLong = new TextEncoder().encode(instructions.steering).length > 2048;
  $('browser-prompt').setCustomValidity(tooLong ? 'Shorten instructions to 2,048 UTF-8 bytes.' : '');
  const valid = !tooLong && (instructions.profile !== 'freeform' || !!instructions.steering);
  const canFormat = connected && valid && !!$('target').value;
  $('record').disabled = state !== 'recording' && (locked || !canFormat || transcriptEdited());
  $('run').disabled = locked || !canFormat || !transcript;
  $('browser-save-text').disabled = locked || !connected || !transcript || !transcriptEdited();
  $('browser-transcript').readOnly = locked || !connected;
  $('copy-raw').hidden = !transcript;
  $('share-raw').hidden = !CAN_SHARE || !transcript;
  $('browser-import').disabled = locked || !connected || transcriptEdited();
  $('browser-sync').disabled = locked || !isConfigured();
  $('browser-disconnect').disabled = !isConfigured() || locked;
  $('new-memo').disabled = busy;
  $('btn-settings').disabled = busy;
  $('retry').disabled = busy;
  $('tabs').inert = busy;
  $('browser-cancel').disabled = state !== 'recording';
  for (const field of ['browser-profile', 'browser-prompt', 'browser-expand', 'browser-mic', 'browser-devices', 'target']) {
    $(field).disabled = locked || !connected;
  }
  $('browser-draft-copy').hidden = notebookEntries.length > 0 || !$('browser-draft-text').textContent;
  for (const id of ['browser-profile', 'target', 'browser-mic']) {
    $(id).title = $(id).selectedOptions[0]?.text || '';
  }
  updateRerunButton();
}

function forgetStudioChoices() {
  preferredProfile = null;
  preferredTargets.clear();
  $('browser-prompt').value = '';
}

function selectStudioProfile(id, reset = true) {
  const preset = profiles.find(p => p.id === id);
  selectedProfile = preset?.id ?? 'freeform';
  $('browser-profile').value = selectedProfile;
  if (reset) {
    $('browser-prompt').value = preset?.prompt || '';
    $('browser-prompt').scrollTop = 0;
  }
  const target = $('target');
  target.querySelector('option[value=""]')?.remove();
  const wanted = preferredTargets.get(selectedProfile) || preset?.target
    || targets.find(t => t.default)?.id || (targets.length === 1 ? targets[0].id : '');
  if (targets.some(t => t.id === wanted)) target.value = wanted;
  else {
    const unavailable = new Option(wanted ? 'Model unavailable' : 'Choose a model', '', false, true);
    unavailable.disabled = true;
    target.prepend(unavailable);
    target.value = '';
  }
  updateStudioControls();
}

function renderStudioProfiles() {
  const select = $('browser-profile');
  select.replaceChildren(new Option('Freeform', 'freeform'), ...profiles.map(p => new Option(p.label, p.id)));
  const requested = preferredProfile || provisionedProfile || 'freeform';
  const available = profiles.some(p => p.id === requested) ? requested : 'freeform';
  selectStudioProfile(available, available !== selectedProfile);
  $('new-memo').hidden = false;
}

async function startDictation() {
  if ($('record').disabled) return;
  setState('starting', 'Opening microphone…');
  try {
    const session = await studioAudio.createBrowserDictation({
      api, ...studioInstructions(), target: $('target').value, deviceId: $('browser-mic').value,
      onUpdate({ transcript, draft }) {
        setLive(transcript, 'streaming');
        $('browser-transcript').scrollTop = $('browser-transcript').scrollHeight;
        $('browser-draft-text').textContent = draft;
        $('browser-draft-copy').hidden = !draft;
        $('copy-raw').hidden = !transcript;
      },
      onLevel(level) { $('browser-level').value = level; },
      onError(error) { $('status').textContent = `Live update paused. ${error.message}`; },
      onEnded() { if (state === 'recording') void finishDictation(); },
    });
    if (closed) return session.cancel();
    dictation = session;
    resetComposeView({ updateGlasses: false });
    setState('recording', 'Listening…');
    $('browser-level').title = session.label;
    startClock();
    // The browser can end the track before the startup promise resolves.
    if (session.ended) await finishDictation();
  } catch (error) {
    setState('idle', `Cannot start recording. ${error.message}`, 'error');
  }
}

async function finishDictation(retry = false) {
  if (!dictation || state === 'uploading') return;
  stopTimers();
  setState('uploading', 'Finishing and saving…');
  $('retry').hidden = true;
  try {
    const { memo, draft } = await (retry ? dictation.retry() : dictation.stop());
    if (memo) loadIntoComposeView(memo);
    dictation = null;
    $('browser-download').hidden = true;
    const result = draft ? 'Saved to Scribe.' : 'Audio saved without a draft.';
    setState('idle', !memo ? 'No audio captured.' : memo.transcript == null ? NO_TRANSCRIPT : result);
    if (memo) void loadHistory();
  } catch (error) {
    $('browser-download').hidden = false;
    $('retry').textContent = 'Retry save';
    $('retry').hidden = !error.retryable;
    setState('idle', `Save incomplete. ${error.message}`, 'error');
  }
}

async function saveStudioText() {
  const transcript = $('browser-transcript').value;
  if (!transcript.trim() || !transcriptEdited()) return currentMemo;
  setState('uploading', 'Saving transcript…');
  try {
    const memo = currentMemo
      ? await api(`/v1/memos/${encodeURIComponent(currentMemo.id)}/transcript`, {
        method: 'PATCH', json: { transcript, expectedRevision: currentMemo.transcriptRevision },
      })
      : await api('/v1/memos', { method: 'POST', json: { transcript, origin: 'web' } });
    studioAudio.validateMemo(memo, currentMemo?.id ?? null);
    loadIntoComposeView(memo);
    setState('idle', 'Transcript saved');
    void loadHistory();
    return memo;
  } catch (error) {
    setState('idle', `Could not save transcript. ${error.message}`, 'error');
    return null;
  }
}

async function rewriteStudioText() {
  if ($('run').disabled) return;
  const { profile } = studioInstructions();
  const memo = await saveStudioText();
  if (memo) await runRewrite(memo, profile);
}

async function importStudioAudio(file) {
  if (!file || $('browser-import').disabled) return;
  if (!/\.(wav|ogg)$/i.test(file.name) || !file.size || file.size > 25 * 1024 * 1024) {
    return toast('Choose a WAV or Ogg file up to 25 MB.');
  }
  setState('uploading', 'Transcribing…');
  try {
    const signature = String.fromCharCode(...new Uint8Array(await file.slice(0, 12).arrayBuffer()));
    const wav = signature.startsWith('RIFF') && signature.endsWith('WAVE');
    if (!wav && !signature.startsWith('OggS')) {
      return setState('idle', 'Unsupported audio file. Choose a WAV or Ogg file.', 'error');
    }
    const form = new FormData();
    form.append('audio', file, wav ? 'import.wav' : 'import.ogg');
    form.append('origin', 'web');
    const memo = await studioAudio.uploadAudioMemo(api, form, UPLOAD_TIMEOUT_MS);
    loadIntoComposeView(memo);
    setState('idle', memo.transcript == null ? NO_TRANSCRIPT : 'Audio imported');
    void loadHistory();
  } catch (error) {
    setState('idle', `Import incomplete. ${error.message} Check History before retrying.`, 'error');
  }
}

async function syncStudio() {
  setState('connecting', 'Connecting…');
  const result = await loadProfiles();
  if (result === 'stale') return;
  const ready = result === 'scribe';
  $('setup-banner').hidden = ready;
  setState('idle', ready ? 'Ready' : 'Check your Scribe connection in Settings.', ready ? 'idle' : 'error');
  if (ready) void loadHistory();
}

// Keep the controls and their handlers shared. Only their placement changes on desktop.
function arrangeStudio() {
  const source = document.querySelector('.source-card');
  const header = source.querySelector('.btn-group');
  header.prepend($('record'), $('browser-cancel'));
  const actions = source.querySelector('.browser-transcript-actions');
  actions.append($('run'));
  const transcript = source.querySelector('.source-transcript');
  source.append($('browser-prompt').parentElement, actions);
  transcript.querySelector('.btn-group').prepend($('browser-save-text'));
  $('browser-target-slot').append($('target').closest('label'));
  const top = document.querySelector('.top');
  top.insertBefore($('tabs'), top.querySelector('.top-actions'));
  top.querySelector('.top-actions').prepend($('timer').parentElement);
  const icons = {
    copy: 'M9 9h11v12H9z M15 6V3H4v12h2',
    share: 'M12 15V3m-5 5 5-5 5 5 M5 13H3v8h18v-8h-2',
    refresh: 'M20 10a8 8 0 1 0-2 7 M20 4v6h-6',
    save: 'M4 3h12l4 4v14H4z M8 3v6h8V3 M8 21v-8h8v8',
    upload: 'M12 15V3m-5 5 5-5 5 5 M4 16v4h16v-4',
    compose: 'M12 4H4v16h16v-8 M10 14l1-4 8-8 3 3-8 8z',
    trash: 'M3 6h18 M6 6l1 15h10l1-15 M9 6V3h6v3 M10 10v7m4-7v7',
  };
  for (const [id, icon, label] of [
    ['browser-import', 'upload', 'Import WAV or Ogg audio'], ['new-memo', 'compose', 'New memo'],
    ['browser-devices', 'refresh', 'Find microphones'], ['browser-save-text', 'save', 'Save transcript'],
    ['copy-raw', 'copy', 'Copy transcript'], ['share-raw', 'share', 'Share transcript'],
    ['browser-draft-copy', 'copy', 'Copy live draft'], ['nb-copy', 'copy', 'Copy page'],
    ['nb-share', 'share', 'Share page'], ['nb-rerun', 'refresh', 'Re-run page'],
    ['browser-delete-output', 'trash', 'Delete page'],
  ]) {
    const button = $(id);
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    const path = document.createElementNS(svg.namespaceURI, 'path');
    path.setAttribute('d', icons[icon]);
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('aria-hidden', 'true');
    svg.append(path);
    button.replaceChildren(svg);
    button.classList.add('icon-btn');
    button.setAttribute('aria-label', label);
    button.title = label;
  }
}

async function startStudio() {
  storageAvailable = true;
  studioAudio = await import('./browser-capture.js');
  arrangeStudio();
  $('profile-chips').hidden = true;
  $('browser-draft-text').textContent = '';
  $('browser-draft-text').setAttribute('aria-live', 'polite');
  const saved = await storageGet(CONFIG_STORAGE_KEY);
  if (['dark', 'light'].includes(saved?.theme)) theme = saved.theme;
  const provision = await fetch('./config.json', { cache: 'no-store', credentials: 'omit', redirect: 'error' });
  if (provision.ok) {
    const settings = await provision.json();
    const parsed = validateServerUrl(settings.endpoint);
    if (!parsed.ok) throw new Error(parsed.error);
    provisionedUrl = parsed.url;
    provisionedProfile = settings.profile;
  } else if (provision.status !== 404) throw new Error('Cannot load Studio configuration.');
  config = normalizeConfig(saved ?? { serverUrl: provisionedUrl });
  if (provisionedUrl && config.serverUrl) config.serverUrl = provisionedUrl;
  if (config.serverUrl && saved?.serverUrl === config.serverUrl) {
    if (typeof saved.preferredProfile === 'string') preferredProfile = saved.preferredProfile;
    for (const [profile, target] of Object.entries(saved.preferredTargets ?? {})) {
      if (typeof target === 'string' && target) preferredTargets.set(profile, target);
    }
  }
  config.rememberKey = false;
  applyDisplayPreferences();
  updateConnectionChrome();
  matchMedia('(prefers-color-scheme: dark)').addEventListener('change', applyDisplayPreferences);
  $('browser-theme').onchange = () => {
    theme = $('browser-theme').value;
    applyDisplayPreferences();
    void storageSet(CONFIG_STORAGE_KEY, config);
  };
  $('browser-profile').onchange = () => {
    preferredProfile = $('browser-profile').value;
    selectStudioProfile(preferredProfile);
    void storageSet(CONFIG_STORAGE_KEY, config);
  };
  $('target').onchange = () => {
    preferredProfile = selectedProfile;
    preferredTargets.set(selectedProfile, $('target').value);
    void storageSet(CONFIG_STORAGE_KEY, config);
  };
  $('browser-mic').onchange = updateStudioControls;
  $('browser-transcript').onscroll = event => {
    event.target.classList.toggle('scrolled', event.target.scrollTop > 0);
  };
  for (const id of ['browser-prompt', 'target', 'browser-transcript']) $(id).oninput = updateStudioControls;
  const editor = $('browser-editor');
  const editorText = $('browser-editor-text');
  $('browser-expand').onclick = () => {
    editorText.value = $('browser-prompt').value;
    $('browser-restore').hidden = selectedProfile === 'freeform';
    editor.showModal();
    editorText.focus();
    editorText.setSelectionRange(0, 0);
    editorText.scrollTop = 0;
  };
  $('browser-restore').onclick = () => {
    editorText.value = profiles.find(p => p.id === selectedProfile).prompt;
    editorText.focus();
  };
  $('browser-discard').onclick = () => editor.close();
  editor.onclose = () => { editorText.value = ''; };
  $('browser-apply').onclick = () => {
    $('browser-prompt').value = editorText.value;
    editor.close();
    $('browser-prompt').dispatchEvent(new Event('input'));
  };
  $('browser-prompt').addEventListener('input', () => {
    const prompt = $('browser-prompt');
    if (!prompt.validity.valid) prompt.reportValidity();
  });
  $('browser-save-text').onclick = () => void saveStudioText();
  $('browser-delete-output').onclick = async () => {
    const entry = notebookEntries[activeOutputIndex];
    if (!entry?.id || !currentMemo || $('browser-delete-output').disabled) return;
    if (!confirm('Delete this Notebook page? Your transcript and other pages will be kept.')) return;
    setState('uploading', 'Deleting page…');
    try {
      const memo = await api(`/v1/memos/${encodeURIComponent(currentMemo.id)}/outputs/${encodeURIComponent(entry.id)}`, { method: 'DELETE' });
      studioAudio.validateMemo(memo, currentMemo.id);
      loadIntoComposeView(memo);
      setState('idle', 'Page deleted.');
      void loadHistory();
    } catch (error) {
      setState('idle', `Could not delete page. ${error.message}`, 'error');
    }
  };
  $('browser-sync').onclick = () => void syncStudio();
  $('browser-devices').onclick = async () => {
    setState('starting', 'Finding microphones…');
    try {
      const devices = await studioAudio.listMicrophones();
      const mic = $('browser-mic');
      const previous = mic.value;
      mic.replaceChildren(new Option('System default', ''), ...devices.map(d => new Option(d.label, d.deviceId)));
      if (devices.some(d => d.deviceId === previous)) mic.value = previous;
      setState('idle', 'Choose your microphone, then record.');
    } catch (error) { setState('idle', error.message, 'error'); }
  };
  $('browser-cancel').onclick = async () => {
    if (state !== 'recording') return;
    stopTimers();
    setState('uploading', 'Cancelling…');
    await dictation.cancel();
    dictation = null;
    resetComposeView();
    setState('idle', 'Recording cancelled.');
  };
  $('browser-download').onclick = () => {
    const link = document.createElement('a');
    link.href = URL.createObjectURL(dictation.recoverAudio());
    link.download = 'recording.wav';
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 30000);
  };
  $('browser-draft-copy').onclick = () => void copyText($('browser-draft-text').textContent, 'live draft');
  $('browser-import').onclick = () => $('browser-file').click();
  $('browser-file').onchange = () => {
    const file = $('browser-file').files[0];
    $('browser-file').value = '';
    void importStudioAudio(file);
  };
  $('browser-new-profile-copy').onclick = () => {
    editing = null;
    $('f-label').value += ' (copy)';
    $('form-title').textContent = 'New profile';
    $('browser-new-profile-copy').hidden = $('f-delete').hidden = true;
    $('f-label').focus();
  };
  $('browser-disconnect').onclick = () => {
    $('cfg-reset').dataset.armed = 'true';
    void resetSettings();
  };
  window.addEventListener('beforeunload', event => {
    if (dictation || transcriptEdited() || state === 'uploading') {
      event.preventDefault();
      event.returnValue = '';
    }
  });
  window.addEventListener('keydown', event => {
    if (!$('copy-sheet').hidden) return;
    if (event.key === 'Escape' && settingsOpen) return openSettings(false);
    if (activeTab !== 'compose' || settingsOpen || event.repeat) return;
    if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      $('run').click();
    }
  });
  if (isConfigured()) await syncStudio();
  else {
    $('setup-banner').hidden = false;
    setState('idle', 'Connect to Scribe to get started.', 'unconfigured');
  }
}

// ---------- wiring ----------

$('btn-settings').addEventListener('click', () => openSettings(!settingsOpen));
$('btn-settings-back').addEventListener('click', () => openSettings(false));
$('btn-open-setup').addEventListener('click', () => openSettings(true));
$('settings-form').addEventListener('submit', (event) => void saveSettings(event));
$('cfg-test').addEventListener('click', () => void testConnection());
$('cfg-reset').addEventListener('click', () => void resetSettings());
$('cfg-key-clear').addEventListener('click', () => {
  pendingClearKey = true;
  $('cfg-api-key').value = '';
  syncKeyBadge();
  setCfgFeedback('API key will be removed when you tap Save & connect.');
});

for (const button of $('cfg-text-scale').querySelectorAll('button')) {
  button.addEventListener('click', () => {
    config = { ...config, textScale: button.dataset.scale };
    applyDisplayPreferences();
    void storageSet(CONFIG_STORAGE_KEY, config);
  });
}
$('cfg-ruled-paper').addEventListener('change', () => {
  config = { ...config, ruledPaper: $('cfg-ruled-paper').checked };
  applyDisplayPreferences();
  void storageSet(CONFIG_STORAGE_KEY, config);
});

wireArrowNav($('tabs'), 'button[role="tab"]');
wireArrowNav($('notebook-tabs'), 'button[role="tab"]');
wireArrowNav($('profile-chips'), 'button[role="radio"]');
wireArrowNav($('cfg-text-scale'), 'button[role="radio"]');

$('record').addEventListener('click', () => void toggleRecording());
function newMemo() {
  if (studio && !canReplaceMemo()) return;
  resetComposeView();
  showTab('compose');
}
$('new-memo').addEventListener('click', newMemo);
$('history-new-memo').addEventListener('click', newMemo);
$('retry').addEventListener('click', () => {
  if (studio && dictation && state === 'idle') return void finishDictation(true);
  if (pendingUpload && state === 'idle' && isConfigured()) {
    void upload(pendingUpload.ogg, pendingUpload.durationMs, pendingUpload.droppedFrames || 0);
  }
});
$('copy-raw').addEventListener('click', () => void copyText(studio ? $('browser-transcript').value : currentMemo.transcript, 'transcript'));
$('share-raw').addEventListener('click', () => void shareText(studio ? $('browser-transcript').value : currentMemo.transcript, 'Anvil Scribe transcript'));
$('run').addEventListener('click', () => studio ? void rewriteStudioText() : void runRewrite());

$('nb-copy').addEventListener('click', () => {
  const entry = notebookEntries[activeOutputIndex];
  if (entry?.text) void copyText(entry.text, entry.profileLabel || 'rewrite');
});
$('nb-share').addEventListener('click', () => {
  const entry = notebookEntries[activeOutputIndex];
  if (entry?.text) void shareText(entry.text, entry.profileLabel || 'Anvil Scribe');
});
$('nb-hud').addEventListener('click', () => {
  const entry = notebookEntries[activeOutputIndex];
  if (entry?.text) { void showResult(entry.text); toast('Shown on glasses'); }
});
$('nb-rerun').addEventListener('click', () => {
  const entry = notebookEntries[activeOutputIndex];
  if (currentMemo && entry?.profile && state === 'idle') {
    const replaceIdx = entry.state === 'failed' ? activeOutputIndex : -1;
    void runRewrite(currentMemo, entry.profile, entry.target || $('target').value, replaceIdx, entry.steering || '');
  }
});

for (const button of $('tabs').querySelectorAll('button')) button.addEventListener('click', () => showTab(button.dataset.tab));
$('new-profile').addEventListener('click', () => openProfileForm(null));
$('profile-form').addEventListener('submit', saveProfile);
$('f-cancel').addEventListener('click', () => { $('profile-form').hidden = true; });
$('f-delete').addEventListener('click', () => void deleteProfile());

$('copy-done').addEventListener('click', () => closeCopySheet());
$('copy-sheet').addEventListener('click', (event) => {
  if (event.target === $('copy-sheet')) closeCopySheet();
});
window.addEventListener('keydown', (event) => {
  if (event.key === 'Escape' && !$('copy-sheet').hidden) {
    event.preventDefault();
    closeCopySheet();
  }
});

function handleLifecycle(nextState) {
  lifecycleState = nextState;
  if (nextState !== 'running') {
    clearHudRetry();
    previewAbort?.abort('suspended');
    previewAbort = null;
    stopTimers();
    if (state === 'starting') {
      captureToken += 1;
      cancelled = true;
      setState('idle', isConfigured() ? 'Tap the mic or press the glasses button.' : 'Configure your Anvil Scribe server in Settings.', isConfigured() ? 'idle' : 'unconfigured');
    } else if (state === 'recording' && capture) {
      void stopRecording();
    }
  } else if (state === 'recording' && capture) {
    if (!clockTimer) clockTimer = setInterval(() => { $('timer').textContent = clock(Date.now() - startedAt); }, 250);
    if (!previewTimer) previewTimer = setInterval(() => void preview(), PREVIEW_EVERY_MS);
  }
}

async function start() {
  try {
    if (studio) return await startStudio();
    const sdk = await import('./vendor/gm-plugin-web-sdk.esm.js');
    gm = sdk.createGMPlugin();
    opusRecordingToOgg = sdk.opusRecordingToOgg;
    await gm.ready();
    const capabilities = await gm.runtime.getCapabilities();
    storageAvailable = capabilities?.storage !== false;
    if (!capabilities?.audio) {
      setState('idle', 'This host has no glasses microphone capability.', 'error');
      $('record').disabled = true;
      return;
    }

    // Hydrate saved config & optional key BEFORE subscribing to device.connection so
    // configured boots do not flash the "Open Settings" prompt on the glasses.
    const savedCfg = await storageGet(CONFIG_STORAGE_KEY);
    if (!userMutatedSettings) {
      config = normalizeConfig(savedCfg);
      if (config.rememberKey) {
        const savedKey = await storageGet(KEY_STORAGE_KEY);
        const keyRes = validateApiKey(typeof savedKey === 'string' ? savedKey : '');
        apiKey = keyRes.ok ? keyRes.key : '';
      } else {
        void storageRemove(KEY_STORAGE_KEY);
      }
    }
    applyDisplayPreferences();
    updateConnectionChrome();

    sdkUnsubs.push(gm.on('device.button', (event) => onGlassesButton(event.action)));
    sdkUnsubs.push(gm.on('device.connection', (event) => {
      const connected = event.connected === true;
      pageCreated = false;
      hudRetryCount = 0;
      clearHudRetry();
      showGlassesConnection(connected);
      if (!connected && state === 'starting') {
        captureToken += 1;
        cancelled = true;
        setState('idle', 'Glasses disconnected.', 'error');
      } else if (!connected && state === 'recording') {
        void stopRecording();
      }
      if (connected && glassesOpen) {
        if (lastHud) void showOnGlasses(lastHud.text, lastHud.paging);
        else if (isConfigured()) void showReady();
        else void showOnGlasses('Anvil Scribe\nOpen Settings on phone\nto connect your server');
      }
    }));
    sdkUnsubs.push(gm.on('runtime.lifecycleChanged', ({ state: nextState }) => handleLifecycle(nextState)));
    try {
      const sub = await gm.device.subscribeEvents(['button', 'connection']);
      deviceSubId = sub?.subscriptionId ?? null;
    } catch (error) {
      console.warn('device.subscribeEvents failed', error);
    }
    try { showGlassesConnection((await gm.device.getInfo()).connected === true); } catch { showGlassesConnection(null); }
    try { handleLifecycle((await gm.runtime.getLifecycleState()).state); } catch {}

    if (!isConfigured()) {
      $('setup-banner').hidden = false;
      setState('idle', 'Configure your Anvil Scribe server in Settings.', 'unconfigured');
      void showOnGlasses('Anvil Scribe\nOpen Settings on phone\nto connect your server');
      return;
    }

    $('setup-banner').hidden = true;
    const gen = configGeneration;
    const status = await loadProfiles(gen);
    if (closed || gen !== configGeneration || status === 'stale') return;
    if (status === 'scribe') {
      void loadHistory(gen);
      setState('idle', studio ? 'Ready' : 'Tap the mic or press the glasses button.');
      void showReady();
    } else if (status === 'basic') {
      setState('idle', 'Connected for voice dictation.');
      void showReady();
    } else {
      setState('idle', 'Could not reach server. Check Settings.', 'error');
      void showOnGlasses('Server unreachable\nCheck Settings on phone');
    }
  } catch (error) {
    setState('idle', `${error.code || 'ERROR'}: ${error.message || String(error)}. Check permissions, then reload.`, 'error');
    $('record').disabled = true;
  }
}

window.addEventListener('pagehide', () => {
  closed = true;
  captureToken += 1;
  clearHudRetry();
  stopTimers();
  previewAbort?.abort('close');
  uploadAbort?.abort('close');
  loadProfilesAbort?.abort('close');
  loadHistoryAbort?.abort('close');
  rewriteAbort?.abort('close');
  if (dictation) void dictation.cancel().catch(() => {});
  if (capture) void capture.stop().catch(() => {});
  capture = null;
  apiKey = '';
  $('cfg-api-key').value = '';
  for (const unsub of sdkUnsubs.reverse()) {
    try { unsub?.(); } catch {}
  }
  if (deviceSubId && gm?.device?.unsubscribeEvents) {
    void gm.device.unsubscribeEvents(deviceSubId).catch(() => {});
  }
  gm?.close();
});
void start();
