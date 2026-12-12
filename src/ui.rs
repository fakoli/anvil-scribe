//! Anvil Scribe native GPUI desktop studio views.
//!
//! Landscape-first studio featuring:
//! - Translucent Liquid Glass top bar (`Compose | History (N) | Profiles (N)` + icon-only Gear).
//! - Live recording indicator (`REC · m:ss` + animated 4-bar waveform) with streaming transcript
//!   preview directly into the Transcript editor.
//! - Compose 2-side split: frosted **Source** panel (icon controls + tooltips, no whole-memo
//!   Delete) beside a tactile ruled **Notebook** with physical page-index tabs (`Profile · model`)
//!   and `Copy` / native macOS `Share` / `Re-run` / `Delete` icon controls.
//! - Compact collapsible **History** table with inline full transcript, per-output tabs/actions,
//!   and inline Profile + Model re-encoding (`Generate`).
//! - Master–Detail **Profiles** view (slim left list + focused right detail/editor pane).
//! - Two-pane macOS / Antigravity **Settings** (`General`, `Models`, `Display`, `About`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, ClipboardItem, Context, Corner, Div, Entity, FocusHandle,
    Focusable, FontWeight, Hsla, IntoElement, KeyBinding, MouseButton, PathPromptOptions,
    SharedString, Subscription, Timer, Window, actions, anchored, canvas, deferred, div, fill,
    point, prelude::*, px, rems, size,
};

use crate::audio::{AudioError, LiveMicCapture, inspect_audio_file, preview_chunk_from_pcm16_wav};
use crate::core::{
    ConnectionMode, DEFAULT_SCALE_INDEX, FIXTURE_IDENTITY, FIXTURE_LIMITS, FREEFORM_PROFILE_ID,
    MemoOrigin, ModelTarget, ProfileInput, RemoteConnectionStatus, RewriteBlocker, RouteMode,
    LiveDraftCommit, ScribeProfile, StatusTone, TEXT_SCALES, TargetInput, UnresolvedJob, WorkspaceState,
    compose_rewrite_steering,
    format_bytes, format_relative_time, validate_credential_ref,
};
use crate::icons::{Icon, icon};
use crate::keychain;
use crate::scribe_client::{
    RemoteJobStatus, ScribeClient, ScribeError, origin_wire_str, validate_server_url,
};
use crate::settings_store::{self, PersistedCustomTarget, PersistedSettings};
use crate::share::{ShareOutcome, share_text};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{Theme, ThemeMode};

actions!(
    anvil_scribe,
    [
        OpenAbout,
        OpenSettings,
        QuitApp,
        NewMemoAction,
        ToggleRecordAction,
        ImportAudioAction,
        RewriteAction,
        CopyActivePage,
        SwitchCompose,
        SwitchHistory,
        SwitchProfiles,
        ToggleThemeAction,
        ZoomInAction,
        ZoomOutAction,
        ZoomResetAction,
        DismissOverlay,
    ]
);

/// Registers global studio keyboard shortcuts across macOS (`⌘`) and Linux/Windows (`Ctrl`).
pub fn bind_studio_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("cmd-q", QuitApp, None),
        KeyBinding::new("ctrl-q", QuitApp, None),
        KeyBinding::new("cmd-n", NewMemoAction, None),
        KeyBinding::new("ctrl-n", NewMemoAction, None),
        KeyBinding::new("cmd-r", ToggleRecordAction, None),
        KeyBinding::new("ctrl-r", ToggleRecordAction, None),
        KeyBinding::new("cmd-i", ImportAudioAction, None),
        KeyBinding::new("ctrl-i", ImportAudioAction, None),
        KeyBinding::new("cmd-enter", RewriteAction, None),
        KeyBinding::new("ctrl-enter", RewriteAction, None),
        KeyBinding::new("cmd-shift-c", CopyActivePage, None),
        KeyBinding::new("ctrl-shift-c", CopyActivePage, None),
        KeyBinding::new("cmd-1", SwitchCompose, None),
        KeyBinding::new("ctrl-1", SwitchCompose, None),
        KeyBinding::new("cmd-2", SwitchHistory, None),
        KeyBinding::new("ctrl-2", SwitchHistory, None),
        KeyBinding::new("cmd-3", SwitchProfiles, None),
        KeyBinding::new("ctrl-3", SwitchProfiles, None),
        KeyBinding::new("cmd-=", ZoomInAction, None),
        KeyBinding::new("ctrl-=", ZoomInAction, None),
        KeyBinding::new("cmd--", ZoomOutAction, None),
        KeyBinding::new("ctrl--", ZoomOutAction, None),
        KeyBinding::new("cmd-0", ZoomResetAction, None),
        KeyBinding::new("ctrl-0", ZoomResetAction, None),
        KeyBinding::new("escape", DismissOverlay, None),
    ]);
}

/// Lightweight themed hover tooltip view for GPUI `.tooltip(...)`.
struct SimpleTooltip {
    text: SharedString,
    theme: Theme,
}

impl Render for SimpleTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(self.theme.border_strong)
            .bg(self.theme.popover_bg)
            .shadow(self.theme.popover_shadow())
            .text_color(self.theme.text)
            .text_size(rems(0.74))
            .whitespace_nowrap()
            .child(self.text.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceTab {
    Compose,
    History,
    Profiles,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsSection {
    General,
    Models,
    Display,
    About,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OpenMenu {
    None,
    ComposeProfile,
    ComposeModel,
    HistoryProfile(String),
    HistoryModel(String),
    ProfileDetailTarget,
    ProfileFormTarget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PillTone {
    Neutral,
    Brand,
    Warn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonKind {
    Default,
    Primary,
    Danger,
    Subtle,
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn mono_font_family() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Menlo"
    }
    #[cfg(target_os = "windows")]
    {
        "Consolas"
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        "monospace"
    }
}

#[derive(Clone, Debug)]
enum PendingSendRequest {
    Rewrite {
        memo_id: String,
        profile_id: String,
        target_id: String,
        steering: String,
        from_history: bool,
    },
    StartLiveMic,
    ImportAudioFile {
        path: PathBuf,
        label: String,
    },
}

impl PendingSendRequest {
    fn is_compose_for(&self, active_memo_id: &str) -> bool {
        match self {
            Self::Rewrite {
                memo_id,
                from_history,
                ..
            } => !*from_history && memo_id == active_memo_id,
            Self::StartLiveMic | Self::ImportAudioFile { .. } => true,
        }
    }

    fn is_history(&self) -> bool {
        matches!(self, Self::Rewrite { from_history: true, .. })
    }

    fn compose_prompt(&self, server_url: &str) -> (String, String) {
        match self {
            Self::Rewrite { .. } => (
                format!("Send transcript to {server_url}?"),
                "Your transcript and steering will be sent to this Anvil Scribe server. This session will not ask again for this server.".to_string(),
            ),
            Self::StartLiveMic => (
                format!("Send microphone audio to {server_url}?"),
                "Live microphone audio will be streamed for preview and uploaded for transcription on this Anvil Scribe server. This session will not ask again for this server.".to_string(),
            ),
            Self::ImportAudioFile { label, .. } => (
                format!("Upload {label} to {server_url}?"),
                "The selected audio file will be uploaded to this Anvil Scribe server for transcription. This session will not ask again for this server.".to_string(),
            ),
        }
    }
}

pub struct AnvilScribeApp {
    focus_handle: FocusHandle,
    workspace: WorkspaceState,
    remote_client: Option<ScribeClient>,
    remote_session_gen: u64,
    pending_send_confirm: Option<PendingSendRequest>,
    reconciling_memo_id: Option<String>,
    active_tab: WorkspaceTab,
    settings_section: SettingsSection,
    theme_mode: ThemeMode,
    scale_index: usize,
    ruled_paper: bool,
    open_menu: OpenMenu,

    // Recording loop generation guard, optional native mic stream & brief copy-check flash token
    recording_session_gen: u64,
    live_mic: Option<LiveMicCapture>,
    live_preview_in_flight: bool,
    live_preview_completion: Option<Arc<(Mutex<Option<(Result<crate::scribe_client::LivePreview, ScribeError>, usize)>>, Condvar)>>,
    live_preview_cursor_samples: usize,
    live_preview_revision: u64,
    /// Immutable formatting contract for the active microphone take.
    live_recording_format: Option<(String, String, String)>,
    #[cfg(feature = "test-support")]
    rendered_live_preview_revision: Cell<u64>,
    #[cfg(feature = "test-support")]
    rendered_live_preview_text: RefCell<String>,
    #[cfg(feature = "test-support")]
    test_capture: Option<LiveMicCapture>,
    copied_flash_key: Option<String>,
    copied_flash_gen: u64,

    // Inline feedback messages
    page_feedback: Option<(String, StatusTone, String)>,
    history_feedback: Option<(String, StatusTone, String)>,

    // Compose inputs
    transcript_input: Entity<TextInput>,
    steering_input: Entity<TextInput>,

    // History table state
    search_input: Entity<TextInput>,
    expanded_history_memos: HashSet<String>,
    history_reencode_profile: HashMap<String, String>,
    history_reencode_target: HashMap<String, String>,

    // Profiles Master-Detail state & form inputs
    selected_profile_detail_id: String,
    creating_profile: bool,
    editing_profile_id: Option<String>,
    profile_form_default_target: Option<String>,
    profile_label_input: Entity<TextInput>,
    profile_desc_input: Entity<TextInput>,
    profile_prompt_input: Entity<TextInput>,

    // Settings view state & form inputs
    draft_conn_mode: ConnectionMode,
    auto_connect_on_launch: bool,
    /// A connection attempt saved for retry but not yet confirmed by remote sync.
    pending_server_url: Option<String>,
    server_url_input: Entity<TextInput>,
    server_auth_ref_input: Entity<TextInput>,
    keychain_panel_open: bool,
    keychain_ref_input: Entity<TextInput>,
    keychain_secret_input: Entity<TextInput>,
    keychain_feedback: Option<(StatusTone, String)>,
    adding_model: bool,
    model_label_input: Entity<TextInput>,
    model_id_input: Entity<TextInput>,
    model_endpoint_input: Entity<TextInput>,
    model_cred_ref_input: Entity<TextInput>,
    model_detail_input: Entity<TextInput>,

    _subscriptions: Vec<Subscription>,
}

/// Private acceptance-harness observation of semantic live-recording state.
#[cfg(feature = "test-support")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LivePreviewTestSnapshot {
    pub active_memo_id: String,
    pub cursor_samples: usize,
    pub request_in_flight: bool,
    pub recording: bool,
    pub accepted_revision: u64,
    pub rendered_revision: u64,
    pub rendered_text: String,
    pub status_notice: Option<String>,
}

impl Focusable for AnvilScribeApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl AnvilScribeApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let persisted = settings_store::load_default();
        let theme_mode = if persisted.theme_mode.eq_ignore_ascii_case("light") {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        let scale_index = persisted
            .scale_index
            .min(TEXT_SCALES.len().saturating_sub(1));
        let ruled_paper = persisted.ruled_paper;
        let auto_connect_on_launch = persisted.auto_connect_on_launch;
        let saved_server_url = persisted.server_url.clone();
        let saved_auth_ref = persisted.server_auth_ref.clone();

        let theme = Theme::for_mode(theme_mode);
        let mut workspace = WorkspaceState::new(unix_now_ms());
        workspace.settings.server_url = saved_server_url.clone();
        workspace.settings.server_auth_ref = saved_auth_ref.clone();
        workspace.settings.custom_targets = persisted
            .custom_targets
            .into_iter()
            .map(PersistedCustomTarget::into_model_target)
            .collect();
        for (prof_id, target_id) in persisted.builtin_default_targets {
            workspace.builtin_default_targets.insert(prof_id, target_id);
        }
        if let Some(explicit) = persisted.default_target_is_explicit {
            workspace.restore_default_target_with_explicit(&persisted.default_target_id, explicit);
        } else {
            workspace.restore_default_target(&persisted.default_target_id);
        }
        workspace.restore_compose_selection(
            &persisted.last_compose_profile_id,
            persisted.last_compose_target_ids.into_iter().collect(),
            unix_now_ms(),
        );

        let transcript_input = cx.new(|cx| {
            TextInput::new(
                "transcript-input",
                "Start speaking or typing\u{2026}",
                true,
                7,
                1.02,
                theme,
                cx,
            )
        });
        let steering_input = cx.new(|cx| {
            TextInput::new(
                "steering-input",
                "Optional instructions (tone, audience, length)\u{2026}",
                true,
                2,
                0.92,
                theme,
                cx,
            )
        });
        let search_input = cx.new(|cx| {
            TextInput::new(
                "history-search-input",
                "Filter memos\u{2026}",
                false,
                1,
                0.85,
                theme,
                cx,
            )
        });

        let profile_label_input = cx.new(|cx| {
            TextInput::new(
                "profile-label-input",
                "e.g. Standup update",
                false,
                1,
                0.875,
                theme,
                cx,
            )
        });
        let profile_desc_input = cx.new(|cx| {
            TextInput::new(
                "profile-desc-input",
                "Yesterday, today and blockers.",
                false,
                1,
                0.875,
                theme,
                cx,
            )
        });
        let profile_prompt_input = cx.new(|cx| {
            TextInput::new(
                "profile-prompt-input",
                "Describe the structure, tone and rules\u{2026}",
                true,
                5,
                0.875,
                theme,
                cx,
            )
        });

        let server_url_input = cx.new(|cx| {
            TextInput::new(
                "server-url-input",
                "http://127.0.0.1:8787 or https://scribe.example.test",
                false,
                1,
                0.875,
                theme,
                cx,
            )
        });
        let server_auth_ref_input = cx.new(|cx| {
            TextInput::new(
                "server-auth-ref-input",
                "e.g. keychain:scribe-token (optional, non-secret)",
                false,
                1,
                0.875,
                theme,
                cx,
            )
        });
        let keychain_ref_input = cx.new(|cx| {
            TextInput::new(
                "keychain-ref-input",
                "e.g. keychain:scribe-token",
                false,
                1,
                0.875,
                theme,
                cx,
            )
        });
        let keychain_secret_input = cx.new(|cx| {
            TextInput::new(
                "keychain-secret-input",
                "Paste bearer token or API key (cleared after save)",
                false,
                1,
                0.875,
                theme,
                cx,
            )
            .with_masked(true)
        });
        let model_label_input = cx.new(|cx| {
            TextInput::new(
                "model-label-input",
                "e.g. External Writer",
                false,
                1,
                0.875,
                theme,
                cx,
            )
        });
        let model_id_input = cx.new(|cx| {
            TextInput::new(
                "model-id-input",
                "e.g. gpt-4.1-mini",
                false,
                1,
                0.875,
                theme,
                cx,
            )
        });
        let model_endpoint_input = cx.new(|cx| {
            TextInput::new(
                "model-endpoint-input",
                "https://api.example.test/v1",
                false,
                1,
                0.875,
                theme,
                cx,
            )
        });
        let model_cred_ref_input = cx.new(|cx| {
            TextInput::new(
                "model-cred-ref-input",
                "e.g. keychain:my-provider (never paste raw keys)",
                false,
                1,
                0.875,
                theme,
                cx,
            )
        });
        let model_detail_input = cx.new(|cx| {
            TextInput::new(
                "model-detail-input",
                "Short description shown in Settings",
                false,
                1,
                0.875,
                theme,
                cx,
            )
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(
            &transcript_input,
            |this, _, event: &TextInputEvent, cx| {
                let TextInputEvent::Changed(text) = event;
                this.workspace.update_transcript(text.clone(), unix_now_ms());
                cx.notify();
            },
        ));
        subscriptions.push(cx.subscribe(
            &steering_input,
            |this, _, event: &TextInputEvent, cx| {
                let TextInputEvent::Changed(text) = event;
                this.workspace.update_steering(text.clone(), unix_now_ms());
                cx.notify();
            },
        ));
        subscriptions.push(cx.subscribe(
            &search_input,
            |this, _, event: &TextInputEvent, cx| {
                let TextInputEvent::Changed(text) = event;
                this.workspace.search_query = text.clone();
                cx.notify();
            },
        ));

        if !saved_server_url.is_empty() {
            server_url_input.update(cx, |ti, cx| ti.set_text(saved_server_url, cx));
        }
        if !saved_auth_ref.is_empty() {
            server_auth_ref_input.update(cx, |ti, cx| ti.set_text(saved_auth_ref, cx));
        }

        Self {
            focus_handle: cx.focus_handle(),
            draft_conn_mode: workspace.settings.connection_mode,
            auto_connect_on_launch,
            pending_server_url: None,
            workspace,
            remote_client: None,
            remote_session_gen: 0,
            pending_send_confirm: None,
            reconciling_memo_id: None,
            active_tab: WorkspaceTab::Compose,
            settings_section: SettingsSection::General,
            theme_mode,
            scale_index,
            ruled_paper,
            open_menu: OpenMenu::None,
            recording_session_gen: 0,
            live_mic: None,
            live_preview_in_flight: false,
            live_preview_completion: None,
            live_preview_cursor_samples: 0,
            live_preview_revision: 0,
            live_recording_format: None,
            #[cfg(feature = "test-support")]
            rendered_live_preview_revision: Cell::new(0),
            #[cfg(feature = "test-support")]
            rendered_live_preview_text: RefCell::new(String::new()),
            #[cfg(feature = "test-support")]
            test_capture: None,
            copied_flash_key: None,
            copied_flash_gen: 0,
            page_feedback: None,
            history_feedback: None,
            transcript_input,
            steering_input,
            search_input,
            expanded_history_memos: HashSet::new(),
            history_reencode_profile: HashMap::new(),
            history_reencode_target: HashMap::new(),
            selected_profile_detail_id: "note".to_string(),
            creating_profile: false,
            editing_profile_id: None,
            profile_form_default_target: None,
            profile_label_input,
            profile_desc_input,
            profile_prompt_input,
            server_url_input,
            server_auth_ref_input,
            keychain_panel_open: false,
            keychain_ref_input,
            keychain_secret_input,
            keychain_feedback: None,
            adding_model: false,
            model_label_input,
            model_id_input,
            model_endpoint_input,
            model_cred_ref_input,
            model_detail_input,
            _subscriptions: subscriptions,
        }
    }

    pub fn focus_transcript(&self, window: &mut Window, cx: &App) {
        window.focus(&self.transcript_input.focus_handle(cx));
    }

    /// Private acceptance harness hook. Normal builds have no injected capture path.
    #[cfg(feature = "test-support")]
    pub fn install_test_capture(&mut self, capture: LiveMicCapture) {
        self.test_capture = Some(capture);
    }

    #[cfg(feature = "test-support")]
    pub fn append_test_capture_pcm(&mut self, samples: &[i16]) {
        if let Some(capture) = self.live_mic.as_ref().or(self.test_capture.as_ref()) {
            capture.append_pcm16_for_test(samples);
        }
    }

    /// Confirms the Compose frame included the latest formatted draft.
    #[cfg(feature = "test-support")]
    pub fn rendered_live_preview_revision_for_test(&self) -> u64 {
        self.rendered_live_preview_revision.get()
    }

    #[cfg(feature = "test-support")]
    pub fn rendered_live_preview_text_for_test(&self) -> String {
        self.rendered_live_preview_text.borrow().clone()
    }

    #[cfg(feature = "test-support")]
    pub fn active_raw_transcript_for_test(&self) -> String {
        self.workspace.active_memo().raw_transcript.clone()
    }

    #[cfg(feature = "test-support")]
    pub fn active_output_text_for_test(&self) -> Option<String> {
        self.workspace
            .active_memo()
            .active_output()
            .map(|output| output.text.clone())
    }

    /// Returns only semantic UI state for the private native acceptance harness.
    #[cfg(feature = "test-support")]
    pub fn live_preview_snapshot_for_test(&self) -> LivePreviewTestSnapshot {
        LivePreviewTestSnapshot {
            active_memo_id: self.workspace.active_memo_id.clone(),
            cursor_samples: self.live_preview_cursor_samples,
            request_in_flight: self.live_preview_in_flight,
            recording: self.workspace.is_recording(),
            accepted_revision: self.workspace.accepted_live_preview_revision(),
            rendered_revision: self.rendered_live_preview_revision.get(),
            rendered_text: self.rendered_live_preview_text.borrow().clone(),
            status_notice: self.workspace.status_notice.as_ref().map(|(_, text)| text.clone()),
        }
    }

    /// Installs an isolated in-memory remote session for the private acceptance harness.
    #[cfg(feature = "test-support")]
    pub fn install_test_remote_client(
        &mut self,
        client: ScribeClient,
        server_url: String,
        targets: Vec<ModelTarget>,
        profiles: Vec<ScribeProfile>,
        cx: &mut Context<Self>,
    ) {
        self.remote_session_gen = self.remote_session_gen.wrapping_add(1);
        self.remote_client = Some(client);
        self.workspace
            .apply_remote_sync(server_url, targets, profiles, Vec::new(), unix_now_ms());
        self.workspace.confirm_remote_send();
        cx.notify();
    }

    #[cfg(feature = "test-support")]
    pub fn select_live_format_for_test(
        &mut self,
        profile_id: &str,
        target_id: &str,
        steering: String,
        cx: &mut Context<Self>,
    ) {
        self.workspace.select_profile(profile_id, unix_now_ms());
        self.workspace.select_compose_target(target_id);
        self.workspace.update_steering(steering, unix_now_ms());
        self.sync_active_memo_to_inputs(cx);
        cx.notify();
    }

    /// Drives the exact Record path with an injected private-harness capture.
    #[cfg(feature = "test-support")]
    pub fn start_live_recording_for_test(&mut self, cx: &mut Context<Self>) {
        self.begin_remote_live_mic(cx);
    }

    /// Drives the exact Stop path with an injected private-harness capture.
    #[cfg(feature = "test-support")]
    pub fn stop_live_recording_for_test(&mut self, cx: &mut Context<Self>) {
        self.stop_live_recording(cx);
    }

    /// Applies loaded persisted window scale and optional auto-connect after window creation.
    ///
    /// Stays strictly offline on launch unless `auto_connect_on_launch` was explicitly enabled
    /// by the user and a valid server URL is saved.
    pub fn apply_initial_window_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scale_index != DEFAULT_SCALE_INDEX {
            window.set_rem_size(px(16.0 * TEXT_SCALES[self.scale_index]));
        }
        if self.auto_connect_on_launch && !self.workspace.settings.server_url.is_empty() {
            self.connect_or_sync_remote(cx);
        }
    }

    fn snapshot_persisted_settings(&self) -> PersistedSettings {
        // Only Connect submits the form. Saving a Compose choice must never
        // persist an unfinished edit to the URL or credential reference.
        let server_url = self.pending_server_url.clone()
            .unwrap_or_else(|| self.workspace.settings.server_url.clone());
        let server_auth_ref = self.workspace.settings.server_auth_ref.clone();
        let builtin_default_targets: BTreeMap<String, String> = self
            .workspace
            .builtin_default_targets
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        let custom_targets: Vec<PersistedCustomTarget> = self
            .workspace
            .settings
            .custom_targets
            .iter()
            .map(PersistedCustomTarget::from)
            .collect();

        let mut snapshot = PersistedSettings {
            schema_version: settings_store::SETTINGS_SCHEMA_VERSION,
            server_url,
            server_auth_ref,
            auto_connect_on_launch: self.auto_connect_on_launch,
            theme_mode: match self.theme_mode {
                ThemeMode::Dark => "dark".to_string(),
                ThemeMode::Light => "light".to_string(),
            },
            scale_index: self.scale_index,
            ruled_paper: self.ruled_paper,
            default_target_id: self.workspace.settings.default_target_id.clone(),
            default_target_is_explicit: Some(self.workspace.settings.default_target_is_explicit),
            builtin_default_targets,
            last_compose_profile_id: self.workspace.last_compose_profile_id.clone(),
            last_compose_target_ids: self
                .workspace
                .last_compose_target_ids
                .iter()
                .map(|(profile_id, target_id)| (profile_id.clone(), target_id.clone()))
                .collect(),
            custom_targets,
        };
        // Even an unsuccessful connection can save the edited URL. Never pair
        // that URL with model choices from the previously connected server.
        if self.workspace.server_changed(&snapshot.server_url) {
            snapshot.default_target_id = crate::core::DEFAULT_TARGET_ID.to_string();
            snapshot.default_target_is_explicit = Some(false);
            snapshot.builtin_default_targets.clear();
            snapshot.last_compose_target_ids.clear();
        }
        snapshot
    }

    fn persist_settings(&self) {
        let snapshot = self.snapshot_persisted_settings();
        let _ = settings_store::save_default(&snapshot);
    }

    fn theme(&self) -> Theme {
        Theme::for_mode(self.theme_mode)
    }

    fn sync_theme_to_inputs(&self, cx: &mut Context<Self>) {
        let theme = self.theme();
        let rec_border = if self.workspace.is_recording() {
            Some(theme.bad)
        } else {
            None
        };
        for input in [
            &self.transcript_input,
            &self.steering_input,
            &self.search_input,
            &self.profile_label_input,
            &self.profile_desc_input,
            &self.profile_prompt_input,
            &self.server_url_input,
            &self.server_auth_ref_input,
            &self.keychain_ref_input,
            &self.keychain_secret_input,
            &self.model_label_input,
            &self.model_id_input,
            &self.model_endpoint_input,
            &self.model_cred_ref_input,
            &self.model_detail_input,
        ] {
            input.update(cx, |ti, cx| {
                ti.set_theme(theme);
                cx.notify();
            });
        }
        self.transcript_input
            .update(cx, |ti, cx| ti.set_border_override(rec_border, cx));
    }

    fn sync_active_memo_to_inputs(&self, cx: &mut Context<Self>) {
        let memo = self.workspace.active_memo();
        let transcript = memo.transcript.clone();
        let steering = memo.steering.clone();
        self.transcript_input
            .update(cx, |ti, cx| ti.set_text(transcript, cx));
        self.steering_input
            .update(cx, |ti, cx| ti.set_text(steering, cx));
    }

    fn set_theme_mode(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        if self.theme_mode == mode {
            return;
        }
        self.theme_mode = mode;
        self.sync_theme_to_inputs(cx);
        self.persist_settings();
        cx.notify();
    }

    fn apply_text_scale(&mut self, next_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let clamped = next_index.min(TEXT_SCALES.len() - 1);
        self.scale_index = clamped;
        window.set_rem_size(px(16.0 * TEXT_SCALES[clamped]));
        self.persist_settings();
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Live recording, streaming transcript preview & native audio import

    fn start_live_recording(&mut self, cx: &mut Context<Self>) {
        self.open_menu = OpenMenu::None;
        if self.workspace.workspace_locked() {
            return;
        }
        if self.active_remote_client().is_some() {
            if self.workspace.needs_first_send_confirmation() {
                self.pending_send_confirm = Some(PendingSendRequest::StartLiveMic);
                cx.notify();
                return;
            }
            self.begin_remote_live_mic(cx);
            return;
        }

        // Offline mode: strictly synthetic live-preview timer, zero audio hardware access.
        if !self.workspace.start_recording() {
            return;
        }
        let rec_color = self.theme().bad;
        self.transcript_input
            .update(cx, |ti, cx| ti.set_border_override(Some(rec_color), cx));
        cx.notify();

        let session_gen = self.recording_session_gen.wrapping_add(1);
        self.recording_session_gen = session_gen;

        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                let keep_going = weak
                    .update(cx, |this, cx| {
                        if this.recording_session_gen != session_gen
                            || !this.workspace.is_recording()
                        {
                            return false;
                        }
                        this.workspace.tick_synthetic_recording(350, unix_now_ms());
                        this.sync_active_memo_to_inputs(cx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn begin_remote_live_mic(&mut self, cx: &mut Context<Self>) {
        if self.workspace.workspace_locked() {
            return;
        }
        if !self.workspace.selected_profile_is_available() {
            self.workspace.status_notice = Some((
                StatusTone::Warning,
                RewriteBlocker::ProfileUnavailable.message().to_string(),
            ));
            cx.notify();
            return;
        }
        if self.workspace.selected_compose_target().is_none() {
            self.workspace.status_notice = Some((
                StatusTone::Warning,
                RewriteBlocker::TargetUnavailable.message().to_string(),
            ));
            cx.notify();
            return;
        }
        let Some((client, remote_gen)) = self.active_remote_client() else {
            return;
        };
        let active_memo = self.workspace.active_memo();
        if active_memo.selected_profile_id == FREEFORM_PROFILE_ID
            && active_memo.steering.trim().is_empty()
        {
            self.workspace.status_notice = Some((
                StatusTone::Warning,
                "Add a Live prompt or choose a formatting profile before recording."
                    .to_string(),
            ));
            cx.notify();
            return;
        }
        #[cfg(feature = "test-support")]
        let test_capture = self.test_capture.take();
        let capture = match {
            #[cfg(feature = "test-support")]
            {
                match test_capture {
                    Some(capture) => Ok(capture),
                    None => LiveMicCapture::start(),
                }
            }
            #[cfg(not(feature = "test-support"))]
            {
                LiveMicCapture::start()
            }
        } {
            Ok(cap) => cap,
            Err(err) => {
                self.workspace.status_notice =
                    Some((StatusTone::Warning, err.user_message().to_string()));
                cx.notify();
                return;
            }
        };
        if !self.workspace.start_live_mic_recording() {
            capture.cancel();
            return;
        }
        self.live_mic = Some(capture);
        self.live_recording_format = Some((
            self.workspace.active_memo().selected_profile_id.clone(),
            self.workspace.compose_target_id.clone(),
            self.workspace.active_memo().steering.clone(),
        ));
        self.live_preview_in_flight = false;
        self.live_preview_completion = None;
        self.live_preview_cursor_samples = 0;
        self.live_preview_revision = 0;
        let rec_color = self.theme().bad;
        self.transcript_input
            .update(cx, |ti, cx| ti.set_border_override(Some(rec_color), cx));
        cx.notify();

        let rec_gen = self.recording_session_gen.wrapping_add(1);
        self.recording_session_gen = rec_gen;

        cx.spawn(async move |weak, cx| {
            let mut meter_ticks: usize = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                meter_ticks = meter_ticks.wrapping_add(1);

                let step = weak
                    .update(cx, |this, cx| {
                        if this.recording_session_gen != rec_gen
                            || this.remote_session_gen != remote_gen
                            || !this.workspace.is_recording()
                        {
                            return (false, None);
                        }
                        let Some(mic) = this.live_mic.as_ref() else {
                            return (false, None);
                        };
                        if let Some(stream_err) = mic.take_stream_error() {
                            if let Some(cap) = this.live_mic.take() {
                                cap.cancel();
                            }
                            this.live_recording_format = None;
                            this.recording_session_gen =
                                this.recording_session_gen.wrapping_add(1);
                            this.live_preview_in_flight = false;
                            let _ = this.workspace.cancel_recording(unix_now_ms());
                            this.workspace.status_notice = Some((
                                StatusTone::Warning,
                                stream_err.user_message().to_string(),
                            ));
                            this.transcript_input
                                .update(cx, |ti, cx| ti.set_border_override(None, cx));
                            this.sync_active_memo_to_inputs(cx);
                            cx.notify();
                            return (false, None);
                        }

                        let levels = mic.levels();
                        let elapsed = mic.elapsed_ms();
                        let capped = mic.is_capped();
                        this.workspace.update_live_recording_meter(elapsed, levels);

                        let preview = if !capped
                            && meter_ticks % 17 == 0
                            && !this.live_preview_in_flight
                        {
                            let chunk = mic.next_preview_chunk(this.live_preview_cursor_samples);
                            if let Some(chunk) = chunk.as_ref().filter(|chunk| chunk.silent) {
                                this.live_preview_cursor_samples = chunk.end_sample;
                                None
                            } else if chunk.is_some() {
                                this.live_preview_in_flight = true;
                                this.live_preview_completion = Some(Arc::new((Mutex::new(None), Condvar::new())));
                                chunk.map(|chunk| {
                                let (profile_id, target_id, steering) = this
                                    .live_recording_format
                                    .clone()
                                    .expect("active live recording has frozen formatting");
                                (
                                    chunk,
                                    profile_id,
                                    target_id,
                                    steering,
                                    this.workspace.live_preview_draft(),
                                    this.live_preview_revision.saturating_add(1),
                                )
                                })
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        if capped {
                            this.stop_live_recording(cx);
                            return (false, None);
                        }
                        cx.notify();
                        (true, preview)
                    })
                    .unwrap_or((false, None));

                if let Some((chunk, profile_id, target_id, steering, prior_draft, revision)) = step.1 {
                    let preview_client = client.clone();
                    let preview_weak = weak.clone();
                    let completion = weak
                        .update(cx, |this, _| this.live_preview_completion.clone())
                        .ok()
                        .flatten();
                    cx.spawn(async move |cx| {
                        let started = Instant::now();
                        let res = cx
                            .background_executor()
                            .spawn(async move {
                                preview_client.preview_audio(
                                    "preview.wav",
                                    "audio/wav",
                                    &chunk.preview_wav,
                                    &profile_id,
                                    &target_id,
                                    &steering,
                                    &prior_draft,
                                    revision,
                                )
                            })
                            .await;
                        if let Some(completion) = completion {
                            let (done, wake) = &*completion;
                            if let Ok(mut completed) = done.lock() {
                                *completed = Some((res.clone(), chunk.end_sample));
                                wake.notify_all();
                            }
                        }
                        let _ = preview_weak.update(cx, |this, cx| {
                            if this.recording_session_gen != rec_gen
                                || this.remote_session_gen != remote_gen
                            {
                                return;
                            }
                            this.live_preview_in_flight = false;
                            if !this.workspace.is_recording() {
                                return;
                            }
                            match res {
                                Ok(preview) => {
                                    if this.workspace.set_live_preview_result(
                                        &preview.transcript,
                                        &preview.draft,
                                        preview.client_revision,
                                        unix_now_ms(),
                                    ) {
                                        this.live_preview_cursor_samples = chunk.end_sample;
                                        this.live_preview_revision = preview.client_revision;
                                        this.workspace.status_notice = Some((
                                            StatusTone::Success,
                                            format!("Live draft updated in {} ms.", started.elapsed().as_millis()),
                                        ));
                                        this.sync_active_memo_to_inputs(cx);
                                        cx.notify();
                                    }
                                }
                                Err(err) => {
                                    this.workspace.status_notice = Some((
                                        StatusTone::Warning,
                                        format!("Live draft update delayed. {}", err.user_message()),
                                    ));
                                    cx.notify();
                                }
                            }
                        });
                    })
                    .detach();
                }

                if !step.0 {
                    break;
                }
            }
        })
        .detach();
    }

    fn stop_live_recording(&mut self, cx: &mut Context<Self>) {
        self.recording_session_gen = self.recording_session_gen.wrapping_add(1);
        self.live_preview_in_flight = false;

        if let Some(capture) = self.live_mic.take() {
            let preview_completion = self.live_preview_completion.clone();
            let accepted_sample = self.live_preview_cursor_samples;
            let prior_draft = self.workspace.live_preview_draft();
            let accepted_revision = self.live_preview_revision;
            let captured = capture.finish();
            self.live_preview_cursor_samples = 0;
            self.live_preview_revision = 0;
            self.transcript_input
                .update(cx, |ti, cx| ti.set_border_override(None, cx));
            let recording_memo_id = self.workspace.active_memo_id.clone();
            let (selected_profile_id, selected_target_id, selected_steering) = self
                .live_recording_format
                .take()
                .expect("active live recording has frozen formatting");
            let prior_and_preview = self.workspace.finish_remote_recording_capture();

            let (wav_bytes, duration_ms) = match captured {
                Ok(pair) => pair,
                Err(err) => {
                    if let Some((prior, _preview)) = prior_and_preview {
                        self.workspace
                            .restore_memo_transcript(&recording_memo_id, prior, unix_now_ms());
                    }
                    self.workspace.status_notice =
                        Some((StatusTone::Info, err.user_message().to_string()));
                    self.sync_active_memo_to_inputs(cx);
                    cx.notify();
                    return;
                }
            };
            let Some((client, remote_gen)) = self.active_remote_client() else {
                if let Some((prior, _preview)) = prior_and_preview {
                    self.workspace
                        .restore_memo_transcript(&recording_memo_id, prior, unix_now_ms());
                }
                self.sync_active_memo_to_inputs(cx);
                cx.notify();
                return;
            };

            self.workspace.audio_upload_in_flight = true;
            self.workspace.status_notice = Some((
                StatusTone::Info,
                "Transcribing recording on Anvil Scribe\u{2026}".to_string(),
            ));
            cx.notify();

            let (prior_for_restore, preview_text) = prior_and_preview.unwrap_or_default();
            let profile_for_request = selected_profile_id.clone();
            let target_for_request = selected_target_id.clone();
            let steering_for_request = selected_steering.clone();
            let draft_for_request = prior_draft.clone();
            cx.spawn(async move |weak, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let accepted_in_flight = preview_completion.and_then(|completion| {
                            let (done, wake) = &*completion;
                            let Ok(done) = done.lock() else { return None; };
                            let Ok((done, _)) = wake.wait_timeout_while(
                                done,
                                // Match the bounded preview client timeout. Stopping must not
                                // discard an otherwise valid slow live rewrite.
                                Duration::from_secs(60),
                                |done| done.is_none(),
                            ) else { return None; };
                            done.clone()
                        });
                        let (tail_cursor, prior_draft, accepted_revision) = match accepted_in_flight {
                            Some((Ok(preview), end_sample)) if preview.client_revision == accepted_revision.saturating_add(1) => (end_sample, preview.draft, preview.client_revision),
                            _ => (accepted_sample, draft_for_request.clone(), accepted_revision),
                        };
                        let final_chunk = preview_chunk_from_pcm16_wav(&wav_bytes, tail_cursor);
                        let final_preview = match final_chunk.filter(|chunk| !chunk.silent) {
                            Some(chunk) => {
                                let preview = client.preview_audio(
                                    "final-preview.wav", "audio/wav", &chunk.preview_wav,
                                    &profile_for_request, &target_for_request, &steering_for_request,
                                    &prior_draft, accepted_revision.saturating_add(1),
                                );
                                preview.map(|preview| (preview.draft, preview.client_revision))
                            }
                            None => Ok((prior_draft.clone(), accepted_revision)),
                        };
                        let (draft, draft_revision, tail_error) = match final_preview {
                            Ok((draft, revision)) => (draft, revision, None),
                            Err(error) => (prior_draft, accepted_revision, Some(error)),
                        };
                        let memo = match client.upload_audio_memo(
                            "recording.wav",
                            "audio/wav",
                            &wav_bytes,
                            duration_ms,
                            MemoOrigin::DesktopMic,
                        ) {
                            Ok(memo) => memo,
                            Err(ScribeError::StoredMemo(memo_id)) => client.get_memo(&memo_id)?,
                            Err(error) => return Err(error),
                        };
                        let live_draft_key = (tail_error.is_none()
                            && !draft.trim().is_empty()
                            && draft_revision > 0)
                            .then(|| uuid::Uuid::new_v4().to_string());
                        let save_result = if let Some(idempotency_key) = live_draft_key.as_deref() {
                            // The service may commit before its response reaches us. Retry the
                            // exact request under one retained idempotency key, then refetch the
                            // memo before calling its outcome unknown.
                            let save_once = || client.save_live_draft(
                                &memo.id,
                                &profile_for_request,
                                &target_for_request,
                                &steering_for_request,
                                &draft,
                                memo.revision,
                                draft_revision,
                                idempotency_key,
                            );
                            match save_once() {
                                Ok(output) => Ok(Some(output)),
                                Err(ScribeError::UnknownOutcome | ScribeError::TimedOut) => {
                                    match save_once() {
                                        Ok(output) => Ok(Some(output)),
                                        Err(ScribeError::UnknownOutcome | ScribeError::TimedOut) => {
                                            let recovered = client.get_memo(&memo.id).ok().and_then(|fresh| {
                                                fresh.outputs.into_iter().rev().find(|output| {
                                                    output.idempotency_key == idempotency_key
                                                })
                                            });
                                            recovered.map(Some).ok_or(ScribeError::UnknownOutcome)
                                        }
                                        Err(error) => Err(error),
                                    }
                                }
                                Err(error) => Err(error),
                            }
                        } else {
                            Ok(None)
                        };
                        Ok::<_, ScribeError>((memo, save_result, tail_error, live_draft_key, draft, draft_revision))
                    })
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    if this.remote_session_gen != remote_gen {
                        return;
                    }
                    this.workspace.audio_upload_in_flight = false;
                    match res {
                        Ok((remote_memo, saved_draft, tail_error, live_draft_key, draft, draft_revision)) => {
                            let raw_transcript_unavailable = remote_memo.raw_transcript.is_none();
                            let remote_id = remote_memo.id.clone();
                            let remote_revision = remote_memo.revision;
                            this.workspace.complete_remote_recording_memo(
                                &recording_memo_id,
                                prior_for_restore,
                                remote_memo.into_memo_record(),
                                "Recording transcribed by Anvil Scribe. Review or rewrite when ready."
                                    .to_string(),
                                unix_now_ms(),
                            );
                            let completed_memo_is_active = this.workspace.active_memo_id == remote_id;
                            if completed_memo_is_active {
                                this.workspace.select_profile(&selected_profile_id, unix_now_ms());
                                this.workspace.select_compose_target(&selected_target_id);
                                this.workspace.update_steering(selected_steering.clone(), unix_now_ms());
                            }
                            if let Ok(Some(output)) = saved_draft.as_ref() {
                                let profile_label = this.workspace.find_profile(&selected_profile_id)
                                    .map(|profile| profile.label)
                                    .unwrap_or_else(|| "Live draft".to_string());
                                let target = this.workspace.find_target(&selected_target_id);
                                let (target_label, target_model) = target
                                    .map(|target| (target.label, target.model))
                                    .unwrap_or_else(|| {
                                        (
                                            format!("Unavailable ({selected_target_id})"),
                                            "unavailable".to_string(),
                                        )
                                    });
                                let completed_memo = this.workspace.memos.iter()
                                    .find(|memo| memo.id == remote_id)
                                    .expect("completed memo was just upserted");
                                let source_revision = completed_memo.source_revision;
                                let steering_revision = completed_memo.steering_revision;
                                this.workspace.record_remote_output(
                                    None,
                                    &remote_id,
                                    output.clone().into_memo_output(
                                        &selected_profile_id,
                                        &profile_label,
                                        &selected_target_id,
                                        &target_label,
                                        &target_model,
                                        source_revision,
                                        steering_revision,
                                        true,
                                    ),
                                    Some(remote_id.clone()),
                                    Some(remote_revision),
                                    unix_now_ms(),
                                );
                                this.workspace.status_notice = Some((
                                    if raw_transcript_unavailable { StatusTone::Warning } else { StatusTone::Success },
                                    if raw_transcript_unavailable {
                                        "Recording and live draft saved; raw transcript is unavailable.".to_string()
                                    } else { "Recording saved with its live draft.".to_string() },
                                ));
                            } else if let Some(error) = tail_error {
                                this.workspace.status_notice = Some((
                                    StatusTone::Warning,
                                    format!(
                                        "Recording saved. The final spoken phrase was not added to the live draft. {}",
                                        error.user_message(),
                                    ),
                                ));
                            } else if let Err(error) = saved_draft {
                                if matches!(error, ScribeError::UnknownOutcome)
                                    && let Some(idempotency_key) = live_draft_key
                                {
                                    let target = this.workspace.find_target(&selected_target_id)
                                        .unwrap_or_else(|| this.workspace.default_target());
                                    this.workspace.mark_job_unresolved(
                                        None,
                                        UnresolvedJob {
                                            memo_id: remote_id.clone(),
                                            remote_memo_id: remote_id.clone(),
                                            idempotency_key,
                                            profile_id: selected_profile_id.clone(),
                                            profile_label: this.workspace.find_profile(&selected_profile_id)
                                                .map(|profile| profile.label)
                                                .unwrap_or_else(|| "Live draft".to_string()),
                                            target_id: selected_target_id.clone(),
                                            target_label: target.label,
                                            target_model: target.model,
                                            steering: selected_steering.clone(),
                                            source_revision: remote_revision,
                                            steering_revision: draft_revision,
                                            live_draft_request: Some(LiveDraftCommit {
                                                draft: draft.clone(),
                                                expected_memo_revision: remote_revision,
                                                client_revision: draft_revision,
                                            }),
                                        },
                                    );
                                }
                                let description = if matches!(error, ScribeError::UnknownOutcome) {
                                    "Recording saved. Live-draft outcome is unknown; Sync the memo before retrying."
                                } else {
                                    "Recording saved. The live draft was not stored."
                                };
                                this.workspace.status_notice = Some((
                                    StatusTone::Warning,
                                    format!("{description} {}", error.user_message()),
                                ));
                            }
                            this.sync_active_memo_to_inputs(cx);
                        }
                        Err(err) => {
                            // Always preserve an existing memo's original transcript on failure;
                            // if started from a blank memo, keep any live preview text or restore blank.
                            if !prior_for_restore.trim().is_empty()
                                || preview_text.trim().is_empty()
                            {
                                this.workspace.restore_memo_transcript(
                                    &recording_memo_id,
                                    prior_for_restore,
                                    unix_now_ms(),
                                );
                            }
                            this.workspace.status_notice =
                                Some((StatusTone::Warning, err.user_message().to_string()));
                            this.sync_active_memo_to_inputs(cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        if self.workspace.stop_recording(unix_now_ms()) {
            self.transcript_input
                .update(cx, |ti, cx| ti.set_border_override(None, cx));
            self.sync_active_memo_to_inputs(cx);
            cx.notify();
        }
    }

    fn cancel_live_recording(&mut self, cx: &mut Context<Self>) {
        self.recording_session_gen = self.recording_session_gen.wrapping_add(1);
        self.live_preview_in_flight = false;
        self.live_preview_cursor_samples = 0;
        self.live_preview_revision = 0;
        if let Some(capture) = self.live_mic.take() {
            capture.cancel();
        }
        self.live_recording_format = None;
        if self.workspace.cancel_recording(unix_now_ms()) {
            self.transcript_input
                .update(cx, |ti, cx| ti.set_border_override(None, cx));
            self.sync_active_memo_to_inputs(cx);
            cx.notify();
        }
    }

    fn trigger_audio_import(&mut self, cx: &mut Context<Self>) {
        self.open_menu = OpenMenu::None;
        if self.workspace.workspace_locked() {
            return;
        }
        let Some((_client, session_gen)) = self.active_remote_client() else {
            // Offline mode keeps the synthetic sample WAV workflow unchanged.
            self.workspace.load_sample_audio(unix_now_ms());
            cx.notify();
            return;
        };

        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose WAV or Ogg audio".into()),
        });
        cx.spawn(async move |weak, cx| {
            let chosen = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = chosen else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                if this.remote_session_gen != session_gen
                    || this.active_remote_client().is_none()
                    || this.workspace.workspace_locked()
                {
                    return;
                }
                if this.workspace.needs_first_send_confirmation() {
                    let label = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("selected audio")
                        .to_string();
                    this.pending_send_confirm =
                        Some(PendingSendRequest::ImportAudioFile { path, label });
                    cx.notify();
                    return;
                }
                this.dispatch_audio_file_import(path, cx);
            });
        })
        .detach();
    }

    fn dispatch_audio_file_import(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some((client, session_gen)) = self.active_remote_client() else {
            return;
        };
        if self.workspace.workspace_locked() {
            return;
        }

        self.workspace.audio_upload_in_flight = true;
        self.workspace.status_notice = Some((
            StatusTone::Info,
            "Uploading and transcribing audio file\u{2026}".to_string(),
        ));
        cx.notify();

        enum ImportErr {
            Audio(AudioError),
            Http(ScribeError),
        }

        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let payload = inspect_audio_file(&path).map_err(ImportErr::Audio)?;
                    let filename = payload.filename.clone();
                    let remote_memo = client
                        .upload_audio_memo(
                            &payload.filename,
                            payload.content_type,
                            &payload.bytes,
                            payload.duration_ms,
                            MemoOrigin::DesktopImport,
                        )
                        .map_err(ImportErr::Http)?;
                    Ok::<_, ImportErr>((filename, remote_memo))
                })
                .await;

            let _ = weak.update(cx, |this, cx| {
                if this.remote_session_gen != session_gen {
                    return;
                }
                this.workspace.audio_upload_in_flight = false;
                match res {
                    Ok((filename, remote_memo)) => {
                        this.workspace.upsert_remote_memo_and_select(
                            remote_memo.into_memo_record(),
                            format!("Transcribed {filename}. Review or rewrite when ready."),
                        );
                        this.sync_active_memo_to_inputs(cx);
                    }
                    Err(err) => {
                        let msg = match err {
                            ImportErr::Audio(e) => e.user_message(),
                            ImportErr::Http(e) => e.user_message(),
                        };
                        this.workspace.status_notice =
                            Some((StatusTone::Warning, msg.to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // OS Keychain credential panel helpers

    fn clear_keychain_secret_input(&mut self, cx: &mut Context<Self>) {
        self.keychain_secret_input
            .update(cx, |ti, cx| ti.set_text(String::new(), cx));
    }

    fn open_keychain_panel(&mut self, prefill_ref: String, cx: &mut Context<Self>) {
        let initial = if prefill_ref.trim().is_empty() {
            "keychain:scribe-token".to_string()
        } else {
            prefill_ref.trim().to_string()
        };
        self.keychain_ref_input
            .update(cx, |ti, cx| ti.set_text(initial, cx));
        self.clear_keychain_secret_input(cx);
        self.keychain_feedback = None;
        self.keychain_panel_open = true;
        cx.notify();
    }

    fn close_keychain_panel(&mut self, cx: &mut Context<Self>) {
        self.clear_keychain_secret_input(cx);
        self.keychain_feedback = None;
        self.keychain_panel_open = false;
        cx.notify();
    }

    fn save_keychain_secret(&mut self, cx: &mut Context<Self>) {
        let raw_ref = self.keychain_ref_input.read(cx).text().trim().to_string();

        let valid_ref = match validate_credential_ref(&raw_ref) {
            Ok(v) if !v.is_empty() => v,
            Ok(_) => {
                self.clear_keychain_secret_input(cx);
                self.keychain_feedback = Some((
                    StatusTone::Warning,
                    "Enter a credential reference label (e.g. keychain:scribe-token).".to_string(),
                ));
                cx.notify();
                return;
            }
            Err(msg) => {
                self.clear_keychain_secret_input(cx);
                self.keychain_feedback = Some((StatusTone::Warning, msg.to_string()));
                cx.notify();
                return;
            }
        };

        let secret = self.keychain_secret_input.read(cx).text().to_string();
        // Clear & zero secret buffer immediately so it never lingers in UI memory.
        self.clear_keychain_secret_input(cx);

        let ref_for_task = valid_ref.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let out = keychain::store_secret(&ref_for_task, &secret);
                    let mut bytes = secret.into_bytes();
                    bytes.fill(0);
                    out
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if !this.keychain_panel_open {
                    return;
                }
                match res {
                    Ok(()) => {
                        if this.settings_section == SettingsSection::General
                            && this.server_auth_ref_input.read(cx).text().trim().is_empty()
                        {
                            this.server_auth_ref_input
                                .update(cx, |ti, cx| ti.set_text(valid_ref.clone(), cx));
                            let _ = this.workspace.set_server_auth_ref(&valid_ref);
                            this.persist_settings();
                        }
                        this.keychain_feedback = Some((
                            StatusTone::Success,
                            format!("Saved secret to OS Keychain under {valid_ref}."),
                        ));
                    }
                    Err(err) => {
                        this.keychain_feedback =
                            Some((StatusTone::Warning, err.user_message().to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_keychain_secret(&mut self, cx: &mut Context<Self>) {
        let raw_ref = self.keychain_ref_input.read(cx).text().trim().to_string();
        self.clear_keychain_secret_input(cx);

        let valid_ref = match validate_credential_ref(&raw_ref) {
            Ok(v) if !v.is_empty() => v,
            Ok(_) => {
                self.keychain_feedback = Some((
                    StatusTone::Warning,
                    "Enter the credential reference label to clear.".to_string(),
                ));
                cx.notify();
                return;
            }
            Err(msg) => {
                self.keychain_feedback = Some((StatusTone::Warning, msg.to_string()));
                cx.notify();
                return;
            }
        };

        let ref_for_task = valid_ref.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { keychain::delete_secret(&ref_for_task) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if !this.keychain_panel_open {
                    return;
                }
                match res {
                    Ok(()) => {
                        this.keychain_feedback = Some((
                            StatusTone::Info,
                            format!("Cleared OS Keychain entry for {valid_ref}."),
                        ));
                    }
                    Err(err) => {
                        this.keychain_feedback =
                            Some((StatusTone::Warning, err.user_message().to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Rewrite, copy flash & native share

    fn flash_copied(&mut self, key: impl Into<String>, cx: &mut Context<Self>) {
        let key = key.into();
        let flash_gen = self.copied_flash_gen.wrapping_add(1);
        self.copied_flash_gen = flash_gen;
        self.copied_flash_key = Some(key);
        cx.notify();

        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.copied_flash_gen == flash_gen {
                    this.copied_flash_key = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn is_copied_flash(&self, key: &str) -> bool {
        self.copied_flash_key.as_deref() == Some(key)
    }

    // -----------------------------------------------------------------------
    // Remote Anvil Scribe v3 connection, sync, rewrite, reconciliation & CRUD

    /// Returns the active remote client and current session generation ONLY when connected.
    fn active_remote_client(&self) -> Option<(ScribeClient, u64)> {
        if !self.workspace.is_remote_connected() {
            return None;
        }
        self.remote_client
            .clone()
            .map(|client| (client, self.remote_session_gen))
    }

    fn connect_or_sync_remote(&mut self, cx: &mut Context<Self>) {
        if self.workspace.workspace_locked() {
            return;
        }
        let session_gen = self.remote_session_gen.wrapping_add(1);
        self.remote_session_gen = session_gen;
        self.pending_send_confirm = None;
        self.reconciling_memo_id = None;

        let raw_url = self.server_url_input.read(cx).text().trim().to_string();
        let validated_url = match validate_server_url(&raw_url) {
            Ok(u) => u,
            Err(err) => {
                self.remote_client = None;
                self.workspace
                    .set_connection_error(err.user_message().to_string());
                cx.notify();
                return;
            }
        };

        let raw_auth_ref = self.server_auth_ref_input.read(cx).text().trim().to_string();
        let auth_ref = match self.workspace.set_server_auth_ref(&raw_auth_ref) {
            Ok(valid) => valid,
            Err(msg) => {
                self.remote_client = None;
                self.workspace.set_connection_error(msg.to_string());
                cx.notify();
                return;
            }
        };

        let normalized_url = validated_url.as_str().to_string();
        self.workspace.set_connection_connecting(normalized_url.clone());
        self.pending_server_url = Some(normalized_url.clone());
        self.persist_settings();
        self.draft_conn_mode = ConnectionMode::Scribe;
        cx.notify();

        enum ConnectErr {
            Message(&'static str),
            Http(ScribeError),
        }

        let url_for_task = normalized_url.clone();
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let bearer = if auth_ref.is_empty() {
                        None
                    } else {
                        match keychain::load_secret(&auth_ref) {
                            Ok(Some(token)) => Some(token),
                            Ok(None) => {
                                return Err(ConnectErr::Message(
                                    "No secret stored in Keychain for that reference. Save it via Keychain or clear Auth key reference.",
                                ));
                            }
                            Err(err) => return Err(ConnectErr::Message(err.user_message())),
                        }
                    };
                    let client = ScribeClient::new(&url_for_task, None)
                        .map_err(ConnectErr::Http)?
                        .with_bearer_token(bearer);
                    // Path-mounted reverse proxies exposing only `/v1/memos` may return 404
                    // on `/healthz`; fall through to `list_targets()` as the API probe.
                    match client.healthz() {
                        Ok(()) | Err(ScribeError::NotFound) => {}
                        Err(err) => return Err(ConnectErr::Http(err)),
                    }
                    let targets = client.list_targets().map_err(ConnectErr::Http)?;
                    let profiles = client.list_profiles().map_err(ConnectErr::Http)?;
                    let memo_page = client.list_memos(50, None).map_err(ConnectErr::Http)?;
                    Ok::<_, ConnectErr>((client, targets, profiles, memo_page))
                })
                .await;

            let _ = weak.update(cx, |this, cx| {
                if this.remote_session_gen != session_gen {
                    return;
                }
                if this.workspace.workspace_locked() {
                    this.remote_client = None;
                    this.workspace.set_connection_error(
                        "Sync skipped while recording or rewriting; retry when idle.".to_string(),
                    );
                    cx.notify();
                    return;
                }
                match result {
                    Ok((client, remote_targets, remote_profiles, memo_page)) => {
                        let targets = remote_targets
                            .into_iter()
                            .map(|t| t.into_model_target())
                            .collect();
                        let profiles = remote_profiles
                            .into_iter()
                            .map(|p| p.into_scribe_profile())
                            .collect();
                        let memos = memo_page
                            .memos
                            .into_iter()
                            .map(|m| m.into_memo_record())
                            .collect();
                        this.remote_client = Some(client);
                        this.pending_send_confirm = None;
                        this.workspace.apply_remote_sync(
                            normalized_url,
                            targets,
                            profiles,
                            memos,
                            unix_now_ms(),
                        );
                        this.pending_server_url = None;
                        this.persist_settings();
                        this.sync_active_memo_to_inputs(cx);
                    }
                    Err(err) => {
                        let msg = match err {
                            ConnectErr::Message(m) => m,
                            ConnectErr::Http(e) => e.user_message(),
                        };
                        this.remote_client = None;
                        this.workspace.set_connection_error(msg.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn disconnect_remote(&mut self, cx: &mut Context<Self>) {
        self.remote_session_gen = self.remote_session_gen.wrapping_add(1);
        self.recording_session_gen = self.recording_session_gen.wrapping_add(1);
        self.live_preview_in_flight = false;
        if let Some(capture) = self.live_mic.take() {
            capture.cancel();
            let _ = self.workspace.cancel_recording(unix_now_ms());
            self.transcript_input
                .update(cx, |ti, cx| ti.set_border_override(None, cx));
            self.sync_active_memo_to_inputs(cx);
        }
        self.clear_keychain_secret_input(cx);
        self.remote_client = None;
        self.pending_send_confirm = None;
        self.reconciling_memo_id = None;
        self.draft_conn_mode = ConnectionMode::Offline;
        self.workspace.disconnect_remote();
        cx.notify();
    }

    fn request_rewrite_for_memo(
        &mut self,
        memo_id: String,
        profile_id: String,
        target_id: String,
        steering: String,
        from_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_menu = OpenMenu::None;
        if self.active_remote_client().is_some() {
            if self.workspace.needs_first_send_confirmation() {
                self.pending_send_confirm = Some(PendingSendRequest::Rewrite {
                    memo_id,
                    profile_id,
                    target_id,
                    steering,
                    from_history,
                });
                cx.notify();
                return;
            }
            self.dispatch_remote_rewrite(
                memo_id,
                profile_id,
                target_id,
                steering,
                from_history,
                cx,
            );
        } else if from_history {
            match self.workspace.reencode_memo(
                &memo_id,
                &profile_id,
                &target_id,
                &steering,
                unix_now_ms(),
            ) {
                Ok(out) => {
                    self.history_feedback = Some((
                        memo_id,
                        StatusTone::Success,
                        format!("Added {}.", out.tab_label()),
                    ));
                }
                Err(blocker) => {
                    self.history_feedback = Some((
                        memo_id,
                        StatusTone::Warning,
                        blocker.message().to_string(),
                    ));
                }
            }
            cx.notify();
        } else {
            self.trigger_local_fixture_rewrite(window, cx);
        }
    }

    fn confirm_and_send_pending(&mut self, cx: &mut Context<Self>) {
        let Some(req) = self.pending_send_confirm.take() else {
            return;
        };
        self.workspace.confirm_remote_send();
        match req {
            PendingSendRequest::Rewrite {
                memo_id,
                profile_id,
                target_id,
                steering,
                from_history,
            } => {
                self.dispatch_remote_rewrite(
                    memo_id,
                    profile_id,
                    target_id,
                    steering,
                    from_history,
                    cx,
                );
            }
            PendingSendRequest::StartLiveMic => {
                self.begin_remote_live_mic(cx);
            }
            PendingSendRequest::ImportAudioFile { path, .. } => {
                self.dispatch_audio_file_import(path, cx);
            }
        }
    }

    fn dispatch_remote_rewrite(
        &mut self,
        memo_id: String,
        profile_id: String,
        target_id: String,
        steering: String,
        from_history: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((client, session_gen)) = self.active_remote_client() else {
            return;
        };
        let pending = match self.workspace.begin_rewrite_for_memo(
            &memo_id,
            &profile_id,
            &target_id,
            &steering,
        ) {
            Ok(p) => p,
            Err(blocker) => {
                if from_history {
                    self.history_feedback = Some((
                        memo_id,
                        StatusTone::Warning,
                        blocker.message().to_string(),
                    ));
                }
                cx.notify();
                return;
            }
        };

        let Some(memo_snapshot) = self
            .workspace
            .memos
            .iter()
            .find(|m| m.id == memo_id)
            .cloned()
        else {
            return;
        };

        let profile_opt = self.workspace.find_profile(&pending.profile_id);
        let composed_steering =
            compose_rewrite_steering(profile_opt.as_ref(), &pending.user_steering);
        let idempotency_key = uuid::Uuid::new_v4().to_string();
        let origin_str = origin_wire_str(memo_snapshot.origin);
        let existing_remote_id = memo_snapshot.remote_id.clone();
        let existing_remote_rev = memo_snapshot.remote_revision;

        let job_id = pending.job_id.clone();
        let prof_id_for_out = pending.profile_id.clone();
        let prof_label_for_out = pending.profile_label.clone();
        let target_id_for_out = pending.target_id.clone();
        let target_label_for_out = pending.target_label.clone();
        let target_model_for_out = pending.target_model.clone();
        let source_rev = pending.source_revision;
        let steering_rev = pending.steering_revision;
        let transcript_payload = pending.transcript.clone();
        let idem_for_task = idempotency_key.clone();

        cx.notify();

        enum StepErr {
            /// Failed before `POST /process` was ever sent (no `idempotency_key` dispatched).
            PreProcess(Option<(String, u64)>, ScribeError),
            /// Failed during `POST /process` after the memo was synced and `idempotency_key` sent.
            Process(String, u64, ScribeError),
        }

        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    // Step 1: ensure memo exists on server and transcript is synced.
                    let (rid, rev) = match existing_remote_id {
                        None => {
                            let created = client
                                .create_text_memo(&transcript_payload, origin_str)
                                .map_err(|e| StepErr::PreProcess(None, e))?;
                            (created.id, created.revision.max(1))
                        }
                        Some(rid) => {
                            let updated = client
                                .update_transcript(&rid, &transcript_payload, existing_remote_rev)
                                .map_err(|e| {
                                    StepErr::PreProcess(Some((rid.clone(), existing_remote_rev)), e)
                                })?;
                            (rid, updated.revision.max(existing_remote_rev))
                        }
                    };

                    // Step 2: dispatch `/process` with fresh `Idempotency-Key`.
                    let out = client
                        .process_memo(
                            &rid,
                            &prof_id_for_out,
                            &target_id_for_out,
                            &composed_steering,
                            rev,
                            &idem_for_task,
                        )
                        .map_err(|e| StepErr::Process(rid.clone(), rev, e))?;

                    Ok::<_, StepErr>((rid, rev, out))
                })
                .await;

            let _ = weak.update(cx, |this, cx| {
                // Strict async completion guard: ignore stale/cancelled/disconnected tasks.
                let still_matching = this.remote_session_gen == session_gen
                    && this
                        .workspace
                        .pending_rewrite
                        .as_ref()
                        .is_some_and(|p| p.job_id == job_id);
                if !still_matching {
                    return;
                }

                match res {
                    Ok((rid, rev, remote_out)) => {
                        let memo_out = remote_out.into_memo_output(
                            &pending.profile_id,
                            &prof_label_for_out,
                            &pending.target_id,
                            &target_label_for_out,
                            &target_model_for_out,
                            source_rev,
                            steering_rev,
                            true,
                        );
                        let label = memo_out.tab_label();
                        this.workspace.record_remote_output(
                            Some(&job_id),
                            &memo_id,
                            memo_out,
                            Some(rid),
                            Some(rev),
                            unix_now_ms(),
                        );
                        if from_history {
                            this.history_feedback = Some((
                                memo_id.clone(),
                                StatusTone::Success,
                                format!("Added {label}."),
                            ));
                        }
                    }
                    Err(StepErr::Process(
                        rid,
                        rev,
                        ScribeError::UnknownOutcome | ScribeError::TimedOut,
                    )) => {
                        this.workspace
                            .apply_remote_memo_sync(&memo_id, rid.clone(), rev);
                        this.workspace.mark_job_unresolved(
                            Some(&job_id),
                            UnresolvedJob {
                                memo_id: memo_id.clone(),
                                remote_memo_id: rid,
                                idempotency_key,
                                profile_id: pending.profile_id,
                                profile_label: prof_label_for_out,
                                target_id: pending.target_id,
                                target_label: target_label_for_out,
                                target_model: target_model_for_out,
                                steering: pending.user_steering,
                                source_revision: source_rev,
                                steering_revision: steering_rev,
                                live_draft_request: None,
                            },
                        );
                        if from_history {
                            this.history_feedback = Some((
                                memo_id.clone(),
                                StatusTone::Warning,
                                ScribeError::UnknownOutcome.user_message().to_string(),
                            ));
                        }
                    }
                    Err(StepErr::Process(rid, rev, err)) => {
                        this.workspace.apply_remote_memo_sync(&memo_id, rid, rev);
                        let msg = err.user_message().to_string();
                        this.workspace.fail_pending_rewrite(
                            &job_id,
                            StatusTone::Warning,
                            msg.clone(),
                        );
                        if from_history {
                            this.history_feedback =
                                Some((memo_id.clone(), StatusTone::Warning, msg));
                        }
                    }
                    Err(StepErr::PreProcess(maybe_sync, err)) => {
                        if let Some((rid, rev)) = maybe_sync {
                            this.workspace.apply_remote_memo_sync(&memo_id, rid, rev);
                        }
                        let msg = err.user_message().to_string();
                        this.workspace.fail_pending_rewrite(
                            &job_id,
                            StatusTone::Warning,
                            msg.clone(),
                        );
                        if from_history {
                            this.history_feedback =
                                Some((memo_id.clone(), StatusTone::Warning, msg));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reconcile_unresolved_job(&mut self, memo_id: String, cx: &mut Context<Self>) {
        if self.reconciling_memo_id.as_deref() == Some(memo_id.as_str()) {
            return;
        }
        let Some((client, session_gen)) = self.active_remote_client() else {
            return;
        };
        let Some(job) = self.workspace.unresolved_job_for(&memo_id).cloned() else {
            return;
        };
        self.reconciling_memo_id = Some(memo_id.clone());
        cx.notify();

        if let Some(live) = job.live_draft_request.clone() {
            let retry_job = job.clone();
            cx.spawn(async move |weak, cx| {
                let request_job = retry_job.clone();
                let result = cx.background_executor().spawn(async move {
                    let fresh = client.get_memo(&request_job.remote_memo_id)?;
                    if let Some(output) = fresh.outputs.into_iter().find(|output| output.idempotency_key == request_job.idempotency_key) {
                        return Ok::<_, ScribeError>(output);
                    }
                    client.save_live_draft(&request_job.remote_memo_id, &request_job.profile_id,
                        &request_job.target_id, &request_job.steering, &live.draft,
                        live.expected_memo_revision, live.client_revision, &request_job.idempotency_key)
                }).await;
                let _ = weak.update(cx, |this, cx| {
                    if this.remote_session_gen != session_gen { return; }
                    this.reconciling_memo_id = None;
                    match result {
                        Ok(output) => {
                            let out = output.into_memo_output(&retry_job.profile_id, &retry_job.profile_label,
                                &retry_job.target_id, &retry_job.target_label, &retry_job.target_model,
                                retry_job.source_revision, retry_job.steering_revision, true);
                            this.workspace.record_remote_output(None, &memo_id, out,
                                Some(retry_job.remote_memo_id.clone()), None, unix_now_ms());
                            this.workspace.clear_unresolved_job(&memo_id);
                            this.workspace.status_notice = Some((StatusTone::Success, "Reconciled and saved live draft.".to_string()));
                        }
                        Err(error) => this.workspace.status_notice = Some((StatusTone::Warning, error.user_message().to_string())),
                    }
                    cx.notify();
                });
            }).detach();
            return;
        }

        let job_for_task = job.clone();
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let status = client.reconcile_job(
                        &job_for_task.remote_memo_id,
                        &job_for_task.idempotency_key,
                    )?;
                    let resolved_out = match &status {
                        RemoteJobStatus::Succeeded { output_id, output } => {
                            if let Some(o) = output.clone() {
                                Some(o)
                            } else {
                                let memo = client.get_memo(&job_for_task.remote_memo_id)?;
                                memo.outputs
                                    .into_iter()
                                    .find(|o| &o.id == output_id)
                            }
                        }
                        _ => None,
                    };
                    Ok::<_, ScribeError>((status, resolved_out))
                })
                .await;

            let _ = weak.update(cx, |this, cx| {
                if this.remote_session_gen != session_gen
                    || this.reconciling_memo_id.as_deref() != Some(memo_id.as_str())
                {
                    return;
                }
                this.reconciling_memo_id = None;
                match result {
                    Ok((RemoteJobStatus::Succeeded { .. }, Some(remote_out))) => {
                        let out = remote_out.into_memo_output(
                            &job.profile_id,
                            &job.profile_label,
                            &job.target_id,
                            &job.target_label,
                            &job.target_model,
                            job.source_revision,
                            job.steering_revision,
                            true,
                        );
                        let tab_lbl = out.tab_label();
                        // Pass `None` for expected_job_id so reconcile never clears an unrelated pending_rewrite.
                        this.workspace.record_remote_output(
                            None,
                            &memo_id,
                            out,
                            Some(job.remote_memo_id.clone()),
                            None,
                            unix_now_ms(),
                        );
                        let msg = format!("Reconciled: recovered {tab_lbl} from server.");
                        this.workspace.status_notice = Some((StatusTone::Success, msg.clone()));
                        this.history_feedback = Some((memo_id.clone(), StatusTone::Success, msg));
                    }
                    Ok((RemoteJobStatus::Succeeded { .. }, None)) => {
                        this.workspace.clear_unresolved_job(&memo_id);
                        let msg = "Reconciled: server reported completion. Sync now to refresh."
                            .to_string();
                        this.workspace.status_notice = Some((StatusTone::Info, msg.clone()));
                        this.history_feedback = Some((memo_id.clone(), StatusTone::Info, msg));
                    }
                    Ok((RemoteJobStatus::Pending, _)) => {
                        let msg =
                            "Job is still running on the server. Try Reconcile again in a moment."
                                .to_string();
                        this.workspace.status_notice = Some((StatusTone::Info, msg.clone()));
                        this.history_feedback = Some((memo_id.clone(), StatusTone::Info, msg));
                    }
                    Ok((RemoteJobStatus::Failed { .. } | RemoteJobStatus::NotFound, _)) => {
                        this.workspace.clear_unresolved_job(&memo_id);
                        let msg =
                            "Reconciled: no output was committed. You can rewrite when ready."
                                .to_string();
                        this.workspace.status_notice = Some((StatusTone::Success, msg.clone()));
                        this.history_feedback = Some((memo_id.clone(), StatusTone::Success, msg));
                    }
                    Err(err) => {
                        let msg = err.user_message().to_string();
                        this.workspace.status_notice = Some((StatusTone::Warning, msg.clone()));
                        this.history_feedback = Some((memo_id.clone(), StatusTone::Warning, msg));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_memo_with_sync(&mut self, memo_id: &str, cx: &mut Context<Self>) {
        let remote_id = self
            .workspace
            .memos
            .iter()
            .find(|m| m.id == memo_id)
            .and_then(|m| m.remote_id.clone());
        let active_client = self.active_remote_client();
        self.pending_send_confirm = None;
        self.expanded_history_memos.remove(memo_id);
        self.workspace.clear_unresolved_job(memo_id);
        self.workspace.delete_memo(memo_id, unix_now_ms());
        self.sync_active_memo_to_inputs(cx);
        cx.notify();

        if let (Some((client, session_gen)), Some(rid)) = (active_client, remote_id) {
            cx.spawn(async move |weak, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { client.delete_memo(&rid) })
                    .await;
                if let Err(err) = res {
                    let _ = weak.update(cx, |this, cx| {
                        if this.remote_session_gen != session_gen {
                            return;
                        }
                        this.workspace.last_error = Some(err.user_message().to_string());
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    fn delete_output_with_sync(&mut self, memo_id: &str, output_id: &str, cx: &mut Context<Self>) {
        let remote_id = self
            .workspace
            .memos
            .iter()
            .find(|m| m.id == memo_id)
            .and_then(|m| m.remote_id.clone());
        let active_client = self.active_remote_client();
        let out_id = output_id.to_string();
        self.workspace.delete_output(memo_id, output_id);
        self.page_feedback = None;
        cx.notify();

        if let (Some((client, session_gen)), Some(rid)) = (active_client, remote_id) {
            cx.spawn(async move |weak, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { client.delete_output(&rid, &out_id) })
                    .await;
                if let Err(err) = res {
                    let _ = weak.update(cx, |this, cx| {
                        if this.remote_session_gen != session_gen {
                            return;
                        }
                        this.workspace.last_error = Some(err.user_message().to_string());
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    fn set_profile_target_with_sync(
        &mut self,
        profile_id: &str,
        target_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self
            .workspace
            .set_profile_default_target(profile_id, target_id.clone())
            .is_ok()
        {
            self.persist_settings();
            if let Some((client, session_gen)) = self.active_remote_client() {
                let pid = profile_id.to_string();
                cx.spawn(async move |weak, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            client.set_profile_target(&pid, target_id.as_deref())
                        })
                        .await;
                    if let Err(err) = res {
                        let _ = weak.update(cx, |this, cx| {
                            if this.remote_session_gen != session_gen {
                                return;
                            }
                            this.workspace.last_error = Some(err.user_message().to_string());
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn delete_profile_with_sync(&mut self, profile_id: &str, cx: &mut Context<Self>) {
        let Some((client, session_gen)) = self.active_remote_client() else {
            if self.workspace.delete_custom_profile(profile_id).is_ok() {
                self.selected_profile_detail_id = "note".to_string();
                self.persist_settings();
            }
            cx.notify();
            return;
        };
        let profile_id = profile_id.to_string();
        let remote_profile_id = profile_id.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { client.delete_profile(&remote_profile_id) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.remote_session_gen != session_gen {
                    return;
                }
                match res {
                    Ok(()) => {
                        if this.workspace.delete_custom_profile(&profile_id).is_ok() {
                            this.selected_profile_detail_id = "note".to_string();
                            this.persist_settings();
                        }
                    }
                    Err(err) => {
                        this.workspace.last_error = Some(err.user_message().to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn trigger_local_fixture_rewrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_menu = OpenMenu::None;
        let Ok(pending) = self.workspace.begin_rewrite() else {
            cx.notify();
            return;
        };
        let job_id = pending.job_id.clone();
        cx.notify();

        let view = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                Timer::after(Duration::from_millis(160)).await;
                let _ = cx.update(|_window, app| {
                    if let Some(entity) = view.upgrade() {
                        entity.update(app, |this, cx| {
                            this.workspace.complete_rewrite(&job_id, unix_now_ms());
                            cx.notify();
                        });
                    }
                });
            })
            .detach();
    }

    fn trigger_rewrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let memo_id = self.workspace.active_memo_id.clone();
        let profile_id = self.workspace.active_memo().selected_profile_id.clone();
        let target_id = self.workspace.compose_target_id.clone();
        let steering = self.workspace.active_memo().steering.clone();
        self.request_rewrite_for_memo(
            memo_id, profile_id, target_id, steering, false, window, cx,
        );
    }

    fn copy_text_to_clipboard(&self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn handle_share(
        &mut self,
        text: &str,
        event: &ClickEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (StatusTone, String) {
        match share_text(text, event.position(), window) {
            ShareOutcome::Presented => (StatusTone::Info, "Share sheet opened.".to_string()),
            ShareOutcome::FallbackCopy(msg) => {
                self.copy_text_to_clipboard(text.to_string(), cx);
                (StatusTone::Success, msg.to_string())
            }
            ShareOutcome::Unavailable(msg) => (StatusTone::Warning, msg.to_string()),
        }
    }

    fn copy_active_notebook_page(&mut self, cx: &mut Context<Self>) {
        let Some(output) = self.workspace.active_memo().active_output().cloned() else {
            return;
        };
        self.copy_text_to_clipboard(output.text, cx);
        self.page_feedback = Some((
            output.id.clone(),
            StatusTone::Success,
            "Copied to clipboard.".to_string(),
        ));
        self.flash_copied("notebook-page", cx);
    }

    fn on_open_about(&mut self, _: &OpenAbout, _window: &mut Window, cx: &mut Context<Self>) {
        self.open_menu = OpenMenu::None;
        self.close_keychain_panel(cx);
        self.active_tab = WorkspaceTab::Settings;
        self.settings_section = SettingsSection::About;
        cx.notify();
    }

    fn on_open_settings(
        &mut self,
        _: &OpenSettings,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_menu = OpenMenu::None;
        self.active_tab = WorkspaceTab::Settings;
        cx.notify();
    }

    fn on_new_memo_action(
        &mut self,
        _: &NewMemoAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.workspace_locked() {
            return;
        }
        self.open_menu = OpenMenu::None;
        if self.active_tab == WorkspaceTab::Settings {
            self.close_keychain_panel(cx);
        }
        self.active_tab = WorkspaceTab::Compose;
        self.pending_send_confirm = None;
        self.workspace.clear_compose(unix_now_ms());
        self.sync_active_memo_to_inputs(cx);
        self.page_feedback = None;
        self.focus_transcript(window, cx);
        cx.notify();
    }

    fn on_toggle_record_action(
        &mut self,
        _: &ToggleRecordAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_menu = OpenMenu::None;
        if self.workspace.is_recording() {
            self.stop_live_recording(cx);
        } else if !self.workspace.workspace_locked() {
            if self.active_tab == WorkspaceTab::Settings {
                self.close_keychain_panel(cx);
            }
            self.active_tab = WorkspaceTab::Compose;
            self.start_live_recording(cx);
        }
    }

    fn on_import_audio_action(
        &mut self,
        _: &ImportAudioAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.workspace_locked() {
            return;
        }
        if self.active_tab == WorkspaceTab::Settings {
            self.close_keychain_panel(cx);
        }
        self.active_tab = WorkspaceTab::Compose;
        self.trigger_audio_import(cx);
    }

    fn on_rewrite_action(&mut self, _: &RewriteAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab == WorkspaceTab::Compose && self.workspace.rewrite_blocker().is_none() {
            self.trigger_rewrite(window, cx);
        }
    }

    fn on_copy_active_page(
        &mut self,
        _: &CopyActivePage,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab == WorkspaceTab::Compose {
            self.copy_active_notebook_page(cx);
        }
    }

    fn switch_tab(&mut self, tab: WorkspaceTab, cx: &mut Context<Self>) {
        self.open_menu = OpenMenu::None;
        if self.active_tab == WorkspaceTab::Settings && tab != WorkspaceTab::Settings {
            self.close_keychain_panel(cx);
        }
        self.active_tab = tab;
        cx.notify();
    }

    fn on_switch_compose(
        &mut self,
        _: &SwitchCompose,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_tab(WorkspaceTab::Compose, cx);
    }

    fn on_switch_history(
        &mut self,
        _: &SwitchHistory,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_tab(WorkspaceTab::History, cx);
    }

    fn on_switch_profiles(
        &mut self,
        _: &SwitchProfiles,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_tab(WorkspaceTab::Profiles, cx);
    }

    fn on_toggle_theme_action(
        &mut self,
        _: &ToggleThemeAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = match self.theme_mode {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        };
        self.set_theme_mode(next, cx);
    }

    fn on_zoom_in_action(&mut self, _: &ZoomInAction, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_text_scale(self.scale_index.saturating_add(1), window, cx);
    }

    fn on_zoom_out_action(
        &mut self,
        _: &ZoomOutAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_text_scale(self.scale_index.saturating_sub(1), window, cx);
    }

    fn on_zoom_reset_action(
        &mut self,
        _: &ZoomResetAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_text_scale(DEFAULT_SCALE_INDEX, window, cx);
    }

    fn on_dismiss_overlay(
        &mut self,
        _: &DismissOverlay,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_menu != OpenMenu::None {
            self.open_menu = OpenMenu::None;
            cx.notify();
        }
    }

    // -----------------------------------------------------------------------
    // History inline re-encode helpers

    fn history_row_profile_id(&self, memo_id: &str) -> String {
        self.history_reencode_profile
            .get(memo_id)
            .cloned()
            .unwrap_or_else(|| "email".to_string())
    }

    fn history_row_target_id(&self, memo_id: &str) -> String {
        if let Some(tid) = self.history_reencode_target.get(memo_id) {
            if self.workspace.find_target(tid).is_some() {
                return tid.clone();
            }
        }
        let prof_id = self.history_row_profile_id(memo_id);
        self.workspace.effective_target_for_profile(&prof_id).id
    }

    // -----------------------------------------------------------------------
    // Profile Master-Detail form actions

    fn begin_create_profile(&mut self, cx: &mut Context<Self>) {
        self.workspace.clear_error();
        self.open_menu = OpenMenu::None;
        self.editing_profile_id = None;
        self.creating_profile = true;
        self.profile_form_default_target = None;
        self.profile_label_input
            .update(cx, |i, cx| i.set_text("", cx));
        self.profile_desc_input
            .update(cx, |i, cx| i.set_text("", cx));
        self.profile_prompt_input
            .update(cx, |i, cx| i.set_text("", cx));
        cx.notify();
    }

    fn begin_edit_profile(&mut self, profile_id: &str, cx: &mut Context<Self>) {
        let Some(profile) = self.workspace.find_profile(profile_id) else {
            return;
        };
        self.workspace.clear_error();
        self.open_menu = OpenMenu::None;
        self.creating_profile = false;
        self.editing_profile_id = Some(profile.id);
        self.profile_form_default_target = profile.default_target;
        self.profile_label_input
            .update(cx, |i, cx| i.set_text(profile.label, cx));
        self.profile_desc_input
            .update(cx, |i, cx| i.set_text(profile.description, cx));
        self.profile_prompt_input
            .update(cx, |i, cx| i.set_text(profile.prompt, cx));
        cx.notify();
    }

    fn submit_profile_form(&mut self, cx: &mut Context<Self>) {
        let label = self.profile_label_input.read(cx).text().to_string();
        let description = self.profile_desc_input.read(cx).text().to_string();
        let prompt = self.profile_prompt_input.read(cx).text().to_string();
        let default_target = self.profile_form_default_target.clone();

        if self.creating_profile {
            if let Ok(created) = self.workspace.create_custom_profile(ProfileInput {
                id: None,
                label: label.clone(),
                description: description.clone(),
                prompt: prompt.clone(),
                default_target: default_target.clone(),
            }) {
                let local_id = created.id.clone();
                self.creating_profile = false;
                self.selected_profile_detail_id = local_id.clone();
                if let Some((client, session_gen)) = self.active_remote_client() {
                    cx.spawn(async move |weak, cx| {
                        let res = cx
                            .background_executor()
                            .spawn(async move {
                                client.create_profile(
                                    &label,
                                    &description,
                                    &prompt,
                                    default_target.as_deref(),
                                )
                            })
                            .await;
                        let _ = weak.update(cx, |this, cx| {
                            if this.remote_session_gen != session_gen {
                                return;
                            }
                            match res {
                                Ok(remote_prof) => {
                                    this.workspace
                                        .rekey_custom_profile(&local_id, remote_prof.id.clone());
                                    if this.selected_profile_detail_id == local_id {
                                        this.selected_profile_detail_id = remote_prof.id;
                                    }
                                    this.persist_settings();
                                }
                                Err(err) => {
                                    this.workspace.last_error =
                                        Some(err.user_message().to_string());
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
        } else if let Some(edit_id) = self.editing_profile_id.clone() {
            if self
                .workspace
                .update_custom_profile(
                    &edit_id,
                    &label,
                    &description,
                    &prompt,
                    default_target.clone(),
                )
                .is_ok()
            {
                self.editing_profile_id = None;
                self.selected_profile_detail_id = edit_id.clone();
                if let Some((client, session_gen)) = self.active_remote_client() {
                    cx.spawn(async move |weak, cx| {
                        let res = cx
                            .background_executor()
                            .spawn(async move {
                                client.update_profile(
                                    &edit_id,
                                    &label,
                                    &description,
                                    &prompt,
                                    default_target.as_deref(),
                                )
                            })
                            .await;
                        if let Err(err) = res {
                            let _ = weak.update(cx, |this, cx| {
                                if this.remote_session_gen != session_gen {
                                    return;
                                }
                                this.workspace.last_error = Some(err.user_message().to_string());
                                cx.notify();
                            });
                        }
                    })
                    .detach();
                }
            }
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Settings model form actions

    fn begin_add_model(&mut self, cx: &mut Context<Self>) {
        self.workspace.clear_error();
        self.adding_model = true;
        self.model_label_input
            .update(cx, |i, cx| i.set_text("", cx));
        self.model_id_input.update(cx, |i, cx| i.set_text("", cx));
        self.model_endpoint_input
            .update(cx, |i, cx| i.set_text("", cx));
        self.model_cred_ref_input
            .update(cx, |i, cx| i.set_text("", cx));
        self.model_detail_input
            .update(cx, |i, cx| i.set_text("", cx));
        cx.notify();
    }

    fn submit_model_form(&mut self, cx: &mut Context<Self>) {
        let label = self.model_label_input.read(cx).text().to_string();
        let model = self.model_id_input.read(cx).text().to_string();
        let endpoint_url = self.model_endpoint_input.read(cx).text().to_string();
        let detail = self.model_detail_input.read(cx).text().to_string();
        let credential_ref = self.model_cred_ref_input.read(cx).text().to_string();

        let result = self.workspace.add_custom_target(TargetInput {
            label,
            detail,
            model,
            endpoint_url,
            credential_ref,
        });
        if result.is_ok() {
            self.adding_model = false;
            self.model_cred_ref_input
                .update(cx, |i, cx| i.set_text("", cx));
            self.persist_settings();
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Shared UI primitives (Anvil mark, pills, REC badge, icon & label buttons)

    fn render_anvil_mark(&self, t: Theme) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_center()
            .w(rems(1.9))
            .h(rems(1.9))
            .flex_shrink_0()
            .rounded(px(8.0))
            .bg(t.brand_tint)
            .border_1()
            .border_color(t.brand_border)
            .child(icon(Icon::Anvil, 17.0, t.brand_text))
    }

    /// Vivid red `REC · m:ss` badge with pulsing dot + animated 4-bar waveform.
    fn render_recording_badge(&self) -> impl IntoElement {
        let t = self.theme();
        let elapsed = self
            .workspace
            .recording_elapsed_label()
            .unwrap_or_else(|| "0:00".to_string());
        let levels = self.workspace.recording_waveform_levels();
        let bright = self.workspace.recording_pulse_bright();

        let dot_color = if bright { t.bad } else { t.bad.opacity(0.45) };

        div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(t.bad)
            .bg(t.bad_tint)
            .child(div().w(px(7.0)).h(px(7.0)).rounded(px(4.0)).bg(dot_color))
            .child(
                div()
                    .font_family(mono_font_family())
                    .text_size(rems(0.72))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.bad)
                    .whitespace_nowrap()
                    .child(format!("REC \u{00b7} {elapsed}")),
            )
            // Animated 4-bar audio level meter
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(2.0))
                    .h(px(12.0))
                    .children(levels.into_iter().map(|lv| {
                        div()
                            .w(px(2.5))
                            .h(px((lv * 12.0).max(3.0)))
                            .rounded(px(1.5))
                            .bg(t.bad)
                    })),
            )
    }

    fn pill(&self, label: impl Into<SharedString>, tone: PillTone) -> Div {
        let t = self.theme();
        let (bg, border, text) = match tone {
            PillTone::Neutral => (t.raised, t.border, t.muted),
            PillTone::Brand => (t.brand_tint, t.brand_border, t.text),
            PillTone::Warn => (t.raised, t.warn_border, t.warn),
        };
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .px(px(7.0))
            .py(px(2.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(text)
            .font_family(mono_font_family())
            .text_size(rems(0.72))
            .whitespace_nowrap()
            .child(label.into())
    }

    fn icon_button(
        &self,
        id: impl Into<SharedString>,
        glyph: Icon,
        tooltip_text: &'static str,
        kbd: Option<&'static str>,
        kind: ButtonKind,
        active_highlight: bool,
        disabled: bool,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let (bg, hover_bg, border, hover_border, fg) = if disabled {
            (
                t.disabled_bg,
                t.disabled_bg,
                t.border,
                t.border,
                t.disabled_text,
            )
        } else {
            match kind {
                ButtonKind::Primary => (t.brand, t.brand_hover, t.brand, t.brand_hover, t.brand_ink),
                ButtonKind::Danger => (t.bad_tint, t.bad_tint, t.bad, t.bad, t.bad),
                ButtonKind::Subtle => (
                    gpui::transparent_black(),
                    t.raised,
                    if active_highlight { t.brand } else { t.border },
                    t.border_strong,
                    if active_highlight { t.brand_text } else { t.muted },
                ),
                ButtonKind::Default => (
                    t.glass_strong,
                    t.raised,
                    if active_highlight {
                        t.brand
                    } else {
                        t.border_strong
                    },
                    t.link,
                    t.text,
                ),
            }
        };

        let mut btn = div()
            .id(id.into())
            .relative()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap(px(5.0))
            .h(px(28.0))
            .px(if kbd.is_some() { px(9.0) } else { px(7.0) })
            .rounded(px(8.0))
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .child(icon(glyph, 15.0, fg))
            .tooltip(move |_window, cx| {
                cx.new(|_| SimpleTooltip {
                    text: tooltip_text.into(),
                    theme: t,
                })
                .into()
            });

        if let Some(shortcut) = kbd {
            btn = btn.child(
                div()
                    .font_family(mono_font_family())
                    .text_size(rems(0.68))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(shortcut),
            );
        }

        if active_highlight && !disabled {
            btn = btn.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(px(5.0))
                    .right(px(5.0))
                    .h(px(2.0))
                    .rounded(px(2.0))
                    .bg(t.brand),
            );
        }

        if !disabled {
            btn = btn
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).border_color(hover_border))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, event, window, cx| {
                    on_click(this, event, window, cx);
                }));
        }
        btn
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        leading_icon: Option<Icon>,
        kbd: Option<&'static str>,
        kind: ButtonKind,
        compact: bool,
        disabled: bool,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let (bg, hover_bg, border, hover_border, text, weight) = if disabled {
            (
                t.disabled_bg,
                t.disabled_bg,
                t.border,
                t.border,
                t.disabled_text,
                FontWeight::MEDIUM,
            )
        } else {
            match kind {
                ButtonKind::Primary => (
                    t.brand,
                    t.brand_hover,
                    t.brand,
                    t.brand_hover,
                    t.brand_ink,
                    FontWeight::SEMIBOLD,
                ),
                ButtonKind::Danger => (
                    t.bad_tint,
                    t.bad_tint,
                    t.bad,
                    t.bad,
                    t.bad,
                    FontWeight::SEMIBOLD,
                ),
                ButtonKind::Subtle => (
                    gpui::transparent_black(),
                    t.raised,
                    t.border,
                    t.border_strong,
                    t.muted,
                    FontWeight::MEDIUM,
                ),
                ButtonKind::Default => (
                    t.glass_strong,
                    t.raised,
                    t.border_strong,
                    t.link,
                    t.text,
                    FontWeight::MEDIUM,
                ),
            }
        };

        let (px_pad, py_pad, font_size) = if compact {
            (px(9.0), px(4.0), rems(0.75))
        } else {
            (px(13.0), px(6.0), rems(0.85))
        };

        let mut btn = div()
            .id(id.into())
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.0))
            .px(px_pad)
            .py(py_pad)
            .rounded(px(8.0))
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(text)
            .text_size(font_size)
            .font_weight(weight)
            .whitespace_nowrap();

        if let Some(glyph) = leading_icon {
            btn = btn.child(icon(glyph, if compact { 13.5 } else { 14.5 }, text));
        }

        btn = btn.child(label.into());

        if let Some(shortcut) = kbd {
            btn = btn.child(
                div()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(text)
                    .font_family(mono_font_family())
                    .text_size(rems(0.68))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(shortcut),
            );
        }

        if !disabled {
            btn = btn
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).border_color(hover_border))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, event, window, cx| {
                    on_click(this, event, window, cx);
                }));
        }
        btn
    }

    fn status_color(&self, tone: StatusTone) -> Hsla {
        let t = self.theme();
        match tone {
            StatusTone::Info => t.muted,
            StatusTone::Success => t.good,
            StatusTone::Warning => t.warn,
        }
    }

    fn dropdown_group_header(&self, label: &'static str) -> Div {
        let t = self.theme();
        div()
            .px(px(8.0))
            .pt(px(6.0))
            .pb(px(2.0))
            .font_family(mono_font_family())
            .text_size(rems(0.66))
            .font_weight(FontWeight::BOLD)
            .text_color(t.brand_text)
            .child(label.to_uppercase())
    }

    fn dropdown_option(
        &self,
        id: impl Into<SharedString>,
        label: String,
        selected: bool,
        on_pick: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        div()
            .id(id.into())
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .bg(if selected {
                t.brand_tint
            } else {
                gpui::transparent_black()
            })
            .text_color(t.text)
            .text_size(rems(0.80))
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .cursor_pointer()
            .hover(move |s| s.bg(t.raised))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label),
            )
            .when(selected, |d| {
                d.child(icon(Icon::Check, 13.0, t.brand_text))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                on_pick(this, cx);
            }))
    }

    fn target_display_label(&self, target_id: Option<&str>) -> String {
        match target_id {
            None => format!("App default ({})", self.workspace.default_target().model),
            Some(tid) => match self.workspace.find_target(tid) {
                Some(target) => format!("{} ({})", target.label, target.model),
                None => format!("App default ({})", self.workspace.default_target().model),
            },
        }
    }

    // -----------------------------------------------------------------------
    // Top Liquid Glass chrome bar

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let memo_count = self.workspace.memos.len();
        let profile_count = self.workspace.all_profiles().len();
        let is_settings = self.active_tab == WorkspaceTab::Settings;
        let is_recording = self.workspace.is_recording();

        let nav_tab = |id: &'static str, label: String, tab: WorkspaceTab, cx: &mut Context<Self>| {
            let selected = self.active_tab == tab;
            let mut el = div()
                .id(id)
                .relative()
                .flex()
                .items_center()
                .px(px(11.0))
                .py(px(5.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(if selected {
                    t.border_strong
                } else {
                    gpui::transparent_black()
                })
                .bg(if selected {
                    t.glass_strong
                } else {
                    gpui::transparent_black()
                })
                .text_color(if selected { t.text } else { t.muted })
                .text_size(rems(0.78))
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(move |s| s.text_color(t.text).bg(t.raised))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_menu = OpenMenu::None;
                    if this.active_tab == WorkspaceTab::Settings && tab != WorkspaceTab::Settings {
                        this.close_keychain_panel(cx);
                    }
                    this.active_tab = tab;
                    cx.notify();
                }));

            if selected {
                el = el.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left(px(6.0))
                        .right(px(6.0))
                        .h(px(2.0))
                        .rounded(px(2.0))
                        .bg(t.brand),
                );
            }
            el
        };

        let (route_dot, route_text) = match &self.workspace.connection_status {
            RemoteConnectionStatus::Offline => (t.link, RouteMode::Fixture.label()),
            RemoteConnectionStatus::Connecting { .. } => (t.brand, "Connecting\u{2026}"),
            RemoteConnectionStatus::Connected { .. } => (t.good, "Anvil Scribe"),
            RemoteConnectionStatus::Error { .. } => (t.bad, "Scribe error"),
        };

        div()
            .relative()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .px(px(14.0))
            .py(px(8.0))
            .rounded(px(14.0))
            .border_1()
            .border_color(t.border)
            .bg(t.glass)
            .shadow(t.glass_shadow())
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(12.0))
                    .right(px(12.0))
                    .h(px(1.0))
                    .bg(t.glass_specular),
            )
            // Left: Brand mark + Anvil Scribe + Route pill (+ active REC badge when recording)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(9.0))
                    .min_w_0()
                    .child(self.render_anvil_mark(t))
                    .child(
                        div()
                            .text_color(t.text)
                            .text_size(rems(1.08))
                            .font_weight(FontWeight::BOLD)
                            .whitespace_nowrap()
                            .child("Anvil Scribe"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.0))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(t.border)
                            .bg(t.glass_strong)
                            .child(div().w(px(7.0)).h(px(7.0)).rounded(px(4.0)).bg(route_dot))
                            .child(
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(rems(0.72))
                                    .text_color(t.muted)
                                    .whitespace_nowrap()
                                    .child(route_text),
                            ),
                    )
                    .when(is_recording, |row| row.child(self.render_recording_badge())),
            )
            // Center: Floating segmented tabs
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(4.0))
                    .p(px(3.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.tab_track)
                    .child(nav_tab("tab-compose", "Compose".into(), WorkspaceTab::Compose, cx))
                    .child(nav_tab(
                        "tab-history",
                        format!("History ({memo_count})"),
                        WorkspaceTab::History,
                        cx,
                    ))
                    .child(nav_tab(
                        "tab-profiles",
                        format!("Profiles ({profile_count})"),
                        WorkspaceTab::Profiles,
                        cx,
                    )),
            )
            // Right: Icon-only Settings gear button with hover tooltip
            .child(self.icon_button(
                "settings-trigger",
                Icon::Gear,
                "Settings",
                None,
                ButtonKind::Default,
                is_settings,
                false,
                |this, _, _, cx| {
                    this.open_menu = OpenMenu::None;
                    if this.active_tab == WorkspaceTab::Settings {
                        this.close_keychain_panel(cx);
                        this.active_tab = WorkspaceTab::Compose;
                    } else {
                        this.active_tab = WorkspaceTab::Settings;
                    }
                    cx.notify();
                },
                cx,
            ))
    }

    // -----------------------------------------------------------------------
    // Compose view (Landscape 2-side split: frosted Source + tactile Notebook)

    fn render_compose(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(px(14.0))
            .child(self.render_source_pane(cx))
            .child(self.render_notebook_pane(window, cx))
    }

    fn render_source_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let memo = self.workspace.active_memo();
        let show_origin_badge = memo.origin != MemoOrigin::DesktopTyped;
        let origin_label = memo.origin.label();
        let training_excluded = memo.is_training_excluded();
        let has_transcript = !memo.transcript.trim().is_empty();
        let transcript_bytes = self.workspace.active_transcript_bytes();
        let steering_bytes = self.workspace.active_effective_steering_bytes();
        let transcript_over = transcript_bytes > FIXTURE_LIMITS.transcript_bytes;
        let steering_over = steering_bytes > FIXTURE_LIMITS.steering_bytes;
        let show_transcript_meter =
            transcript_over || transcript_bytes * 4 >= FIXTURE_LIMITS.transcript_bytes * 3;
        let show_steering_meter =
            steering_over || steering_bytes * 4 >= FIXTURE_LIMITS.steering_bytes * 3;

        let blocker = self.workspace.rewrite_blocker();
        let is_recording = self.workspace.is_recording();
        #[cfg(feature = "test-support")]
        {
            self.rendered_live_preview_revision
                .set(self.workspace.accepted_live_preview_revision());
            *self.rendered_live_preview_text.borrow_mut() = memo.transcript.clone();
        }
        let locked = self.workspace.workspace_locked();
        let can_cancel = self.workspace.pending_rewrite.is_some() || is_recording;
        let has_sample = self.workspace.sample_audio.is_some();
        let can_transcribe = has_sample
            && !locked
            && self.workspace.candidate_transcript.is_none();

        let sample_status_text = if is_recording {
            None
        } else {
            self.workspace.sample_audio.as_ref().map(|audio| {
                let secs = format!("{:.1}s", audio.duration_ms as f32 / 1000.0);
                if self.workspace.candidate_transcript.is_some() {
                    (
                        "\u{24d8}",
                        StatusTone::Info,
                        format!("WAV ready ({secs}). Review transcript below."),
                    )
                } else {
                    (
                        "\u{2713}",
                        StatusTone::Success,
                        format!("Sample WAV ready ({secs})."),
                    )
                }
            })
        };

        let active_profile = self.workspace.find_profile(&memo.selected_profile_id);
        let profile_label = active_profile
            .as_ref()
            .map(|p| p.label.clone())
            .unwrap_or_else(|| "Freeform".to_string());
        let profile_desc = active_profile.as_ref().map(|p| p.description.clone());

        let model_label = self
            .workspace
            .selected_compose_target()
            .map(|target| format!("{} ({})", target.label, target.model))
            .unwrap_or_else(|| format!("Unavailable ({})", self.workspace.compose_target_id));

        let show_status_line = self.workspace.pending_rewrite.is_some()
            || self.workspace.status_notice.is_some()
            || matches!(
                blocker,
                Some(
                    RewriteBlocker::TranscriptTooLarge
                        | RewriteBlocker::SteeringTooLarge
                        | RewriteBlocker::ProfileUnavailable
                        | RewriteBlocker::TargetUnavailable
                        | RewriteBlocker::MemoNotFound
                )
            );
        let (status_icon, status_tone, status_text) = self.workspace.source_status();

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(px(10.0))
            .p(px(15.0))
            .rounded(px(14.0))
            .border_1()
            .border_color(t.border)
            .bg(t.glass)
            .shadow(t.glass_shadow())
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(12.0))
                    .right(px(12.0))
                    .h(px(1.0))
                    .bg(t.glass_specular),
            )
            // Unified Source header: title (+ non-default origin) on left; capture icons + New memo on right
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .pb(px(8.0))
                    .border_b_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .min_w_0()
                            .child(
                                div()
                                    .text_color(t.text)
                                    .text_size(rems(1.18))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Source"),
                            )
                            .when(show_origin_badge, |d| {
                                d.child(self.pill(origin_label, PillTone::Neutral))
                            })
                            .when(training_excluded, |d| {
                                d.child(self.pill("Eval & training excluded", PillTone::Warn))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.0))
                            .when(!is_recording, |row| {
                                row.child(self.icon_button(
                                    "btn-record-start",
                                    Icon::Mic,
                                    "Record live transcript",
                                    None,
                                    ButtonKind::Default,
                                    false,
                                    locked,
                                    |this, _, _, cx| this.start_live_recording(cx),
                                    cx,
                                ))
                                .child(self.icon_button(
                                    "btn-load-sample",
                                    Icon::Upload,
                                    if self.workspace.is_remote_connected() {
                                        "Import audio file (.wav, .ogg)"
                                    } else {
                                        "Import sample WAV"
                                    },
                                    None,
                                    ButtonKind::Default,
                                    false,
                                    locked,
                                    |this, _, _, cx| this.trigger_audio_import(cx),
                                    cx,
                                ))
                                .when(has_sample, |r| {
                                    r.child(self.icon_button(
                                        "btn-transcribe",
                                        Icon::Waveform,
                                        "Transcribe audio",
                                        None,
                                        ButtonKind::Default,
                                        false,
                                        !can_transcribe,
                                        |this, _, _, cx| {
                                            this.open_menu = OpenMenu::None;
                                            if this.workspace.transcribe_sample_audio(unix_now_ms())
                                            {
                                                this.sync_active_memo_to_inputs(cx);
                                            }
                                            cx.notify();
                                        },
                                        cx,
                                    ))
                                })
                                .child(div().w(px(1.0)).h(px(16.0)).mx(px(2.0)).bg(t.border))
                                .child(self.icon_button(
                                    "btn-compose-new",
                                    Icon::NewMemo,
                                    "New memo",
                                    None,
                                    ButtonKind::Default,
                                    false,
                                    locked,
                                    |this, _, _, cx| {
                                        this.open_menu = OpenMenu::None;
                                        this.pending_send_confirm = None;
                                        this.workspace.clear_compose(unix_now_ms());
                                        this.sync_active_memo_to_inputs(cx);
                                        this.page_feedback = None;
                                        cx.notify();
                                    },
                                    cx,
                                ))
                            })
                            .when(is_recording, |row| {
                                row.child(self.button(
                                    "btn-record-stop",
                                    "Stop",
                                    Some(Icon::Stop),
                                    None,
                                    ButtonKind::Danger,
                                    true,
                                    false,
                                    |this, _, _, cx| this.stop_live_recording(cx),
                                    cx,
                                ))
                                .child(self.button(
                                    "btn-record-cancel",
                                    "Cancel",
                                    None,
                                    None,
                                    ButtonKind::Default,
                                    true,
                                    false,
                                    |this, _, _, cx| this.cancel_live_recording(cx),
                                    cx,
                                ))
                            }),
                    ),
            )
            // Optional audio-ready strip (only rendered when sample WAV is attached)
            .when_some(sample_status_text, |pane, (icon, tone, text)| {
                pane.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(t.border)
                        .bg(t.raised)
                        .text_size(rems(0.75))
                        .text_color(self.status_color(tone))
                        .child(format!("{icon} {text}")),
                )
            })
            // Candidate transcript review card
            .when_some(self.workspace.candidate_transcript.clone(), |d, cand| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(t.brand_border)
                        .bg(t.bg)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(rems(0.88))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.text)
                                        .child("Transcript from audio"),
                                )
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(rems(0.72))
                                        .text_color(t.muted)
                                        .child(format!(
                                            "{} \u{00b7} {}",
                                            cand.mode.label(),
                                            cand.identity
                                        )),
                                ),
                        )
                        .child(div().text_size(rems(0.92)).text_color(t.text).child(cand.text))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(self.button(
                                    "btn-replace-transcript",
                                    "Replace transcript",
                                    None,
                                    None,
                                    ButtonKind::Primary,
                                    true,
                                    false,
                                    |this, _, _, cx| {
                                        this.workspace.accept_candidate(unix_now_ms());
                                        this.sync_active_memo_to_inputs(cx);
                                        cx.notify();
                                    },
                                    cx,
                                ))
                                .child(self.button(
                                    "btn-keep-existing",
                                    "Keep existing",
                                    None,
                                    None,
                                    ButtonKind::Default,
                                    true,
                                    false,
                                    |this, _, _, cx| {
                                        this.workspace.keep_existing_transcript();
                                        cx.notify();
                                    },
                                    cx,
                                )),
                        ),
                )
            })
            // Side-by-side Profile & Model dropdowns
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(10.0))
                            .child(self.render_compose_profile_selector(&profile_label, cx))
                            .child(self.render_compose_model_selector(&model_label, cx)),
                    )
                    .when_some(profile_desc, |d, desc| {
                        d.child(div().text_size(rems(0.74)).text_color(t.muted).child(desc))
                    }),
            )
            // Transcript header: label + Copy/Share icons (shown once text exists) + byte meter (only near/over limit)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(rems(0.85))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(if is_recording { "Live draft" } else { "Transcript" }),
                            )
                            .when(is_recording, |row| {
                                row.child(self.pill("Updating\u{2026}", PillTone::Warn))
                            })
                            .when(has_transcript && !is_recording, |row| {
                                row.child(self.icon_button(
                                    "btn-copy-transcript",
                                    if self.is_copied_flash("compose-transcript") {
                                        Icon::Check
                                    } else {
                                        Icon::Copy
                                    },
                                    "Copy transcript",
                                    None,
                                    ButtonKind::Subtle,
                                    self.is_copied_flash("compose-transcript"),
                                    false,
                                    |this, _, _, cx| {
                                        let text = this.workspace.active_memo().transcript.clone();
                                        this.copy_text_to_clipboard(text, cx);
                                        this.workspace.status_notice = Some((
                                            StatusTone::Success,
                                            "Transcript copied to clipboard.".to_string(),
                                        ));
                                        this.flash_copied("compose-transcript", cx);
                                    },
                                    cx,
                                ))
                                .child(self.icon_button(
                                    "btn-share-transcript",
                                    Icon::Share,
                                    "Share transcript",
                                    None,
                                    ButtonKind::Subtle,
                                    false,
                                    false,
                                    |this, event, window, cx| {
                                        let text = this.workspace.active_memo().transcript.clone();
                                        let feedback =
                                            this.handle_share(&text, event, window, cx);
                                        this.workspace.status_notice = Some(feedback);
                                        cx.notify();
                                    },
                                    cx,
                                ))
                            }),
                    )
                    .when(show_transcript_meter, |row| {
                        row.child(
                            div()
                                .font_family(mono_font_family())
                                .text_size(rems(0.73))
                                .font_weight(if transcript_over {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if transcript_over { t.bad } else { t.muted })
                                .child(format!(
                                    "{} / {} B",
                                    format_bytes(transcript_bytes),
                                    format_bytes(FIXTURE_LIMITS.transcript_bytes)
                                )),
                        )
                    }),
            )
            // Multi-line Transcript editor (gets red active-recording border when recording)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(120.0))
                    .child(self.transcript_input.clone()),
            )
            // Steering label + byte meter (only near/over limit)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(rems(0.85))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child("Steering"),
                    )
                    .when(show_steering_meter, |row| {
                        row.child(
                            div()
                                .font_family(mono_font_family())
                                .text_size(rems(0.73))
                                .font_weight(if steering_over {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if steering_over { t.bad } else { t.muted })
                                .child(format!(
                                    "{} / {} B",
                                    format_bytes(steering_bytes),
                                    format_bytes(FIXTURE_LIMITS.steering_bytes)
                                )),
                        )
                    }),
            )
            // Editable Steering input
            .child(
                div()
                    .flex()
                    .flex_col()
                    .max_h(px(72.0))
                    .child(self.steering_input.clone()),
            )
            // First-send explicit consent banner (shown once per connected server session)
            .when_some(
                self.pending_send_confirm
                    .as_ref()
                    .filter(|req| req.is_compose_for(&self.workspace.active_memo_id))
                    .and_then(|req| {
                        self.workspace
                            .connected_server_url()
                            .map(|url| req.compose_prompt(url))
                    }),
                |pane, (title, body)| {
                    pane.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(t.brand_border)
                            .bg(t.bg)
                            .child(
                                div()
                                    .text_size(rems(0.86))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(rems(0.78))
                                    .text_color(t.muted)
                                    .child(body),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .child(self.button(
                                        "btn-confirm-send",
                                        "Send",
                                        None,
                                        None,
                                        ButtonKind::Primary,
                                        true,
                                        false,
                                        |this, _, _, cx| this.confirm_and_send_pending(cx),
                                        cx,
                                    ))
                                    .child(self.button(
                                        "btn-decline-send",
                                        "Cancel",
                                        None,
                                        None,
                                        ButtonKind::Default,
                                        true,
                                        false,
                                        |this, _, _, cx| {
                                            this.pending_send_confirm = None;
                                            cx.notify();
                                        },
                                        cx,
                                    )),
                            ),
                    )
                },
            )
            // Unknown-outcome reconciliation gate banner (blocks new remote rewrites until reconciled)
            .when_some(
                self.workspace
                    .unresolved_job_for(&self.workspace.active_memo_id)
                    .cloned(),
                |pane, job| {
                    let rec_memo_id = job.memo_id.clone();
                    let is_reconciling =
                        self.reconciling_memo_id.as_deref() == Some(rec_memo_id.as_str());
                    pane.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(t.warn_border)
                            .bg(t.bg)
                            .child(
                                div()
                                    .text_size(rems(0.86))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.warn)
                                    .child("Outcome unknown \u{2014} rewrite paused"),
                            )
                            .child(
                                div()
                                    .text_size(rems(0.78))
                                    .text_color(t.muted)
                                    .child("The connection dropped or timed out mid-rewrite. Reconcile checks whether the server committed the page before retrying."),
                            )
                            .child(
                                div().flex().flex_row().gap(px(8.0)).child(self.button(
                                    "btn-reconcile-job",
                                    if is_reconciling {
                                        "Reconciling\u{2026}"
                                    } else {
                                        "Reconcile"
                                    },
                                    None,
                                    None,
                                    ButtonKind::Primary,
                                    true,
                                    is_reconciling,
                                    move |this, _, _, cx| {
                                        this.reconcile_unresolved_job(rec_memo_id.clone(), cx);
                                    },
                                    cx,
                                )),
                            ),
                    )
                },
            )
            // Rewrite CTA (+ Cancel only while active)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(self.button(
                        "btn-rewrite",
                        "Rewrite",
                        None,
                        Some("\u{2318}\u{21b5}"),
                        ButtonKind::Primary,
                        false,
                        blocker.is_some(),
                        |this, _, window, cx| {
                            this.trigger_rewrite(window, cx);
                        },
                        cx,
                    ))
                    .when(can_cancel && !is_recording, |row| {
                        row.child(self.button(
                            "btn-cancel",
                            "Cancel",
                            None,
                            None,
                            ButtonKind::Default,
                            false,
                            false,
                            |this, _, _, cx| {
                                this.workspace.cancel_rewrite();
                                cx.notify();
                            },
                            cx,
                        ))
                    })
                    .when(show_status_line, |row| {
                        row.child(
                            div()
                                .ml(px(4.0))
                                .text_size(rems(0.78))
                                .font_weight(if status_tone == StatusTone::Warning {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(self.status_color(status_tone))
                                .child(format!("{status_icon} {status_text}")),
                        )
                    }),
            )
    }

    fn render_compose_profile_selector(
        &self,
        current_label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let is_open = self.open_menu == OpenMenu::ComposeProfile;
        let selected_id = self.workspace.active_memo().selected_profile_id.clone();
        let all = self.workspace.all_profiles();
        let builtins: Vec<_> = all.iter().filter(|p| p.builtin).cloned().collect();
        let customs: Vec<_> = all.iter().filter(|p| !p.builtin).cloned().collect();

        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(rems(0.80))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("Profile"),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id("profile-dropdown-trigger")
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .w_full()
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(if is_open { t.link } else { t.border_strong })
                            .bg(t.bg)
                            .text_color(t.text)
                            .text_size(rems(0.82))
                            .cursor_pointer()
                            .hover(move |s| s.border_color(t.link))
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(current_label.to_string()),
                            )
                            .child(div().text_color(t.muted).text_size(rems(0.72)).child("\u{25be}"))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_menu = if this.open_menu == OpenMenu::ComposeProfile {
                                    OpenMenu::None
                                } else {
                                    OpenMenu::ComposeProfile
                                };
                                cx.notify();
                            })),
                    )
                    .when(is_open, |d| {
                        let mut menu = div()
                            .id("profile-dropdown-menu")
                            .occlude()
                            .flex()
                            .flex_col()
                            .w(px(230.0))
                            .max_h(px(320.0))
                            .overflow_y_scroll()
                            .p(px(5.0))
                            .gap(px(2.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(t.border_strong)
                            .bg(t.popover_bg)
                            .shadow(t.popover_shadow());

                        menu = menu.child(self.dropdown_option(
                            "prof-opt-freeform",
                            "Freeform".into(),
                            selected_id == FREEFORM_PROFILE_ID,
                            |this, cx| {
                                this.workspace
                                    .select_profile(FREEFORM_PROFILE_ID, unix_now_ms());
                                this.open_menu = OpenMenu::None;
                                this.persist_settings();
                                cx.notify();
                            },
                            cx,
                        ));

                        menu = menu.child(self.dropdown_group_header("Built-in"));
                        for p in builtins {
                            let id = p.id.clone();
                            let active = selected_id == id;
                            menu = menu.child(self.dropdown_option(
                                format!("prof-opt-{}", p.id),
                                p.label,
                                active,
                                move |this, cx| {
                                    this.workspace.select_profile(&id, unix_now_ms());
                                    this.open_menu = OpenMenu::None;
                                    this.persist_settings();
                                    cx.notify();
                                },
                                cx,
                            ));
                        }

                        if !customs.is_empty() {
                            menu = menu.child(self.dropdown_group_header("Custom"));
                            for p in customs {
                                let id = p.id.clone();
                                let active = selected_id == id;
                                menu = menu.child(self.dropdown_option(
                                    format!("prof-opt-{}", p.id),
                                    p.label,
                                    active,
                                    move |this, cx| {
                                        this.workspace.select_profile(&id, unix_now_ms());
                                        this.open_menu = OpenMenu::None;
                                        this.persist_settings();
                                        cx.notify();
                                    },
                                    cx,
                                ));
                            }
                        }

                        d.child(deferred(
                            anchored()
                                .anchor(Corner::TopLeft)
                                .offset(point(px(0.0), px(4.0)))
                                .snap_to_window()
                                .child(menu),
                        ))
                    }),
            )
    }

    fn render_compose_model_selector(
        &self,
        current_label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let is_open = self.open_menu == OpenMenu::ComposeModel;
        let selected_id = self.workspace.compose_target_id.clone();
        let all = self.workspace.all_targets();
        let builtins: Vec<_> = all.iter().filter(|m| m.builtin).cloned().collect();
        let customs: Vec<_> = all.iter().filter(|m| !m.builtin).cloned().collect();

        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(rems(0.80))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("Model"),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id("model-dropdown-trigger")
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .w_full()
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(if is_open { t.link } else { t.border_strong })
                            .bg(t.bg)
                            .text_color(t.text)
                            .text_size(rems(0.82))
                            .cursor_pointer()
                            .hover(move |s| s.border_color(t.link))
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(current_label.to_string()),
                            )
                            .child(div().text_color(t.muted).text_size(rems(0.72)).child("\u{25be}"))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_menu = if this.open_menu == OpenMenu::ComposeModel {
                                    OpenMenu::None
                                } else {
                                    OpenMenu::ComposeModel
                                };
                                cx.notify();
                            })),
                    )
                    .when(is_open, |d| {
                        let mut menu = div()
                            .id("model-dropdown-menu")
                            .occlude()
                            .flex()
                            .flex_col()
                            .w(px(250.0))
                            .max_h(px(300.0))
                            .overflow_y_scroll()
                            .p(px(5.0))
                            .gap(px(2.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(t.border_strong)
                            .bg(t.popover_bg)
                            .shadow(t.popover_shadow());

                        menu = menu.child(self.dropdown_group_header("Anvil Serving"));
                        for target in builtins {
                            let id = target.id.clone();
                            let active = selected_id == id;
                            let text = format!("{} ({})", target.label, target.model);
                            menu = menu.child(self.dropdown_option(
                                format!("target-opt-{}", target.id),
                                text,
                                active,
                                move |this, cx| {
                                    this.workspace.select_compose_target(&id);
                                    this.open_menu = OpenMenu::None;
                                    this.persist_settings();
                                    cx.notify();
                                },
                                cx,
                            ));
                        }

                        if !customs.is_empty() {
                            menu = menu.child(self.dropdown_group_header("Custom models"));
                            for target in customs {
                                let id = target.id.clone();
                                let active = selected_id == id;
                                let text = format!("{} ({})", target.label, target.model);
                                menu = menu.child(self.dropdown_option(
                                    format!("target-opt-{}", target.id),
                                    text,
                                    active,
                                    move |this, cx| {
                                        this.workspace.select_compose_target(&id);
                                        this.open_menu = OpenMenu::None;
                                        this.persist_settings();
                                        cx.notify();
                                    },
                                    cx,
                                ));
                            }
                        }

                        d.child(deferred(
                            anchored()
                                .anchor(Corner::TopLeft)
                                .offset(point(px(0.0), px(4.0)))
                                .snap_to_window()
                                .child(menu),
                        ))
                    }),
            )
    }

    // -----------------------------------------------------------------------
    // Right True Editorial Notebook Sheet (crisp icon bar, physical page tabs)

    fn render_notebook_pane(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let memo = self.workspace.active_memo();
        let memo_id = memo.id.clone();
        let outputs = &memo.outputs;
        let selected_output = memo.active_output().cloned();
        let can_rerun = self.workspace.rewrite_blocker().is_none();

        let (model_line, is_stale, shown_text, active_out_id) = match &selected_output {
            Some(out) => (
                out.mode.format_model_identity(&out.identity),
                memo.output_is_stale(out),
                Some(out.text.clone()),
                Some(out.id.clone()),
            ),
            None => (
                RouteMode::Fixture.format_model_identity(FIXTURE_IDENTITY),
                false,
                None,
                None,
            ),
        };

        let has_page = active_out_id.is_some();
        let feedback = active_out_id.as_ref().and_then(|aid| {
            self.page_feedback
                .as_ref()
                .filter(|(id, _, _)| id == aid)
                .map(|(_, tone, msg)| (*tone, msg.clone()))
        });

        let line_step = window.rem_size() * 1.62;
        let ruled_line_color = t.nb_ruled_line;
        let show_rules = self.ruled_paper;

        let page_tabs: Vec<AnyElement> = outputs
            .iter()
            .map(|output| {
                let out_id = output.id.clone();
                let selected = active_out_id.as_deref() == Some(out_id.as_str());
                let label = output.tab_label();
                div()
                    .id(SharedString::from(format!("nb-tab-{out_id}")))
                    .relative()
                    .flex()
                    .items_center()
                    .px(px(11.0))
                    .py(px(5.0))
                    .rounded_tl(px(9.0))
                    .rounded_tr(px(9.0))
                    .border_t_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(if selected { t.nb_border } else { t.nb_rule })
                    .bg(if selected { t.nb_paper } else { t.nb_tab_idle })
                    .text_color(if selected { t.text } else { t.muted })
                    .text_size(rems(0.75))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.text).bg(t.nb_paper))
                    .child(label)
                    .when(selected, |tab_div| {
                        tab_div.child(
                            div()
                                .absolute()
                                .top_0()
                                .left(px(8.0))
                                .right(px(8.0))
                                .h(px(2.0))
                                .rounded(px(2.0))
                                .bg(t.brand),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.workspace.select_output(&out_id);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(!page_tabs.is_empty(), |col| {
                col.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_end()
                        .gap(px(4.0))
                        .px(px(12.0))
                        .children(page_tabs),
                )
            })
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .rounded(px(14.0))
                    .overflow_hidden()
                    .border_1()
                    .border_color(t.nb_border)
                    .bg(t.nb_sheet)
                    .shadow(t.notebook_shadow())
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left(px(12.0))
                            .right(px(12.0))
                            .h(px(1.0))
                            .bg(t.glass_specular),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .bg(t.nb_paper)
                            // Warm amber left spine margin rule
                            .child(div().w(px(3.0)).flex_shrink_0().bg(t.nb_margin))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    // Minimal top notebook metadata margin strip (only shown once a page exists)
                                    .when(has_page, |sheet| {
                                        sheet.child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(8.0))
                                                .px(px(18.0))
                                                .py(px(9.0))
                                                .border_b_1()
                                                .border_color(t.nb_rule)
                                                .child(
                                                    div()
                                                        .font_family(mono_font_family())
                                                        .text_size(rems(0.73))
                                                        .text_color(t.muted)
                                                        .child(model_line),
                                                )
                                                .when(is_stale, |row| {
                                                    row.child(self.pill(
                                                        "Edited since run",
                                                        PillTone::Warn,
                                                    ))
                                                }),
                                        )
                                    })
                                    // Scrollable ruled paper body
                                    .child(
                                        div()
                                            .relative()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .min_h_0()
                                            .when(show_rules, |area| {
                                                area.child(
                                                    div()
                                                        .absolute()
                                                        .inset_0()
                                                        .child(
                                                            canvas(
                                                                |_, _, _| (),
                                                                move |bounds, _, window, _| {
                                                                    let step = f32::from(line_step)
                                                                        .max(18.0);
                                                                    let mut y = 14.0 + step;
                                                                    let h =
                                                                        f32::from(bounds.size.height);
                                                                    while y < h - 4.0 {
                                                                        window.paint_quad(fill(
                                                                            Bounds::new(
                                                                                point(
                                                                                    bounds.left(),
                                                                                    bounds.top()
                                                                                        + px(y),
                                                                                ),
                                                                                size(
                                                                                    bounds.size.width,
                                                                                    px(1.0),
                                                                                ),
                                                                            ),
                                                                            ruled_line_color,
                                                                        ));
                                                                        y += step;
                                                                    }
                                                                },
                                                            )
                                                            .size_full(),
                                                        ),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .id("notebook-page-scroll")
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_y_scroll()
                                                    .px(px(18.0))
                                                    .py(px(14.0))
                                                    .text_size(rems(1.06))
                                                    .line_height(rems(1.62))
                                                    .when_some(shown_text, |paper, text| {
                                                        paper.text_color(t.text).child(text)
                                                    })
                                                    .when(!has_page, |paper| {
                                                        paper.italic().text_color(t.muted).child(
                                                            "Choose a profile and press Rewrite to add a page.",
                                                        )
                                                    }),
                                            ),
                                    )
                                    // Bottom notebook page icon bar (only shown once a page exists)
                                    .when(has_page, |sheet| {
                                        sheet.child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .flex_wrap()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(8.0))
                                                .px(px(16.0))
                                                .py(px(9.0))
                                                .border_t_1()
                                                .border_color(t.nb_rule)
                                                .bg(t.nb_sheet)
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_row()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(self.icon_button(
                                                            "btn-page-copy",
                                                            if self.is_copied_flash("notebook-page")
                                                            {
                                                                Icon::Check
                                                            } else {
                                                                Icon::Copy
                                                            },
                                                            "Copy (\u{2318}\u{21e7}C)",
                                                            Some("\u{2318}\u{21e7}C"),
                                                            ButtonKind::Primary,
                                                            false,
                                                            false,
                                                            |this, _, _, cx| {
                                                                this.copy_active_notebook_page(cx);
                                                            },
                                                            cx,
                                                        ))
                                                        .child(self.icon_button(
                                                            "btn-page-share",
                                                            Icon::Share,
                                                            "Share",
                                                            None,
                                                            ButtonKind::Default,
                                                            false,
                                                            false,
                                                            |this, event, window, cx| {
                                                                if let Some(out) = this
                                                                    .workspace
                                                                    .active_memo()
                                                                    .active_output()
                                                                    .cloned()
                                                                {
                                                                    let (tone, msg) = this
                                                                        .handle_share(
                                                                            &out.text, event,
                                                                            window, cx,
                                                                        );
                                                                    this.page_feedback =
                                                                        Some((out.id, tone, msg));
                                                                    cx.notify();
                                                                }
                                                            },
                                                            cx,
                                                        ))
                                                        .child(self.icon_button(
                                                            "btn-page-rerun",
                                                            Icon::Refresh,
                                                            "Re-run / Redraft",
                                                            None,
                                                            ButtonKind::Default,
                                                            false,
                                                            !can_rerun,
                                                            |this, _, window, cx| {
                                                                this.trigger_rewrite(window, cx);
                                                            },
                                                            cx,
                                                        ))
                                                        .child(self.icon_button(
                                                            "btn-page-delete",
                                                            Icon::Trash,
                                                            "Delete output page",
                                                            None,
                                                            ButtonKind::Subtle,
                                                            false,
                                                            false,
                                                            move |this, _, _, cx| {
                                                                if let Some(out_id) =
                                                                    active_out_id.clone()
                                                                {
                                                                    this.delete_output_with_sync(
                                                                        &memo_id, &out_id, cx,
                                                                    );
                                                                }
                                                            },
                                                            cx,
                                                        )),
                                                )
                                                .when_some(feedback, |bar, (tone, msg)| {
                                                    bar.child(
                                                        div()
                                                            .text_size(rems(0.75))
                                                            .text_color(self.status_color(tone))
                                                            .child(msg),
                                                    )
                                                }),
                                        )
                                    }),
                            ),
                    ),
            )
    }

    // -----------------------------------------------------------------------
    // History view — Compact Collapsible Table with Crisp Icon Actions

    fn render_history_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let now_ms = unix_now_ms();
        let locked = self.workspace.workspace_locked();
        let memos: Vec<_> = self.workspace.filtered_memos().into_iter().cloned().collect();
        let active_id = self.workspace.active_memo_id.clone();

        let rows: Vec<AnyElement> = memos
            .into_iter()
            .map(|memo| {
                let memo_id = memo.id.clone();
                let is_active = memo_id == active_id;
                let is_expanded = self.expanded_history_memos.contains(&memo_id);
                let excluded = memo.is_training_excluded();
                let profile_badges: Vec<AnyElement> = memo
                    .generated_profile_labels()
                    .into_iter()
                    .map(|lbl| self.pill(lbl, PillTone::Brand).into_any_element())
                    .collect();
                let time_str = format_relative_time(memo.updated_at, now_ms);

                let toggle_id = memo_id.clone();
                let open_id = memo_id.clone();
                let del_memo_id = memo_id.clone();

                let mut row_container = div()
                    .flex()
                    .flex_col()
                    .border_b_1()
                    .border_color(t.border)
                    .bg(if is_active {
                        t.brand_tint
                    } else {
                        gpui::transparent_black()
                    });

                row_container = row_container.child(
                    div()
                        .id(SharedString::from(format!("hist-row-{memo_id}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.raised))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_menu = OpenMenu::None;
                            if this.expanded_history_memos.contains(&toggle_id) {
                                this.expanded_history_memos.remove(&toggle_id);
                            } else {
                                this.expanded_history_memos.insert(toggle_id.clone());
                            }
                            cx.notify();
                        }))
                        // Column 1: Disclosure chevron + 1-line truncated snippet
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(14.0))
                                        .flex_shrink_0()
                                        .text_color(t.muted)
                                        .text_size(rems(0.82))
                                        .child(if is_expanded { "\u{25be}" } else { "\u{25b8}" }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(rems(0.88))
                                        .font_weight(if is_active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(t.text)
                                        .child(memo.snippet(78)),
                                ),
                        )
                        // Column 2: Generated profile badges
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.0))
                                .w(px(210.0))
                                .flex_shrink_0()
                                .when(profile_badges.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .text_size(rems(0.76))
                                            .text_color(t.muted)
                                            .child("\u{2014}"),
                                    )
                                })
                                .children(profile_badges),
                        )
                        // Column 3: Origin + relative time + Excluded badge
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .w(px(155.0))
                                .flex_shrink_0()
                                .child(self.pill(memo.origin.label(), PillTone::Neutral))
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(rems(0.72))
                                        .text_color(t.muted)
                                        .whitespace_nowrap()
                                        .child(time_str),
                                )
                                .when(excluded, |col| {
                                    col.child(self.pill("Excluded", PillTone::Warn))
                                }),
                        )
                        // Column 4: Quick row actions (Open + Trash icon)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_end()
                                .gap(px(6.0))
                                .w(px(108.0))
                                .flex_shrink_0()
                                .child(self.button(
                                    format!("btn-hist-open-{open_id}"),
                                    "Open",
                                    None,
                                    None,
                                    if is_active {
                                        ButtonKind::Primary
                                    } else {
                                        ButtonKind::Default
                                    },
                                    true,
                                    locked && !is_active,
                                    move |this, _, _, cx| {
                                        if open_id != this.workspace.active_memo_id {
                                            this.pending_send_confirm = None;
                                            this.workspace.select_memo(&open_id);
                                            this.sync_active_memo_to_inputs(cx);
                                        }
                                        this.active_tab = WorkspaceTab::Compose;
                                        cx.notify();
                                    },
                                    cx,
                                ))
                                .child(self.icon_button(
                                    format!("btn-hist-del-{del_memo_id}"),
                                    Icon::Trash,
                                    "Delete memo",
                                    None,
                                    ButtonKind::Danger,
                                    false,
                                    locked,
                                    move |this, _, _, cx| {
                                        this.delete_memo_with_sync(&del_memo_id, cx);
                                    },
                                    cx,
                                )),
                        ),
                );

                if is_expanded {
                    row_container =
                        row_container.child(self.render_history_expanded_drawer(&memo, cx));
                }

                row_container.into_any_element()
            })
            .collect();

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(px(12.0))
            .p(px(16.0))
            .rounded(px(14.0))
            .border_1()
            .border_color(t.border)
            .bg(t.glass)
            .shadow(t.glass_shadow())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .pb(px(10.0))
                    .border_b_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(rems(1.25))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child("History"),
                            )
                            .child(self.pill(
                                if self.workspace.is_remote_connected() {
                                    "Anvil Scribe \u{00b7} Synced"
                                } else {
                                    "Session only \u{00b7} Offline"
                                },
                                if self.workspace.is_remote_connected() {
                                    PillTone::Brand
                                } else {
                                    PillTone::Neutral
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().w(px(210.0)).child(self.search_input.clone()))
                            .child(self.icon_button(
                                "btn-new-memo",
                                Icon::NewMemo,
                                "New memo",
                                None,
                                ButtonKind::Primary,
                                false,
                                locked,
                                |this, _, _, cx| {
                                    this.pending_send_confirm = None;
                                    this.workspace.new_memo(unix_now_ms());
                                    this.sync_active_memo_to_inputs(cx);
                                    this.active_tab = WorkspaceTab::Compose;
                                    cx.notify();
                                },
                                cx,
                            )),
                    ),
            )
            .when(locked, |d| {
                d.child(
                    div()
                        .text_size(rems(0.80))
                        .text_color(t.muted)
                        .child("\u{24d8} Finish or cancel active work in Compose before switching memos."),
                )
            })
            .when_some(
                self.pending_send_confirm
                    .as_ref()
                    .filter(|req| req.is_history())
                    .and_then(|_| self.workspace.connected_server_url().map(str::to_string)),
                |d, server_url| {
                    d.child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(t.brand_border)
                            .bg(t.bg)
                            .child(
                                div()
                                    .text_size(rems(0.82))
                                    .text_color(t.text)
                                    .child(format!("Send transcript to {server_url} to generate this output?")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(6.0))
                                    .child(self.button(
                                        "btn-hist-confirm-send",
                                        "Send",
                                        None,
                                        None,
                                        ButtonKind::Primary,
                                        true,
                                        false,
                                        |this, _, _, cx| this.confirm_and_send_pending(cx),
                                        cx,
                                    ))
                                    .child(self.button(
                                        "btn-hist-decline-send",
                                        "Cancel",
                                        None,
                                        None,
                                        ButtonKind::Default,
                                        true,
                                        false,
                                        |this, _, _, cx| {
                                            this.pending_send_confirm = None;
                                            cx.notify();
                                        },
                                        cx,
                                    )),
                            ),
                    )
                },
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .rounded(px(10.0))
                    .overflow_hidden()
                    .border_1()
                    .border_color(t.border)
                    .bg(t.bg)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .px(px(12.0))
                            .py(px(7.0))
                            .border_b_1()
                            .border_color(t.border)
                            .bg(t.surface)
                            .font_family(mono_font_family())
                            .text_size(rems(0.70))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.muted)
                            .child(div().flex_1().min_w_0().pl(px(22.0)).child("MEMO / TRANSCRIPT"))
                            .child(div().w(px(210.0)).flex_shrink_0().child("PROFILES"))
                            .child(div().w(px(155.0)).flex_shrink_0().child("ORIGIN"))
                            .child(
                                div()
                                    .w(px(108.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .child("ACTIONS"),
                            ),
                    )
                    .child(
                        div()
                            .id("history-table-scroll")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .when(rows.is_empty(), |body| {
                                body.child(
                                    div()
                                        .p(px(16.0))
                                        .text_size(rems(0.85))
                                        .text_color(t.muted)
                                        .child("No memos match that filter."),
                                )
                            })
                            .children(rows),
                    ),
            )
    }

    fn render_history_expanded_drawer(
        &self,
        memo: &crate::core::MemoRecord,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let memo_id = memo.id.clone();
        let has_transcript = !memo.transcript.trim().is_empty();
        let selected_out = memo.active_output().cloned();
        let reencode_prof_id = self.history_row_profile_id(&memo_id);
        let reencode_target_id = self.history_row_target_id(&memo_id);
        let reencode_prof_label = self
            .workspace
            .find_profile(&reencode_prof_id)
            .map(|p| p.label)
            .unwrap_or_else(|| "Freeform".to_string());
        let reencode_target_label = self
            .workspace
            .find_target(&reencode_target_id)
            .map(|tg| format!("{} ({})", tg.label, tg.model))
            .unwrap_or_else(|| {
                let d = self.workspace.default_target();
                format!("{} ({})", d.label, d.model)
            });

        let row_feedback = self
            .history_feedback
            .as_ref()
            .filter(|(id, _, _)| id == &memo_id)
            .map(|(_, tone, msg)| (*tone, msg.clone()));

        let transcript_for_copy = memo.transcript.clone();
        let transcript_for_share = memo.transcript.clone();
        let fb_id_copy = memo_id.clone();
        let fb_id_share = memo_id.clone();
        let tr_flash_key = format!("hist-tr-{memo_id}");
        let tr_flash_key_cb = tr_flash_key.clone();

        let output_tabs: Vec<AnyElement> = memo
            .outputs
            .iter()
            .map(|out| {
                let mid = memo_id.clone();
                let oid = out.id.clone();
                let active = selected_out.as_ref().is_some_and(|s| s.id == oid);
                div()
                    .id(SharedString::from(format!("hist-out-tab-{mid}-{oid}")))
                    .px(px(9.0))
                    .py(px(3.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(if active { t.brand } else { t.border })
                    .bg(if active { t.brand_tint } else { t.bg })
                    .text_color(if active { t.text } else { t.muted })
                    .text_size(rems(0.74))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.text).bg(t.raised))
                    .child(out.tab_label())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.workspace.select_output_for_memo(&mid, &oid);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();

        let gen_memo_id = memo_id.clone();
        let gen_prof_id = reencode_prof_id.clone();
        let gen_target_id = reencode_target_id.clone();
        let gen_steering = memo.steering.clone();

        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .px(px(28.0))
            .py(px(14.0))
            .border_t_1()
            .border_color(t.border)
            .bg(t.surface)
            // 1. Full Transcript with Copy & Share icon buttons
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(rems(0.72))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.brand_text)
                                    .child("TRANSCRIPT"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(5.0))
                                    .child(self.icon_button(
                                        format!("btn-hist-copy-tr-{memo_id}"),
                                        if self.is_copied_flash(&tr_flash_key) {
                                            Icon::Check
                                        } else {
                                            Icon::Copy
                                        },
                                        "Copy transcript",
                                        None,
                                        ButtonKind::Default,
                                        self.is_copied_flash(&tr_flash_key),
                                        !has_transcript,
                                        move |this, _, _, cx| {
                                            this.copy_text_to_clipboard(
                                                transcript_for_copy.clone(),
                                                cx,
                                            );
                                            this.history_feedback = Some((
                                                fb_id_copy.clone(),
                                                StatusTone::Success,
                                                "Transcript copied.".to_string(),
                                            ));
                                            this.flash_copied(tr_flash_key_cb.clone(), cx);
                                        },
                                        cx,
                                    ))
                                    .child(self.icon_button(
                                        format!("btn-hist-share-tr-{memo_id}"),
                                        Icon::Share,
                                        "Share transcript",
                                        None,
                                        ButtonKind::Default,
                                        false,
                                        !has_transcript,
                                        move |this, event, window, cx| {
                                            let (tone, msg) = this.handle_share(
                                                &transcript_for_share,
                                                event,
                                                window,
                                                cx,
                                            );
                                            this.history_feedback =
                                                Some((fb_id_share.clone(), tone, msg));
                                            cx.notify();
                                        },
                                        cx,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(t.border)
                            .bg(t.bg)
                            .text_size(rems(0.88))
                            .text_color(if has_transcript { t.text } else { t.muted })
                            .child(if has_transcript {
                                memo.transcript.clone()
                            } else {
                                "Empty transcript.".to_string()
                            }),
                    ),
            )
            // 2. Generated Outputs tabs + active output panel with crisp icon buttons
            .when_some(selected_out, |drawer, out| {
                let out_mid = memo_id.clone();
                let out_id_del = out.id.clone();
                let out_mid_rerun = memo_id.clone();
                let out_prof_rerun = out.profile_id.clone();
                let out_target_rerun = out.target_id.clone();
                let out_steer_rerun = out.steering.clone();
                let out_text_copy = out.text.clone();
                let out_text_share = out.text.clone();
                let fb_copy_id = memo_id.clone();
                let fb_share_id = memo_id.clone();
                let out_flash_key = format!("hist-out-{}-{}", memo_id, out.id);
                let out_flash_key_cb = out_flash_key.clone();
                let model_ident = out.mode.format_model_identity(&out.identity);

                drawer.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(5.0))
                                        .children(output_tabs),
                                )
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(rems(0.71))
                                        .text_color(t.muted)
                                        .child(model_ident),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .rounded(px(8.0))
                                .overflow_hidden()
                                .border_1()
                                .border_color(t.nb_rule)
                                .bg(t.nb_paper)
                                .child(div().w(px(3.0)).flex_shrink_0().bg(t.nb_margin))
                                .child(
                                    div()
                                        .flex_1()
                                        .p(px(12.0))
                                        .text_size(rems(0.92))
                                        .text_color(t.text)
                                        .child(out.text),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(self.icon_button(
                                    format!("btn-hist-copy-out-{}-{}", memo_id, out.id),
                                    if self.is_copied_flash(&out_flash_key) {
                                        Icon::Check
                                    } else {
                                        Icon::Copy
                                    },
                                    "Copy output",
                                    None,
                                    ButtonKind::Primary,
                                    false,
                                    false,
                                    move |this, _, _, cx| {
                                        this.copy_text_to_clipboard(out_text_copy.clone(), cx);
                                        this.history_feedback = Some((
                                            fb_copy_id.clone(),
                                            StatusTone::Success,
                                            "Output copied.".to_string(),
                                        ));
                                        this.flash_copied(out_flash_key_cb.clone(), cx);
                                    },
                                    cx,
                                ))
                                .child(self.icon_button(
                                    format!("btn-hist-share-out-{}-{}", memo_id, out.id),
                                    Icon::Share,
                                    "Share output",
                                    None,
                                    ButtonKind::Default,
                                    false,
                                    false,
                                    move |this, event, window, cx| {
                                        let (tone, msg) = this.handle_share(
                                            &out_text_share,
                                            event,
                                            window,
                                            cx,
                                        );
                                        this.history_feedback =
                                            Some((fb_share_id.clone(), tone, msg));
                                        cx.notify();
                                    },
                                    cx,
                                ))
                                .child(self.icon_button(
                                    format!("btn-hist-rerun-out-{}-{}", memo_id, out.id),
                                    Icon::Refresh,
                                    "Re-run / Redraft",
                                    None,
                                    ButtonKind::Default,
                                    false,
                                    !has_transcript || self.workspace.workspace_locked(),
                                    move |this, _, window, cx| {
                                        this.request_rewrite_for_memo(
                                            out_mid_rerun.clone(),
                                            out_prof_rerun.clone(),
                                            out_target_rerun.clone(),
                                            out_steer_rerun.clone(),
                                            true,
                                            window,
                                            cx,
                                        );
                                    },
                                    cx,
                                ))
                                .child(self.icon_button(
                                    format!("btn-hist-del-out-{}-{}", memo_id, out.id),
                                    Icon::Trash,
                                    "Delete output",
                                    None,
                                    ButtonKind::Danger,
                                    false,
                                    false,
                                    move |this, _, _, cx| {
                                        this.delete_output_with_sync(&out_mid, &out_id_del, cx);
                                    },
                                    cx,
                                )),
                        ),
                )
            })
            // 2b. Inline Unknown-Outcome Reconciliation banner for this History memo
            .when_some(
                self.workspace.unresolved_job_for(&memo_id).cloned(),
                |drawer, job| {
                    let rec_mid = job.memo_id.clone();
                    let is_rec = self.reconciling_memo_id.as_deref() == Some(rec_mid.as_str());
                    drawer.child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(t.warn_border)
                            .bg(t.bg)
                            .child(
                                div()
                                    .text_size(rems(0.78))
                                    .text_color(t.warn)
                                    .child("Outcome unknown \u{2014} reconcile before running another rewrite on this memo."),
                            )
                            .child(self.button(
                                format!("btn-hist-reconcile-{rec_mid}"),
                                if is_rec { "Reconciling\u{2026}" } else { "Reconcile" },
                                None,
                                None,
                                ButtonKind::Primary,
                                true,
                                is_rec,
                                move |this, _, _, cx| {
                                    this.reconcile_unresolved_job(rec_mid.clone(), cx);
                                },
                                cx,
                            )),
                    )
                },
            )
            // 3. Inline Re-encode / Add output bar (Profile + Model + Generate)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(rems(0.72))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.muted)
                                    .child("ADD OUTPUT"),
                            )
                            .child(self.render_history_profile_dropdown(
                                &memo_id,
                                &reencode_prof_id,
                                &reencode_prof_label,
                                cx,
                            ))
                            .child(self.render_history_model_dropdown(
                                &memo_id,
                                &reencode_target_id,
                                &reencode_target_label,
                                cx,
                            ))
                            .child(self.button(
                                format!("btn-hist-gen-{memo_id}"),
                                "Generate",
                                None,
                                None,
                                ButtonKind::Primary,
                                true,
                                !has_transcript || self.workspace.workspace_locked(),
                                move |this, _, window, cx| {
                                    this.request_rewrite_for_memo(
                                        gen_memo_id.clone(),
                                        gen_prof_id.clone(),
                                        gen_target_id.clone(),
                                        gen_steering.clone(),
                                        true,
                                        window,
                                        cx,
                                    );
                                },
                                cx,
                            )),
                    )
                    .when_some(row_feedback, |bar, (tone, msg)| {
                        bar.child(
                            div()
                                .text_size(rems(0.76))
                                .text_color(self.status_color(tone))
                                .child(msg),
                        )
                    }),
            )
    }

    fn render_history_profile_dropdown(
        &self,
        memo_id: &str,
        selected_profile_id: &str,
        label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let is_open = matches!(&self.open_menu, OpenMenu::HistoryProfile(id) if id == memo_id);
        let mid_trigger = memo_id.to_string();
        let all = self.workspace.all_profiles();
        let builtins: Vec<_> = all.iter().filter(|p| p.builtin).cloned().collect();
        let customs: Vec<_> = all.iter().filter(|p| !p.builtin).cloned().collect();

        div()
            .relative()
            .w(px(160.0))
            .child(
                div()
                    .id(SharedString::from(format!("hist-prof-trig-{memo_id}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(if is_open { t.link } else { t.border_strong })
                    .bg(t.bg)
                    .text_color(t.text)
                    .text_size(rems(0.78))
                    .cursor_pointer()
                    .hover(move |s| s.border_color(t.link))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label.to_string()),
                    )
                    .child(div().text_color(t.muted).text_size(rems(0.70)).child("\u{25be}"))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_menu = match &this.open_menu {
                            OpenMenu::HistoryProfile(id) if id == &mid_trigger => OpenMenu::None,
                            _ => OpenMenu::HistoryProfile(mid_trigger.clone()),
                        };
                        cx.notify();
                    })),
            )
            .when(is_open, |d| {
                let mut menu = div()
                    .id(SharedString::from(format!("hist-prof-menu-{memo_id}")))
                    .occlude()
                    .flex()
                    .flex_col()
                    .w(px(210.0))
                    .max_h(px(280.0))
                    .overflow_y_scroll()
                    .p(px(5.0))
                    .gap(px(2.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(t.border_strong)
                    .bg(t.popover_bg)
                    .shadow(t.popover_shadow());

                menu = menu.child(self.dropdown_group_header("Built-in"));
                for p in builtins {
                    let mid = memo_id.to_string();
                    let pid = p.id.clone();
                    let active = selected_profile_id == pid;
                    menu = menu.child(self.dropdown_option(
                        format!("hist-prof-opt-{memo_id}-{}", p.id),
                        p.label,
                        active,
                        move |this, cx| {
                            let eff = this.workspace.effective_target_for_profile(&pid).id;
                            this.history_reencode_profile.insert(mid.clone(), pid.clone());
                            this.history_reencode_target.insert(mid.clone(), eff);
                            this.open_menu = OpenMenu::None;
                            cx.notify();
                        },
                        cx,
                    ));
                }
                if !customs.is_empty() {
                    menu = menu.child(self.dropdown_group_header("Custom"));
                    for p in customs {
                        let mid = memo_id.to_string();
                        let pid = p.id.clone();
                        let active = selected_profile_id == pid;
                        menu = menu.child(self.dropdown_option(
                            format!("hist-prof-opt-{memo_id}-{}", p.id),
                            p.label,
                            active,
                            move |this, cx| {
                                let eff = this.workspace.effective_target_for_profile(&pid).id;
                                this.history_reencode_profile.insert(mid.clone(), pid.clone());
                                this.history_reencode_target.insert(mid.clone(), eff);
                                this.open_menu = OpenMenu::None;
                                cx.notify();
                            },
                            cx,
                        ));
                    }
                }

                d.child(deferred(
                    anchored()
                        .anchor(Corner::TopLeft)
                        .offset(point(px(0.0), px(4.0)))
                        .snap_to_window()
                        .child(menu),
                ))
            })
    }

    fn render_history_model_dropdown(
        &self,
        memo_id: &str,
        selected_target_id: &str,
        label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let is_open = matches!(&self.open_menu, OpenMenu::HistoryModel(id) if id == memo_id);
        let mid_trigger = memo_id.to_string();
        let all = self.workspace.all_targets();
        let builtins: Vec<_> = all.iter().filter(|m| m.builtin).cloned().collect();
        let customs: Vec<_> = all.iter().filter(|m| !m.builtin).cloned().collect();

        div()
            .relative()
            .w(px(190.0))
            .child(
                div()
                    .id(SharedString::from(format!("hist-mod-trig-{memo_id}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(if is_open { t.link } else { t.border_strong })
                    .bg(t.bg)
                    .text_color(t.text)
                    .text_size(rems(0.78))
                    .cursor_pointer()
                    .hover(move |s| s.border_color(t.link))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label.to_string()),
                    )
                    .child(div().text_color(t.muted).text_size(rems(0.70)).child("\u{25be}"))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_menu = match &this.open_menu {
                            OpenMenu::HistoryModel(id) if id == &mid_trigger => OpenMenu::None,
                            _ => OpenMenu::HistoryModel(mid_trigger.clone()),
                        };
                        cx.notify();
                    })),
            )
            .when(is_open, |d| {
                let mut menu = div()
                    .id(SharedString::from(format!("hist-mod-menu-{memo_id}")))
                    .occlude()
                    .flex()
                    .flex_col()
                    .w(px(230.0))
                    .max_h(px(260.0))
                    .overflow_y_scroll()
                    .p(px(5.0))
                    .gap(px(2.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(t.border_strong)
                    .bg(t.popover_bg)
                    .shadow(t.popover_shadow());

                menu = menu.child(self.dropdown_group_header("Anvil Serving"));
                for tg in builtins {
                    let mid = memo_id.to_string();
                    let tid = tg.id.clone();
                    let active = selected_target_id == tid;
                    menu = menu.child(self.dropdown_option(
                        format!("hist-mod-opt-{memo_id}-{}", tg.id),
                        format!("{} ({})", tg.label, tg.model),
                        active,
                        move |this, cx| {
                            this.history_reencode_target.insert(mid.clone(), tid.clone());
                            this.open_menu = OpenMenu::None;
                            cx.notify();
                        },
                        cx,
                    ));
                }
                if !customs.is_empty() {
                    menu = menu.child(self.dropdown_group_header("Custom models"));
                    for tg in customs {
                        let mid = memo_id.to_string();
                        let tid = tg.id.clone();
                        let active = selected_target_id == tid;
                        menu = menu.child(self.dropdown_option(
                            format!("hist-mod-opt-{memo_id}-{}", tg.id),
                            format!("{} ({})", tg.label, tg.model),
                            active,
                            move |this, cx| {
                                this.history_reencode_target.insert(mid.clone(), tid.clone());
                                this.open_menu = OpenMenu::None;
                                cx.notify();
                            },
                            cx,
                        ));
                    }
                }

                d.child(deferred(
                    anchored()
                        .anchor(Corner::TopLeft)
                        .offset(point(px(0.0), px(4.0)))
                        .snap_to_window()
                        .child(menu),
                ))
            })
    }

    // -----------------------------------------------------------------------
    // Profiles View — Clean Master-Detail Layout (Left Slim List + Right Detail)

    fn render_profiles_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let all = self.workspace.all_profiles();
        let builtins: Vec<_> = all.iter().filter(|p| p.builtin).cloned().collect();
        let customs: Vec<_> = all.iter().filter(|p| !p.builtin).cloned().collect();
        let show_form = self.creating_profile || self.editing_profile_id.is_some();

        let selected_profile = self
            .workspace
            .find_profile(&self.selected_profile_detail_id)
            .or_else(|| all.into_iter().next());

        let render_sidebar_row = |profile: crate::core::ScribeProfile, cx: &mut Context<Self>| {
            let pid = profile.id.clone();
            let is_selected = !show_form && self.selected_profile_detail_id == pid;
            let custom_model_tag = profile
                .default_target
                .as_deref()
                .and_then(|tid| self.workspace.find_target(tid))
                .map(|tg| tg.model);

            div()
                .id(SharedString::from(format!("prof-list-row-{pid}")))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(if is_selected {
                    t.brand_border
                } else {
                    gpui::transparent_black()
                })
                .bg(if is_selected {
                    t.brand_tint
                } else {
                    gpui::transparent_black()
                })
                .text_color(if is_selected { t.text } else { t.muted })
                .text_size(rems(0.84))
                .font_weight(if is_selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .cursor_pointer()
                .hover(move |s| s.text_color(t.text).bg(t.raised))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(7.0))
                        .min_w_0()
                        .child(
                            div()
                                .w(px(3.0))
                                .h(px(13.0))
                                .rounded(px(2.0))
                                .flex_shrink_0()
                                .bg(if is_selected {
                                    t.brand
                                } else {
                                    gpui::transparent_black()
                                }),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(profile.label),
                        ),
                )
                .when_some(custom_model_tag, |row, tag| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono_font_family())
                            .text_size(rems(0.66))
                            .text_color(t.muted)
                            .child(tag),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_menu = OpenMenu::None;
                    this.workspace.clear_error();
                    this.creating_profile = false;
                    this.editing_profile_id = None;
                    this.selected_profile_detail_id = pid.clone();
                    cx.notify();
                }))
                .into_any_element()
        };

        let builtin_rows: Vec<AnyElement> = builtins
            .into_iter()
            .map(|p| render_sidebar_row(p, cx))
            .collect();
        let custom_rows: Vec<AnyElement> = customs
            .into_iter()
            .map(|p| render_sidebar_row(p, cx))
            .collect();

        let right_pane: AnyElement = if show_form {
            self.render_profile_editor_panel(cx).into_any_element()
        } else if let Some(profile) = selected_profile {
            self.render_profile_detail_panel(&profile, cx)
                .into_any_element()
        } else {
            div()
                .text_size(rems(0.88))
                .text_color(t.muted)
                .child("Select a profile from the sidebar.")
                .into_any_element()
        };

        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded(px(14.0))
            .overflow_hidden()
            .border_1()
            .border_color(t.border)
            .bg(t.glass)
            .shadow(t.glass_shadow())
            // Left Pane: Slim Liquid Glass Profile Sidebar (~250px)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(px(250.0))
                    .flex_shrink_0()
                    .min_h_0()
                    .border_r_1()
                    .border_color(t.border)
                    .bg(t.surface)
                    // Sidebar header: Profiles + icon-only + button
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(14.0))
                            .py(px(12.0))
                            .border_b_1()
                            .border_color(t.border)
                            .child(
                                div()
                                    .text_size(rems(1.02))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child("Profiles"),
                            )
                            .child(self.icon_button(
                                "btn-new-profile",
                                Icon::Plus,
                                "New profile",
                                None,
                                ButtonKind::Primary,
                                false,
                                false,
                                |this, _, _, cx| this.begin_create_profile(cx),
                                cx,
                            )),
                    )
                    // Scrollable grouped list
                    .child(
                        div()
                            .id("profiles-sidebar-scroll")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p(px(10.0))
                            .gap(px(3.0))
                            .child(
                                div()
                                    .px(px(10.0))
                                    .pt(px(2.0))
                                    .pb(px(3.0))
                                    .font_family(mono_font_family())
                                    .text_size(rems(0.68))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.brand_text)
                                    .child("BUILT-IN"),
                            )
                            .children(builtin_rows)
                            .when(!custom_rows.is_empty(), |col| {
                                col.child(
                                    div()
                                        .px(px(10.0))
                                        .pt(px(12.0))
                                        .pb(px(3.0))
                                        .font_family(mono_font_family())
                                        .text_size(rems(0.68))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(t.brand_text)
                                        .child("CUSTOM"),
                                )
                                .children(custom_rows)
                            }),
                    ),
            )
            // Right Pane: Focused Single-Profile Detail / Editor
            .child(
                div()
                    .id("profiles-detail-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(20.0))
                    .gap(px(14.0))
                    .when_some(self.workspace.last_error.clone(), |d, err| {
                        d.child(
                            div()
                                .p(px(10.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(t.warn_border)
                                .bg(t.bg)
                                .text_size(rems(0.84))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.warn)
                                .child(format!("\u{26a0} {err}")),
                        )
                    })
                    .child(right_pane),
            )
    }

    fn render_profile_detail_panel(
        &self,
        profile: &crate::core::ScribeProfile,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let pid = profile.id.clone();
        let use_id = profile.id.clone();
        let dup_id = profile.id.clone();
        let edit_id = profile.id.clone();
        let del_id = profile.id.clone();
        let prompt_for_copy = profile.prompt.clone();
        let prompt_flash_key = format!("prof-prompt-{pid}");
        let prompt_flash_key_cb = prompt_flash_key.clone();

        let is_compose_active = self.workspace.active_memo().selected_profile_id == pid;
        let target_label = self.target_display_label(profile.default_target.as_deref());

        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            // Header row: Name + Built-in/Custom pill + Actions
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .pb(px(12.0))
                    .border_b_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(rems(1.30))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(profile.label.clone()),
                            )
                            .child(self.pill(
                                if profile.builtin { "Built-in" } else { "Custom" },
                                if profile.builtin {
                                    PillTone::Neutral
                                } else {
                                    PillTone::Brand
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(self.button(
                                format!("btn-use-prof-{use_id}"),
                                if is_compose_active {
                                    "Active in Compose"
                                } else {
                                    "Use in Compose"
                                },
                                None,
                                None,
                                ButtonKind::Primary,
                                true,
                                false,
                                move |this, _, _, cx| {
                                    this.workspace.select_profile(&use_id, unix_now_ms());
                                    this.active_tab = WorkspaceTab::Compose;
                                    this.persist_settings();
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.button(
                                format!("btn-dup-prof-{dup_id}"),
                                "Duplicate",
                                None,
                                None,
                                ButtonKind::Default,
                                true,
                                false,
                                move |this, _, _, cx| {
                                    if let Ok(dup) = this.workspace.duplicate_profile(&dup_id) {
                                        let local_id = dup.id.clone();
                                        this.selected_profile_detail_id = local_id.clone();
                                        if let Some((client, session_gen)) =
                                            this.active_remote_client()
                                        {
                                            let label = dup.label;
                                            let desc = dup.description;
                                            let prompt = dup.prompt;
                                            let target = dup.default_target;
                                            cx.spawn(async move |weak, cx| {
                                                let res = cx
                                                    .background_executor()
                                                    .spawn(async move {
                                                        client.create_profile(
                                                            &label,
                                                            &desc,
                                                            &prompt,
                                                            target.as_deref(),
                                                        )
                                                    })
                                                    .await;
                                                let _ = weak.update(cx, |this, cx| {
                                                    if this.remote_session_gen != session_gen {
                                                        return;
                                                    }
                                                    match res {
                                                        Ok(remote_prof) => {
                                                            this.workspace.rekey_custom_profile(
                                                                &local_id,
                                                                remote_prof.id.clone(),
                                                            );
                                                            if this.selected_profile_detail_id
                                                                == local_id
                                                            {
                                                                this.selected_profile_detail_id =
                                                                    remote_prof.id;
                                                            }
                                                            this.persist_settings();
                                                        }
                                                        Err(err) => {
                                                            this.workspace.last_error = Some(
                                                                err.user_message().to_string(),
                                                            );
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            })
                                            .detach();
                                        }
                                    }
                                    cx.notify();
                                },
                                cx,
                            ))
                            .when(!profile.builtin, |row| {
                                row.child(self.icon_button(
                                    format!("btn-edit-prof-{edit_id}"),
                                    Icon::Edit,
                                    "Edit profile",
                                    None,
                                    ButtonKind::Default,
                                    false,
                                    false,
                                    move |this, _, _, cx| this.begin_edit_profile(&edit_id, cx),
                                    cx,
                                ))
                                .child(self.icon_button(
                                    format!("btn-del-prof-{del_id}"),
                                    Icon::Trash,
                                    "Delete profile",
                                    None,
                                    ButtonKind::Danger,
                                    false,
                                    false,
                                    move |this, _, _, cx| {
                                        this.delete_profile_with_sync(&del_id, cx);
                                    },
                                    cx,
                                ))
                            }),
                    ),
            )
            // Description
            .child(
                div()
                    .text_size(rems(0.92))
                    .text_color(t.muted)
                    .child(profile.description.clone()),
            )
            // Default model card (editable for BOTH built-in & custom profiles)
            .child(
                self.settings_card("Default model", None)
                    .child(
                        div()
                            .text_size(rems(0.82))
                            .text_color(t.muted)
                            .child("Automatically selected when you pick this profile in Compose or History. You can still override per run."),
                    )
                    .child(self.render_profile_detail_target_picker(
                        &pid,
                        profile.default_target.as_deref(),
                        &target_label,
                        cx,
                    )),
            )
            // Read-only Prompt card with Copy icon button
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(16.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.bg)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .font_family(mono_font_family())
                                            .text_size(rems(0.72))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(t.brand_text)
                                            .child("REWRITE PROMPT"),
                                    )
                                    .when(profile.builtin, |row| {
                                        row.child(self.pill("Read-only", PillTone::Neutral))
                                    }),
                            )
                            .child(self.icon_button(
                                format!("btn-copy-prompt-{pid}"),
                                if self.is_copied_flash(&prompt_flash_key) {
                                    Icon::Check
                                } else {
                                    Icon::Copy
                                },
                                "Copy prompt",
                                None,
                                ButtonKind::Subtle,
                                self.is_copied_flash(&prompt_flash_key),
                                false,
                                move |this, _, _, cx| {
                                    this.copy_text_to_clipboard(prompt_for_copy.clone(), cx);
                                    this.flash_copied(prompt_flash_key_cb.clone(), cx);
                                },
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(t.border)
                            .bg(t.surface)
                            .font_family(mono_font_family())
                            .text_size(rems(0.80))
                            .line_height(rems(1.45))
                            .text_color(t.text)
                            .child(profile.prompt.clone()),
                    ),
            )
    }

    fn render_profile_editor_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let creating = self.creating_profile;
        let form_target_label =
            self.target_display_label(self.profile_form_default_target.as_deref());

        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .text_size(rems(1.25))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(if creating {
                        "New profile"
                    } else {
                        "Edit profile"
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .p(px(16.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(t.border_strong)
                    .bg(t.bg)
                    .child(
                        div()
                            .grid()
                            .grid_cols(2)
                            .gap(px(10.0))
                            .child(self.form_field(
                                "Profile name",
                                self.profile_label_input.clone(),
                            ))
                            .child(self.form_field(
                                "Short description",
                                self.profile_desc_input.clone(),
                            )),
                    )
                    .child(self.render_profile_form_target_picker(&form_target_label, cx))
                    .child(self.form_field(
                        "Rewrite instructions",
                        self.profile_prompt_input.clone(),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(self.button(
                                "btn-save-profile",
                                if creating { "Save profile" } else { "Update profile" },
                                None,
                                None,
                                ButtonKind::Primary,
                                false,
                                false,
                                |this, _, _, cx| this.submit_profile_form(cx),
                                cx,
                            ))
                            .child(self.button(
                                "btn-cancel-profile",
                                "Cancel",
                                None,
                                None,
                                ButtonKind::Default,
                                false,
                                false,
                                |this, _, _, cx| {
                                    this.workspace.clear_error();
                                    this.creating_profile = false;
                                    this.editing_profile_id = None;
                                    cx.notify();
                                },
                                cx,
                            )),
                    ),
            )
    }

    fn render_profile_detail_target_picker(
        &self,
        profile_id: &str,
        current_target: Option<&str>,
        label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let is_open = self.open_menu == OpenMenu::ProfileDetailTarget;
        let all_targets = self.workspace.all_targets();
        let app_default_label = format!("App default ({})", self.workspace.default_target().model);

        div()
            .relative()
            .w(px(280.0))
            .child(
                div()
                    .id("prof-detail-tg-trig")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if is_open { t.link } else { t.border_strong })
                    .bg(t.surface)
                    .text_color(t.text)
                    .text_size(rems(0.84))
                    .cursor_pointer()
                    .hover(move |s| s.border_color(t.link))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label.to_string()),
                    )
                    .child(div().text_color(t.muted).text_size(rems(0.72)).child("\u{25be}"))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_menu = if this.open_menu == OpenMenu::ProfileDetailTarget {
                            OpenMenu::None
                        } else {
                            OpenMenu::ProfileDetailTarget
                        };
                        cx.notify();
                    })),
            )
            .when(is_open, |d| {
                let pid_default = profile_id.to_string();
                let mut menu = div()
                    .id("prof-detail-tg-menu")
                    .occlude()
                    .flex()
                    .flex_col()
                    .w(px(280.0))
                    .max_h(px(260.0))
                    .overflow_y_scroll()
                    .p(px(5.0))
                    .gap(px(2.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(t.border_strong)
                    .bg(t.popover_bg)
                    .shadow(t.popover_shadow());

                menu = menu.child(self.dropdown_option(
                    "prof-detail-tg-opt-default",
                    app_default_label,
                    current_target.is_none(),
                    move |this, cx| {
                        this.open_menu = OpenMenu::None;
                        this.set_profile_target_with_sync(&pid_default, None, cx);
                    },
                    cx,
                ));

                for tg in all_targets {
                    let pid_opt = profile_id.to_string();
                    let tid = tg.id.clone();
                    let active = current_target == Some(tid.as_str());
                    menu = menu.child(self.dropdown_option(
                        format!("prof-detail-tg-opt-{}", tg.id),
                        format!("{} ({})", tg.label, tg.model),
                        active,
                        move |this, cx| {
                            this.open_menu = OpenMenu::None;
                            this.set_profile_target_with_sync(&pid_opt, Some(tid.clone()), cx);
                        },
                        cx,
                    ));
                }

                d.child(deferred(
                    anchored()
                        .anchor(Corner::TopLeft)
                        .offset(point(px(0.0), px(4.0)))
                        .snap_to_window()
                        .child(menu),
                ))
            })
    }

    fn render_profile_form_target_picker(
        &self,
        label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let is_open = self.open_menu == OpenMenu::ProfileFormTarget;
        let current_target = self.profile_form_default_target.as_deref();
        let all_targets = self.workspace.all_targets();
        let app_default_label = format!("App default ({})", self.workspace.default_target().model);

        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(rems(0.75))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.muted)
                    .child("Default model"),
            )
            .child(
                div()
                    .relative()
                    .w(px(280.0))
                    .child(
                        div()
                            .id("prof-form-tg-trig")
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(if is_open { t.link } else { t.border_strong })
                            .bg(t.bg)
                            .text_color(t.text)
                            .text_size(rems(0.84))
                            .cursor_pointer()
                            .hover(move |s| s.border_color(t.link))
                            .child(label.to_string())
                            .child(div().text_color(t.muted).text_size(rems(0.72)).child("\u{25be}"))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_menu = if this.open_menu == OpenMenu::ProfileFormTarget {
                                    OpenMenu::None
                                } else {
                                    OpenMenu::ProfileFormTarget
                                };
                                cx.notify();
                            })),
                    )
                    .when(is_open, |d| {
                        let mut menu = div()
                            .id("prof-form-tg-menu")
                            .occlude()
                            .flex()
                            .flex_col()
                            .w(px(280.0))
                            .max_h(px(240.0))
                            .overflow_y_scroll()
                            .p(px(5.0))
                            .gap(px(2.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(t.border_strong)
                            .bg(t.popover_bg)
                            .shadow(t.popover_shadow());

                        menu = menu.child(self.dropdown_option(
                            "prof-form-tg-default",
                            app_default_label,
                            current_target.is_none(),
                            |this, cx| {
                                this.profile_form_default_target = None;
                                this.open_menu = OpenMenu::None;
                                cx.notify();
                            },
                            cx,
                        ));

                        for tg in all_targets {
                            let tid = tg.id.clone();
                            let active = current_target == Some(tid.as_str());
                            menu = menu.child(self.dropdown_option(
                                format!("prof-form-tg-{}", tg.id),
                                format!("{} ({})", tg.label, tg.model),
                                active,
                                move |this, cx| {
                                    this.profile_form_default_target = Some(tid.clone());
                                    this.open_menu = OpenMenu::None;
                                    cx.notify();
                                },
                                cx,
                            ));
                        }

                        d.child(deferred(
                            anchored()
                                .anchor(Corner::TopLeft)
                                .offset(point(px(0.0), px(4.0)))
                                .snap_to_window()
                                .child(menu),
                        ))
                    }),
            )
    }

    // -----------------------------------------------------------------------
    // Two-Pane macOS / Antigravity Settings View with Crisp Vector Icons

    fn render_settings_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();

        let sidebar_item = |id: &'static str,
                            glyph: Icon,
                            label: &'static str,
                            section: SettingsSection,
                            cx: &mut Context<Self>| {
            let selected = self.settings_section == section;
            let icon_color = if selected { t.brand_text } else { t.muted };
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(if selected {
                    t.brand_border
                } else {
                    gpui::transparent_black()
                })
                .bg(if selected {
                    t.brand_tint
                } else {
                    gpui::transparent_black()
                })
                .text_color(if selected { t.text } else { t.muted })
                .text_size(rems(0.86))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .cursor_pointer()
                .hover(move |s| s.text_color(t.text).bg(t.raised))
                .child(
                    div()
                        .w(px(3.0))
                        .h(px(14.0))
                        .rounded(px(2.0))
                        .bg(if selected {
                            t.brand
                        } else {
                            gpui::transparent_black()
                        }),
                )
                .child(icon(glyph, 14.5, icon_color))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_menu = OpenMenu::None;
                    this.workspace.clear_error();
                    if this.settings_section != section {
                        this.close_keychain_panel(cx);
                    }
                    this.settings_section = section;
                    cx.notify();
                }))
        };

        let detail_panel: AnyElement = match self.settings_section {
            SettingsSection::General => self.render_settings_general(cx).into_any_element(),
            SettingsSection::Models => self.render_settings_models(cx).into_any_element(),
            SettingsSection::Display => self.render_settings_display(cx).into_any_element(),
            SettingsSection::About => self.render_settings_about().into_any_element(),
        };

        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded(px(14.0))
            .overflow_hidden()
            .border_1()
            .border_color(t.border)
            .bg(t.glass)
            .shadow(t.glass_shadow())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .w(px(196.0))
                    .flex_shrink_0()
                    .p(px(14.0))
                    .border_r_1()
                    .border_color(t.border)
                    .bg(t.surface)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .px(px(10.0))
                                    .pb(px(6.0))
                                    .font_family(mono_font_family())
                                    .text_size(rems(0.70))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.brand_text)
                                    .child("SETTINGS"),
                            )
                            .child(sidebar_item(
                                "settings-nav-general",
                                Icon::Sliders,
                                "General",
                                SettingsSection::General,
                                cx,
                            ))
                            .child(sidebar_item(
                                "settings-nav-models",
                                Icon::Cpu,
                                "Models",
                                SettingsSection::Models,
                                cx,
                            ))
                            .child(sidebar_item(
                                "settings-nav-display",
                                Icon::Sun,
                                "Display",
                                SettingsSection::Display,
                                cx,
                            ))
                            .child(sidebar_item(
                                "settings-nav-about",
                                Icon::Info,
                                "About",
                                SettingsSection::About,
                                cx,
                            )),
                    )
                    .child(
                        div().pt(px(12.0)).border_t_1().border_color(t.border).child(
                            self.button(
                                "btn-settings-done",
                                "Back to Compose",
                                None,
                                None,
                                ButtonKind::Default,
                                true,
                                false,
                                |this, _, _, cx| {
                                    this.close_keychain_panel(cx);
                                    this.active_tab = WorkspaceTab::Compose;
                                    cx.notify();
                                },
                                cx,
                            ),
                        ),
                    ),
            )
            .child(
                div()
                    .id("settings-detail-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(20.0))
                    .gap(px(14.0))
                    .when_some(self.workspace.last_error.clone(), |d, err| {
                        d.child(
                            div()
                                .p(px(10.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(t.warn_border)
                                .bg(t.bg)
                                .text_size(rems(0.84))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.warn)
                                .child(format!("\u{26a0} {err}")),
                        )
                    })
                    .child(detail_panel),
            )
    }

    fn settings_card(&self, title: &'static str, right_badge: Option<Div>) -> Div {
        let t = self.theme();
        div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(t.border)
            .bg(t.bg)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(rems(1.00))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(title),
                    )
                    .when_some(right_badge, |head, badge| head.child(badge)),
            )
    }

    fn render_settings_general(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let conn = &self.workspace.connection_status;
        let is_connecting = matches!(conn, RemoteConnectionStatus::Connecting { .. });
        let is_connected = conn.is_connected();

        let (conn_pill_label, conn_pill_tone) = match conn {
            RemoteConnectionStatus::Offline => ("Offline", PillTone::Neutral),
            RemoteConnectionStatus::Connecting { .. } => ("Connecting\u{2026}", PillTone::Brand),
            RemoteConnectionStatus::Connected { .. } => ("Connected", PillTone::Brand),
            RemoteConnectionStatus::Error { .. } => ("Connection error", PillTone::Warn),
        };

        let shortcut_row = |keys: &'static str, desc: &'static str| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .py(px(6.0))
                .border_b_1()
                .border_color(t.border)
                .child(div().text_size(rems(0.85)).text_color(t.text).child(desc))
                .child(self.pill(keys, PillTone::Neutral))
        };

        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .text_size(rems(1.25))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("General"),
            )
            .child(
                self.settings_card(
                    "Anvil Scribe server",
                    Some(self.pill(conn_pill_label, conn_pill_tone)),
                )
                .child(
                    div()
                        .text_size(rems(0.84))
                        .text_color(t.muted)
                        .child("Starts offline with synthetic fixtures. Switch to Anvil Scribe server and click Connect to sync targets, profiles, and memos over HTTPS or loopback HTTP."),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(self.button(
                            "btn-mode-offline",
                            "Offline synthetic fixture",
                            None,
                            None,
                            if self.draft_conn_mode == ConnectionMode::Offline && !is_connected {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Default
                            },
                            true,
                            false,
                            |this, _, _, cx| {
                                this.disconnect_remote(cx);
                            },
                            cx,
                        ))
                        .child(self.button(
                            "btn-mode-scribe",
                            "Anvil Scribe server",
                            None,
                            None,
                            if self.draft_conn_mode == ConnectionMode::Scribe || is_connected {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Default
                            },
                            true,
                            is_connecting,
                            |this, _, _, cx| {
                                this.draft_conn_mode = ConnectionMode::Scribe;
                                cx.notify();
                            },
                            cx,
                        )),
                )
                .child(self.form_field("Server URL", self.server_url_input.clone()))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_end()
                        .gap(px(8.0))
                        .child(
                            div().flex_1().child(self.form_field(
                                "Auth key reference (optional)",
                                self.server_auth_ref_input.clone(),
                            )),
                        )
                        .child(self.button(
                            "btn-general-keychain",
                            "Keychain\u{2026}",
                            None,
                            None,
                            ButtonKind::Default,
                            true,
                            false,
                            |this, _, _, cx| {
                                let cur = this.server_auth_ref_input.read(cx).text().to_string();
                                this.open_keychain_panel(cur, cx);
                            },
                            cx,
                        )),
                )
                .child({
                    let has_valid_server_url =
                        !self.snapshot_persisted_settings().server_url.is_empty();
                    let auto_connect_on = self.auto_connect_on_launch && has_valid_server_url;
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .pt(px(2.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(rems(0.84))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child("Auto-connect on launch"),
                                )
                                .child(
                                    div()
                                        .text_size(rems(0.75))
                                        .text_color(t.muted)
                                        .child(if has_valid_server_url {
                                            "Off by default. When enabled, reconnects to your saved Scribe server on launch."
                                        } else {
                                            "Enter a valid Scribe server URL above before enabling auto-connect on launch."
                                        }),
                                ),
                        )
                        .child(self.button(
                            "btn-auto-connect-toggle",
                            if auto_connect_on { "On" } else { "Off" },
                            None,
                            None,
                            if auto_connect_on {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Default
                            },
                            true,
                            !(has_valid_server_url || self.auto_connect_on_launch),
                            |this, _, _, cx| {
                                this.auto_connect_on_launch = !this.auto_connect_on_launch;
                                let clean = this.snapshot_persisted_settings().sanitized();
                                this.auto_connect_on_launch = clean.auto_connect_on_launch;
                                this.persist_settings();
                                cx.notify();
                            },
                            cx,
                        ))
                })
                .when_some(conn.connected_url().map(str::to_string), |card, url| {
                    card.child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(rems(0.75))
                            .text_color(t.good)
                            .child(format!("\u{2713} Connected to {url}")),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .when(!is_connected, |row| {
                            row.child(self.button(
                                "btn-connect-server",
                                if is_connecting {
                                    "Connecting\u{2026}"
                                } else {
                                    "Connect"
                                },
                                None,
                                None,
                                ButtonKind::Primary,
                                true,
                                is_connecting || self.workspace.workspace_locked(),
                                |this, _, _, cx| {
                                    this.connect_or_sync_remote(cx);
                                },
                                cx,
                            ))
                        })
                        .when(is_connected, |row| {
                            row.child(self.button(
                                "btn-sync-now",
                                "Sync now",
                                Some(Icon::Refresh),
                                None,
                                ButtonKind::Primary,
                                true,
                                is_connecting || self.workspace.workspace_locked(),
                                |this, _, _, cx| {
                                    this.connect_or_sync_remote(cx);
                                },
                                cx,
                            ))
                            .child(self.button(
                                "btn-disconnect-server",
                                "Disconnect",
                                None,
                                None,
                                ButtonKind::Default,
                                true,
                                false,
                                |this, _, _, cx| {
                                    this.disconnect_remote(cx);
                                },
                                cx,
                            ))
                        }),
                ),
            )
            .when(self.keychain_panel_open, |col| {
                col.child(self.render_keychain_panel("general", cx))
            })
            .child(
                self.settings_card("Keyboard shortcuts", None)
                    .child(shortcut_row(
                        "\u{2318}\u{21b5} / Ctrl+\u{21b5}",
                        "Rewrite in Compose",
                    ))
                    .child(shortcut_row(
                        "\u{2318}\u{21e7}C / Ctrl+Shift+C",
                        "Copy active Notebook page",
                    ))
                    .child(shortcut_row("\u{2318}N / Ctrl+N", "New memo"))
                    .child(shortcut_row("\u{2318}R / Ctrl+R", "Record / Stop"))
                    .child(shortcut_row("\u{2318}I / Ctrl+I", "Import audio file"))
                    .child(shortcut_row(
                        "\u{2318}1 / \u{2318}2 / \u{2318}3",
                        "Switch Compose / History / Profiles",
                    ))
                    .child(shortcut_row("\u{2318}, / Ctrl+,", "Open Settings"))
                    .child(shortcut_row(
                        "\u{2318}= / \u{2318}- / \u{2318}0",
                        "Zoom in / out / reset text size",
                    ))
                    .child(shortcut_row("Esc", "Dismiss open dropdown menu"))
                    .child(shortcut_row("\u{2318}Q / Ctrl+Q", "Quit Anvil Scribe")),
            )
    }

    fn render_keychain_panel(&self, scope: &'static str, cx: &mut Context<Self>) -> Div {
        let t = self.theme();
        let supported = keychain::is_supported();
        let pill_label = if supported {
            "macOS Keychain"
        } else {
            "macOS only"
        };

        self.settings_card(
            "OS Keychain credential",
            Some(self.pill(
                pill_label,
                if supported {
                    PillTone::Brand
                } else {
                    PillTone::Neutral
                },
            )),
        )
        .child(
            div()
                .text_size(rems(0.80))
                .text_color(t.muted)
                .child("Secrets are stored directly in your OS Keychain under com.fakoli.anvil-scribe and cleared from this field immediately after saving. Only the non-secret reference label is kept in app settings."),
        )
        .child(
            div()
                .grid()
                .grid_cols(2)
                .gap(px(10.0))
                .child(self.form_field(
                    "Reference label (non-secret)",
                    self.keychain_ref_input.clone(),
                ))
                .child(self.form_field(
                    "Secret value (masked)",
                    self.keychain_secret_input.clone(),
                )),
        )
        .when_some(self.keychain_feedback.clone(), |card, (tone, msg)| {
            card.child(
                div()
                    .text_size(rems(0.80))
                    .text_color(self.status_color(tone))
                    .child(msg),
            )
        })
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(self.button(
                    format!("btn-kc-save-{scope}"),
                    "Save to Keychain",
                    None,
                    None,
                    ButtonKind::Primary,
                    true,
                    !supported,
                    |this, _, _, cx| this.save_keychain_secret(cx),
                    cx,
                ))
                .child(self.button(
                    format!("btn-kc-clear-{scope}"),
                    "Clear from Keychain",
                    None,
                    None,
                    ButtonKind::Danger,
                    true,
                    !supported,
                    |this, _, _, cx| this.clear_keychain_secret(cx),
                    cx,
                ))
                .child(self.button(
                    format!("btn-kc-close-{scope}"),
                    "Close",
                    None,
                    None,
                    ButtonKind::Default,
                    true,
                    false,
                    |this, _, _, cx| this.close_keychain_panel(cx),
                    cx,
                )),
        )
    }

    fn render_settings_models(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let settings = &self.workspace.settings;
        let default_target = self.workspace.default_target();
        let targets = self.workspace.all_targets();

        let target_cards: Vec<AnyElement> = targets
            .into_iter()
            .map(|target| {
                let is_default = settings.default_target_id == target.id;
                let use_id = target.id.clone();
                let del_id = target.id.clone();
                let kc_id = target.id.clone();
                let cred_ref_for_kc = target.credential_ref.clone();
                let has_cred_ref = !target.builtin && !target.credential_ref.is_empty();
                let desc = if target.endpoint_url.is_empty() {
                    target.detail
                } else {
                    format!("{} \u{00b7} {}", target.detail, target.endpoint_url)
                };
                let badge = if target.builtin {
                    "Anvil Serving".to_string()
                } else if !target.credential_ref.is_empty() {
                    format!("Custom \u{00b7} {}", target.credential_ref)
                } else {
                    "Custom".to_string()
                };

                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(13.0))
                    .rounded(px(9.0))
                    .border_1()
                    .border_color(if is_default { t.brand } else { t.border })
                    .bg(if is_default { t.brand_tint } else { t.surface })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(rems(0.92))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.text)
                                    .child(target.label),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(4.0))
                                    .child(self.pill(target.model, PillTone::Neutral))
                                    .child(self.pill(
                                        badge,
                                        if target.builtin {
                                            PillTone::Neutral
                                        } else {
                                            PillTone::Brand
                                        },
                                    )),
                            ),
                    )
                    .child(div().text_size(rems(0.82)).text_color(t.muted).child(desc))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(self.button(
                                format!("btn-use-target-{use_id}"),
                                if is_default {
                                    "App default"
                                } else {
                                    "Set as default"
                                },
                                None,
                                None,
                                if is_default {
                                    ButtonKind::Primary
                                } else {
                                    ButtonKind::Default
                                },
                                true,
                                false,
                                move |this, _, _, cx| {
                                    this.workspace.select_default_target(&use_id);
                                    this.persist_settings();
                                    cx.notify();
                                },
                                cx,
                            ))
                            .when(has_cred_ref, |row| {
                                row.child(self.button(
                                    format!("btn-kc-target-{kc_id}"),
                                    "Keychain\u{2026}",
                                    None,
                                    None,
                                    ButtonKind::Default,
                                    true,
                                    false,
                                    move |this, _, _, cx| {
                                        this.open_keychain_panel(cred_ref_for_kc.clone(), cx);
                                    },
                                    cx,
                                ))
                            })
                            .when(!target.builtin, |row| {
                                row.child(self.icon_button(
                                    format!("btn-del-target-{del_id}"),
                                    Icon::Trash,
                                    "Delete custom model",
                                    None,
                                    ButtonKind::Danger,
                                    false,
                                    false,
                                    move |this, _, _, cx| {
                                        if this.workspace.delete_custom_target(&del_id).is_ok() {
                                            this.persist_settings();
                                        }
                                        cx.notify();
                                    },
                                    cx,
                                ))
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(rems(1.25))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child("Models"),
                    )
                    .child(self.button(
                        "btn-add-model",
                        "Add model",
                        Some(Icon::Plus),
                        None,
                        ButtonKind::Primary,
                        true,
                        false,
                        |this, _, _, cx| this.begin_add_model(cx),
                        cx,
                    )),
            )
            .child(
                self.settings_card(
                    "Default model",
                    Some(self.pill(
                        format!("{} ({})", default_target.label, default_target.model),
                        PillTone::Brand,
                    )),
                )
                .child(
                    div()
                        .text_size(rems(0.84))
                        .text_color(t.muted)
                        .child("Used by Freeform and any profile without its own default model. Configure per-profile defaults in the Profiles tab."),
                ),
            )
            .when(self.adding_model, |col| {
                col.child(
                    self.settings_card("Add custom model", None)
                        .child(
                            div()
                                .grid()
                                .grid_cols(2)
                                .gap(px(10.0))
                                .child(self.form_field(
                                    "Display name",
                                    self.model_label_input.clone(),
                                ))
                                .child(self.form_field(
                                    "Model ID",
                                    self.model_id_input.clone(),
                                ))
                                .child(self.form_field(
                                    "Endpoint URL",
                                    self.model_endpoint_input.clone(),
                                ))
                                .child(self.form_field(
                                    "Credential ref (optional, non-secret)",
                                    self.model_cred_ref_input.clone(),
                                )),
                        )
                        .child(self.form_field(
                            "Notes (optional)",
                            self.model_detail_input.clone(),
                        ))
                        .child(
                            div()
                                .text_size(rems(0.75))
                                .text_color(t.muted)
                                .child("Use a keychain or secret-store reference label (e.g. keychain:my-provider). Raw API keys and Bearer tokens are rejected."),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(self.button(
                                    "btn-save-model",
                                    "Save model",
                                    None,
                                    None,
                                    ButtonKind::Primary,
                                    true,
                                    false,
                                    |this, _, _, cx| this.submit_model_form(cx),
                                    cx,
                                ))
                                .child(self.button(
                                    "btn-model-form-keychain",
                                    "Keychain\u{2026}",
                                    None,
                                    None,
                                    ButtonKind::Default,
                                    true,
                                    false,
                                    |this, _, _, cx| {
                                        let cur =
                                            this.model_cred_ref_input.read(cx).text().to_string();
                                        let fallback = if cur.trim().is_empty() {
                                            "keychain:my-provider".to_string()
                                        } else {
                                            cur
                                        };
                                        this.open_keychain_panel(fallback, cx);
                                    },
                                    cx,
                                ))
                                .child(self.button(
                                    "btn-cancel-model",
                                    "Cancel",
                                    None,
                                    None,
                                    ButtonKind::Default,
                                    true,
                                    false,
                                    |this, _, _, cx| {
                                        this.workspace.clear_error();
                                        this.adding_model = false;
                                        cx.notify();
                                    },
                                    cx,
                                )),
                        ),
                )
            })
            .when(self.keychain_panel_open, |col| {
                col.child(self.render_keychain_panel("models", cx))
            })
            .child(
                self.settings_card("Available targets", None)
                    .child(div().grid().grid_cols(2).gap(px(10.0)).children(target_cards)),
            )
    }

    fn render_settings_display(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let scale_pct = (TEXT_SCALES[self.scale_index] * 100.0).round() as u32;
        let at_smallest = self.scale_index == 0;
        let at_largest = self.scale_index + 1 >= TEXT_SCALES.len();

        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .text_size(rems(1.25))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("Display"),
            )
            .child(
                self.settings_card(
                    "Theme",
                    Some(self.pill(
                        match self.theme_mode {
                            ThemeMode::Dark => "Dark",
                            ThemeMode::Light => "Light",
                        },
                        PillTone::Brand,
                    )),
                )
                .child(
                    div()
                        .text_size(rems(0.84))
                        .text_color(t.muted)
                        .child("Switch between Anvil obsidian dark mode and crisp warm ivory light mode."),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(self.button(
                            "btn-theme-dark",
                            "Dark",
                            None,
                            None,
                            if self.theme_mode == ThemeMode::Dark {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Default
                            },
                            false,
                            false,
                            |this, _, _, cx| this.set_theme_mode(ThemeMode::Dark, cx),
                            cx,
                        ))
                        .child(self.button(
                            "btn-theme-light",
                            "Light",
                            None,
                            None,
                            if self.theme_mode == ThemeMode::Light {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Default
                            },
                            false,
                            false,
                            |this, _, _, cx| this.set_theme_mode(ThemeMode::Light, cx),
                            cx,
                        )),
                ),
            )
            .child(
                self.settings_card(
                    "Text scale",
                    Some(self.pill(format!("{scale_pct}%"), PillTone::Neutral)),
                )
                .child(
                    div()
                        .text_size(rems(0.84))
                        .text_color(t.muted)
                        .child("Scale typography cleanly across editors, Notebook pages, and tables (87.5%\u{2013}200%)."),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(self.button(
                            "btn-text-dec",
                            "A\u{2212}",
                            None,
                            None,
                            ButtonKind::Default,
                            false,
                            at_smallest,
                            |this, _, window, cx| {
                                if this.scale_index > 0 {
                                    this.apply_text_scale(this.scale_index - 1, window, cx);
                                }
                            },
                            cx,
                        ))
                        .child(self.button(
                            "btn-text-inc",
                            "A+",
                            None,
                            None,
                            ButtonKind::Default,
                            false,
                            at_largest,
                            |this, _, window, cx| {
                                if this.scale_index + 1 < TEXT_SCALES.len() {
                                    this.apply_text_scale(this.scale_index + 1, window, cx);
                                }
                            },
                            cx,
                        )),
                ),
            )
            .child(
                self.settings_card(
                    "Notebook paper",
                    Some(self.pill(
                        if self.ruled_paper {
                            "Ruled paper: On"
                        } else {
                            "Ruled paper: Off"
                        },
                        if self.ruled_paper {
                            PillTone::Brand
                        } else {
                            PillTone::Neutral
                        },
                    )),
                )
                .child(
                    div()
                        .text_size(rems(0.84))
                        .text_color(t.muted)
                        .child("Show faint horizontal ruled lines on the Compose Notebook writing sheet."),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(self.button(
                            "btn-ruled-on",
                            "Ruled paper",
                            None,
                            None,
                            if self.ruled_paper {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Default
                            },
                            false,
                            false,
                            |this, _, _, cx| {
                                this.ruled_paper = true;
                                this.persist_settings();
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(self.button(
                            "btn-ruled-off",
                            "Plain paper",
                            None,
                            None,
                            if !self.ruled_paper {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Default
                            },
                            false,
                            false,
                            |this, _, _, cx| {
                                this.ruled_paper = false;
                                this.persist_settings();
                                cx.notify();
                            },
                            cx,
                        )),
                ),
            )
    }

    fn render_settings_about(&self) -> impl IntoElement {
        let t = self.theme();

        #[cfg(target_os = "macos")]
        let renderer = "GPUI 0.2.2 \u{00b7} Apple Metal + Native Vibrancy";
        #[cfg(target_os = "windows")]
        let renderer = "GPUI 0.2.2 \u{00b7} DirectX";
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        let renderer = "GPUI 0.2.2 \u{00b7} Vulkan / Blade";

        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .text_size(rems(1.25))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("About"),
            )
            .child(
                self.settings_card(
                    "Anvil Scribe",
                    Some(self.pill(format!("v{}", env!("CARGO_PKG_VERSION")), PillTone::Brand)),
                )
                .child(
                    div()
                        .text_size(rems(0.86))
                        .text_color(t.text)
                        .child("Cross-platform native voice-note and editorial rewriting studio built with Rust and GPUI."),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(rems(0.76))
                        .text_color(t.muted)
                        .child(renderer),
                ),
            )
            .child(
                self.settings_card(
                    "Offline & privacy boundary",
                    Some(self.pill("Zero telemetry", PillTone::Neutral)),
                )
                .child(
                    div()
                        .text_size(rems(0.84))
                        .text_color(t.muted)
                        .child("\u{2022} Strictly offline in Phase 1: uses deterministic in-process synthetic fixtures (fixture-v1) with zero network sockets opened."),
                )
                .child(
                    div()
                        .text_size(rems(0.84))
                        .text_color(t.muted)
                        .child("\u{2022} No raw credentials stored: custom models accept only non-secret credential reference labels and reject raw key or Bearer token prefixes."),
                )
                .child(
                    div()
                        .text_size(rems(0.84))
                        .text_color(t.muted)
                        .child("\u{2022} Fail-closed provenance: memos captured from smart glasses carry permanent excluded_device_terms non-training isolation."),
                ),
            )
            .child(
                self.settings_card("License", None).child(
                    div()
                        .text_size(rems(0.84))
                        .text_color(t.muted)
                        .child("Anvil Scribe desktop studio. Powered by Rust and Zed\u{2019}s GPUI framework. See repository LICENSE and third-party notices for details."),
                ),
            )
    }

    fn form_field(&self, label: &'static str, input: Entity<TextInput>) -> Div {
        let t = self.theme();
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(rems(0.74))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.muted)
                    .child(label),
            )
            .child(input)
    }
}

impl Render for AnvilScribeApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let recording_or_uploading = self.workspace.is_recording() || self.workspace.audio_upload_in_flight;
        self.transcript_input
            .update(cx, |input, _| input.set_read_only(recording_or_uploading));
        let t = self.theme();

        #[cfg(target_os = "macos")]
        let top_padding = px(34.0);
        #[cfg(not(target_os = "macos"))]
        let top_padding = px(12.0);

        let body: AnyElement = match self.active_tab {
            WorkspaceTab::Compose => self.render_compose(window, cx).into_any_element(),
            WorkspaceTab::History => self.render_history_view(cx).into_any_element(),
            WorkspaceTab::Profiles => self.render_profiles_view(cx).into_any_element(),
            WorkspaceTab::Settings => self.render_settings_view(cx).into_any_element(),
        };

        div()
            .id("anvil-scribe-root")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_open_about))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_new_memo_action))
            .on_action(cx.listener(Self::on_toggle_record_action))
            .on_action(cx.listener(Self::on_import_audio_action))
            .on_action(cx.listener(Self::on_rewrite_action))
            .on_action(cx.listener(Self::on_copy_active_page))
            .on_action(cx.listener(Self::on_switch_compose))
            .on_action(cx.listener(Self::on_switch_history))
            .on_action(cx.listener(Self::on_switch_profiles))
            .on_action(cx.listener(Self::on_toggle_theme_action))
            .on_action(cx.listener(Self::on_zoom_in_action))
            .on_action(cx.listener(Self::on_zoom_out_action))
            .on_action(cx.listener(Self::on_zoom_reset_action))
            .on_action(cx.listener(Self::on_dismiss_overlay))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.open_menu != OpenMenu::None {
                        this.open_menu = OpenMenu::None;
                        cx.notify();
                    }
                }),
            )
            .flex()
            .flex_col()
            .size_full()
            .bg(t.window_bg)
            .text_color(t.text)
            .pt(top_padding)
            .px(px(14.0))
            .pb(px(14.0))
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .max_w(px(1440.0))
                    .mx_auto()
                    .gap(px(12.0))
                    .child(self.render_top_bar(cx))
                    .child(body),
            )
    }
}
