//! Anvil Scribe native GPUI desktop studio views (v2).
//!
//! Landscape-first studio featuring:
//! - Translucent Liquid Glass top bar (`Compose | History (N) | Profiles (N)` + `Settings`).
//! - Compose 2-side split: frosted **Source** panel (with `New`, `Delete`, transcript `Copy`/`Share`,
//!   Profile + Model dropdowns honoring per-profile defaults) beside a tactile **Notebook**
//!   with ruled paper, amber left spine margin rule, physical page-index tabs (`Profile · model`),
//!   and `Copy` / native macOS `Share` / `Re-run` / `Delete` actions.
//! - Compact collapsible **History** table with inline full transcript, per-output tabs/actions,
//!   and inline Profile + Model re-encode (`Generate`).
//! - **Profiles** gallery with inline per-profile default model selection on every built-in and
//!   custom profile (built-in prompts remain strictly read-only).
//! - Standard macOS / Antigravity two-pane **Settings** (`General`, `Models`, `Display`, `About`)
//!   with non-secret `credential_ref` validation.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, ClipboardItem, Context, Corner, Div, Entity, FocusHandle,
    Focusable, FontWeight, Hsla, IntoElement, KeyBinding, MouseButton, PathBuilder, SharedString,
    Subscription, Timer, Window, actions, anchored, canvas, deferred, div, fill, point, prelude::*,
    px, rems, size,
};

use crate::core::{
    ConnectionMode, DEFAULT_SCALE_INDEX, FIXTURE_IDENTITY, FIXTURE_LIMITS, FREEFORM_PROFILE_ID,
    ProfileInput, RouteMode, StatusTone, TEXT_SCALES, TargetInput, WorkspaceState, format_bytes,
    format_relative_time,
};
use crate::share::{ShareOutcome, share_text};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{Theme, ThemeMode};

actions!(
    anvil_scribe,
    [RewriteAction, CopyPageAction, DismissOverlay, Quit]
);

/// Registers global studio keyboard shortcuts (`⌘↵` / `Ctrl+↵`, `⌘⇧C` / `Ctrl+Shift+C`, `Esc`, `⌘Q`).
pub fn bind_studio_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-enter", RewriteAction, None),
        KeyBinding::new("ctrl-enter", RewriteAction, None),
        KeyBinding::new("cmd-shift-c", CopyPageAction, None),
        KeyBinding::new("ctrl-shift-c", CopyPageAction, None),
        KeyBinding::new("escape", DismissOverlay, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("ctrl-q", Quit, None),
    ]);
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
    ProfileCardTarget(String),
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

pub struct AnvilScribeApp {
    focus_handle: FocusHandle,
    workspace: WorkspaceState,
    active_tab: WorkspaceTab,
    settings_section: SettingsSection,
    theme_mode: ThemeMode,
    scale_index: usize,
    ruled_paper: bool,
    open_menu: OpenMenu,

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

    // Profiles view state & form inputs
    expanded_profile_id: Option<String>,
    creating_profile: bool,
    editing_profile_id: Option<String>,
    profile_form_default_target: Option<String>,
    profile_label_input: Entity<TextInput>,
    profile_desc_input: Entity<TextInput>,
    profile_prompt_input: Entity<TextInput>,

    // Settings view state & form inputs
    draft_conn_mode: ConnectionMode,
    server_url_input: Entity<TextInput>,
    adding_model: bool,
    model_label_input: Entity<TextInput>,
    model_id_input: Entity<TextInput>,
    model_endpoint_input: Entity<TextInput>,
    model_cred_ref_input: Entity<TextInput>,
    model_detail_input: Entity<TextInput>,

    _subscriptions: Vec<Subscription>,
}

impl Focusable for AnvilScribeApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl AnvilScribeApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let theme_mode = ThemeMode::Dark;
        let theme = Theme::for_mode(theme_mode);
        let workspace = WorkspaceState::new(unix_now_ms());

        let transcript_input = cx.new(|cx| {
            TextInput::new(
                "transcript-input",
                "Load sample WAV or start typing\u{2026}",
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
                "Add one-off instructions (tone, audience, length)\u{2026}",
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
                4,
                0.875,
                theme,
                cx,
            )
        });

        let server_url_input = cx.new(|cx| {
            TextInput::new(
                "server-url-input",
                "https://scribe.example.test",
                false,
                1,
                0.875,
                theme,
                cx,
            )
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

        Self {
            focus_handle: cx.focus_handle(),
            draft_conn_mode: workspace.settings.connection_mode,
            workspace,
            active_tab: WorkspaceTab::Compose,
            settings_section: SettingsSection::General,
            theme_mode,
            scale_index: DEFAULT_SCALE_INDEX,
            ruled_paper: true,
            open_menu: OpenMenu::None,
            page_feedback: None,
            history_feedback: None,
            transcript_input,
            steering_input,
            search_input,
            expanded_history_memos: HashSet::new(),
            history_reencode_profile: HashMap::new(),
            history_reencode_target: HashMap::new(),
            expanded_profile_id: None,
            creating_profile: false,
            editing_profile_id: None,
            profile_form_default_target: None,
            profile_label_input,
            profile_desc_input,
            profile_prompt_input,
            server_url_input,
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

    fn theme(&self) -> Theme {
        Theme::for_mode(self.theme_mode)
    }

    fn sync_theme_to_inputs(&self, cx: &mut Context<Self>) {
        let theme = self.theme();
        for input in [
            &self.transcript_input,
            &self.steering_input,
            &self.search_input,
            &self.profile_label_input,
            &self.profile_desc_input,
            &self.profile_prompt_input,
            &self.server_url_input,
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
        cx.notify();
    }

    fn apply_text_scale(&mut self, next_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let clamped = next_index.min(TEXT_SCALES.len() - 1);
        self.scale_index = clamped;
        window.set_rem_size(px(16.0 * TEXT_SCALES[clamped]));
        cx.notify();
    }

    fn trigger_rewrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            output.id,
            StatusTone::Success,
            "Copied to clipboard.".to_string(),
        ));
        cx.notify();
    }

    fn on_rewrite_action(&mut self, _: &RewriteAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab == WorkspaceTab::Compose && self.workspace.rewrite_blocker().is_none() {
            self.trigger_rewrite(window, cx);
        }
    }

    fn on_copy_page_action(
        &mut self,
        _: &CopyPageAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab == WorkspaceTab::Compose {
            self.copy_active_notebook_page(cx);
        }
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
    // Profile form actions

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
            if self
                .workspace
                .create_custom_profile(ProfileInput {
                    id: None,
                    label,
                    description,
                    prompt,
                    default_target,
                })
                .is_ok()
            {
                self.creating_profile = false;
            }
        } else if let Some(edit_id) = self.editing_profile_id.clone() {
            if self
                .workspace
                .update_custom_profile(&edit_id, &label, &description, &prompt, default_target)
                .is_ok()
            {
                self.editing_profile_id = None;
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
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Shared UI primitives

    fn render_anvil_mark(&self, t: Theme) -> impl IntoElement {
        let stroke_color = t.brand_text;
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
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let s = (bounds.size.width.min(bounds.size.height)) / 24.0;
                        let ox = bounds.left();
                        let oy = bounds.top();
                        let pt = |x: f32, y: f32| point(ox + s * x, oy + s * y);

                        let mut body = PathBuilder::stroke(px(1.75));
                        body.move_to(pt(4.0, 8.0));
                        body.line_to(pt(20.0, 8.0));
                        body.line_to(pt(18.0, 12.0));
                        body.line_to(pt(15.0, 12.0));
                        body.line_to(pt(17.0, 18.0));
                        body.line_to(pt(7.0, 18.0));
                        body.line_to(pt(9.0, 12.0));
                        body.line_to(pt(6.0, 12.0));
                        body.close();
                        if let Ok(path) = body.build() {
                            window.paint_path(path, stroke_color);
                        }

                        let mut horn = PathBuilder::stroke(px(1.75));
                        horn.move_to(pt(2.0, 8.0));
                        horn.line_to(pt(6.0, 8.0));
                        if let Ok(path) = horn.build() {
                            window.paint_path(path, stroke_color);
                        }

                        let mut base = PathBuilder::stroke(px(1.75));
                        base.move_to(pt(5.0, 20.0));
                        base.line_to(pt(19.0, 20.0));
                        if let Ok(path) = base.build() {
                            window.paint_path(path, stroke_color);
                        }
                    },
                )
                .w(rems(1.2))
                .h(rems(1.2)),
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

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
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
            (px(8.0), px(3.0), rems(0.75))
        } else {
            (px(13.0), px(6.0), rems(0.85))
        };

        let mut btn = div()
            .id(id.into())
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .gap(px(5.0))
            .px(px_pad)
            .py(py_pad)
            .rounded(px(8.0))
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(text)
            .text_size(font_size)
            .font_weight(weight)
            .whitespace_nowrap()
            .child(label.into());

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
                d.child(div().text_color(t.brand_text).child("\u{2713}"))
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
            // Left: Brand mark + Anvil Scribe + Route status pill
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
                            .child(div().w(px(7.0)).h(px(7.0)).rounded(px(4.0)).bg(t.link))
                            .child(
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(rems(0.72))
                                    .text_color(t.muted)
                                    .whitespace_nowrap()
                                    .child(RouteMode::Fixture.label()),
                            ),
                    ),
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
            // Right: Settings button
            .child(
                div()
                    .id("settings-trigger")
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if is_settings { t.brand } else { t.border_strong })
                    .bg(t.glass_strong)
                    .text_color(t.text)
                    .text_size(rems(0.78))
                    .font_weight(FontWeight::MEDIUM)
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .hover(move |s| s.border_color(t.link).bg(t.raised))
                    .child("\u{2699}")
                    .child("Settings")
                    .when(is_settings, |d| {
                        d.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left(px(6.0))
                                .right(px(6.0))
                                .h(px(2.0))
                                .rounded(px(2.0))
                                .bg(t.brand),
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_menu = OpenMenu::None;
                        this.active_tab = if this.active_tab == WorkspaceTab::Settings {
                            WorkspaceTab::Compose
                        } else {
                            WorkspaceTab::Settings
                        };
                        cx.notify();
                    })),
            )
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
        let memo_id = memo.id.clone();
        let origin_label = memo.origin.label();
        let training_excluded = memo.is_training_excluded();
        let has_transcript = !memo.transcript.trim().is_empty();
        let transcript_bytes = self.workspace.active_transcript_bytes();
        let steering_bytes = self.workspace.active_effective_steering_bytes();
        let transcript_over = transcript_bytes > FIXTURE_LIMITS.transcript_bytes;
        let steering_over = steering_bytes > FIXTURE_LIMITS.steering_bytes;

        let blocker = self.workspace.rewrite_blocker();
        let locked = self.workspace.workspace_locked();
        let can_cancel = self.workspace.pending_rewrite.is_some();
        let has_sample = self.workspace.sample_audio.is_some();
        let can_transcribe = has_sample
            && self.workspace.pending_rewrite.is_none()
            && self.workspace.candidate_transcript.is_none();

        let (audio_icon, audio_tone, audio_text) = match &self.workspace.sample_audio {
            None => ("\u{24d8}", StatusTone::Info, "No audio chosen.".to_string()),
            Some(audio) => {
                let secs = format!("{:.1} seconds", audio.duration_ms as f32 / 1000.0);
                if self.workspace.candidate_transcript.is_some() {
                    (
                        "\u{24d8}",
                        StatusTone::Info,
                        format!(
                            "Audio ready: {secs} of WAV. Replace or keep the waiting transcript."
                        ),
                    )
                } else {
                    (
                        "\u{2713}",
                        StatusTone::Success,
                        format!("Audio ready: {secs} of WAV."),
                    )
                }
            }
        };

        let active_profile = self.workspace.find_profile(&memo.selected_profile_id);
        let profile_label = active_profile
            .as_ref()
            .map(|p| p.label.clone())
            .unwrap_or_else(|| "Freeform".to_string());
        let profile_desc = active_profile.as_ref().map(|p| p.description.clone());

        let compose_target = self.workspace.compose_target();
        let model_label = format!("{} ({})", compose_target.label, compose_target.model);

        let (status_icon, status_tone, status_text) = self.workspace.source_status();

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(px(9.0))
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
            // Pane header: Source + Origin + New + Delete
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
                            .child(self.pill(origin_label, PillTone::Neutral))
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
                            .child(self.button(
                                "btn-compose-new",
                                "New",
                                None,
                                ButtonKind::Default,
                                true,
                                locked,
                                |this, _, _, cx| {
                                    this.open_menu = OpenMenu::None;
                                    this.workspace.clear_compose(unix_now_ms());
                                    this.sync_active_memo_to_inputs(cx);
                                    this.page_feedback = None;
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.button(
                                "btn-compose-delete",
                                "Delete",
                                None,
                                ButtonKind::Subtle,
                                true,
                                locked,
                                move |this, _, _, cx| {
                                    this.open_menu = OpenMenu::None;
                                    this.workspace.delete_memo(&memo_id, unix_now_ms());
                                    this.sync_active_memo_to_inputs(cx);
                                    this.page_feedback = None;
                                    cx.notify();
                                },
                                cx,
                            )),
                    ),
            )
            // Capture strip (synthetic sample WAV + Transcribe)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.raised)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(self.button(
                                "btn-load-sample",
                                "Load sample WAV",
                                None,
                                ButtonKind::Default,
                                true,
                                can_cancel,
                                |this, _, _, cx| {
                                    this.open_menu = OpenMenu::None;
                                    this.workspace.load_sample_audio(unix_now_ms());
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.button(
                                "btn-transcribe",
                                "Transcribe",
                                None,
                                ButtonKind::Default,
                                true,
                                !can_transcribe,
                                |this, _, _, cx| {
                                    this.open_menu = OpenMenu::None;
                                    if this.workspace.transcribe_sample_audio(unix_now_ms()) {
                                        this.sync_active_memo_to_inputs(cx);
                                    }
                                    cx.notify();
                                },
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .text_size(rems(0.75))
                            .text_color(self.status_color(audio_tone))
                            .child(format!("{audio_icon} {audio_text}")),
                    ),
            )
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
            // Side-by-side Profile & Model dropdowns (Profile change auto-selects its default model)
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
            // Transcript header: label + Copy + Share + UTF-8 byte meter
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
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(rems(0.85))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child("Transcript"),
                            )
                            .child(self.button(
                                "btn-copy-transcript",
                                "Copy",
                                None,
                                ButtonKind::Subtle,
                                true,
                                !has_transcript,
                                |this, _, _, cx| {
                                    let text = this.workspace.active_memo().transcript.clone();
                                    this.copy_text_to_clipboard(text, cx);
                                    this.workspace.status_notice = Some((
                                        StatusTone::Success,
                                        "Transcript copied to clipboard.".to_string(),
                                    ));
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.button(
                                "btn-share-transcript",
                                "Share",
                                None,
                                ButtonKind::Subtle,
                                true,
                                !has_transcript,
                                |this, event, window, cx| {
                                    let text = this.workspace.active_memo().transcript.clone();
                                    let feedback = this.handle_share(&text, event, window, cx);
                                    this.workspace.status_notice = Some(feedback);
                                    cx.notify();
                                },
                                cx,
                            )),
                    )
                    .child(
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
                    ),
            )
            // Multi-line Transcript editor
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(110.0))
                    .child(self.transcript_input.clone()),
            )
            // Steering label + live UTF-8 byte meter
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
                            .child("Steering (optional)"),
                    )
                    .child(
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
                    ),
            )
            // Editable Steering input
            .child(
                div()
                    .flex()
                    .flex_col()
                    .max_h(px(74.0))
                    .child(self.steering_input.clone()),
            )
            // Rewrite + Cancel CTA row
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(self.button(
                        "btn-rewrite",
                        "Rewrite",
                        Some("\u{2318}\u{21b5}"),
                        ButtonKind::Primary,
                        false,
                        blocker.is_some(),
                        |this, _, window, cx| {
                            this.trigger_rewrite(window, cx);
                        },
                        cx,
                    ))
                    .child(self.button(
                        "btn-cancel",
                        "Cancel",
                        None,
                        ButtonKind::Default,
                        false,
                        !can_cancel,
                        |this, _, _, cx| {
                            this.workspace.cancel_rewrite();
                            cx.notify();
                        },
                        cx,
                    )),
            )
            // Live status line
            .child(
                div()
                    .text_size(rems(0.78))
                    .font_weight(if status_tone == StatusTone::Warning {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(self.status_color(status_tone))
                    .child(format!("{status_icon} {status_text}")),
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
        let selected_id = self.workspace.compose_target().id;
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
    // Right True Editorial Notebook Sheet (zero "Draft" boilerplate)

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

        // Physical page-index tabs along the top edge of the notebook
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
            // Top edge physical notebook page-index tabs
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
            // Tactile Notebook sheet container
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
                    // Specular paper edge highlight
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left(px(12.0))
                            .right(px(12.0))
                            .h(px(1.0))
                            .bg(t.glass_specular),
                    )
                    // Paper interior with full-height 3px amber left spine margin rule
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .bg(t.nb_paper)
                            // Warm amber spine margin rule
                            .child(div().w(px(3.0)).flex_shrink_0().bg(t.nb_margin))
                            // Writing surface column
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    // Minimal top notebook metadata margin strip
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .px(px(18.0))
                                            .py(px(10.0))
                                            .border_b_1()
                                            .border_color(t.nb_rule)
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(
                                                        div()
                                                            .font_family(mono_font_family())
                                                            .text_size(rems(0.73))
                                                            .text_color(t.muted)
                                                            .child(model_line),
                                                    )
                                                    .when_some(
                                                        selected_output.as_ref().map(|o| o.target_model.clone()),
                                                        |row, tmodel| {
                                                            row.child(self.pill(tmodel, PillTone::Neutral))
                                                        },
                                                    ),
                                            )
                                            .when(is_stale, |row| {
                                                row.child(self.pill("Edited since run", PillTone::Warn))
                                            }),
                                    )
                                    // Scrollable ruled paper page body
                                    .child(
                                        div()
                                            .relative()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .min_h_0()
                                            // Subtle horizontal ruled lines painted behind text
                                            .when(show_rules, |area| {
                                                area.child(
                                                    div()
                                                        .absolute()
                                                        .inset_0()
                                                        .child(canvas(
                                                            |_, _, _| (),
                                                            move |bounds, _, window, _| {
                                                                let step = f32::from(line_step).max(18.0);
                                                                let mut y = 14.0 + step;
                                                                let h = f32::from(bounds.size.height);
                                                                while y < h - 4.0 {
                                                                    window.paint_quad(fill(
                                                                        Bounds::new(
                                                                            point(
                                                                                bounds.left(),
                                                                                bounds.top() + px(y),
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
                                                        .size_full()),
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
                                    // Bottom notebook page action bar: Copy, Share, Re-run, Delete
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .px(px(16.0))
                                            .py(px(10.0))
                                            .border_t_1()
                                            .border_color(t.nb_rule)
                                            .bg(t.nb_sheet)
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .gap(px(7.0))
                                                    .child(self.button(
                                                        "btn-page-copy",
                                                        "Copy",
                                                        Some("\u{2318}\u{21e7}C"),
                                                        ButtonKind::Primary,
                                                        false,
                                                        !has_page,
                                                        |this, _, _, cx| {
                                                            this.copy_active_notebook_page(cx);
                                                        },
                                                        cx,
                                                    ))
                                                    .child(self.button(
                                                        "btn-page-share",
                                                        "Share",
                                                        None,
                                                        ButtonKind::Default,
                                                        false,
                                                        !has_page,
                                                        |this, event, window, cx| {
                                                            if let Some(out) = this
                                                                .workspace
                                                                .active_memo()
                                                                .active_output()
                                                                .cloned()
                                                            {
                                                                let (tone, msg) = this.handle_share(
                                                                    &out.text, event, window, cx,
                                                                );
                                                                this.page_feedback =
                                                                    Some((out.id, tone, msg));
                                                                cx.notify();
                                                            }
                                                        },
                                                        cx,
                                                    ))
                                                    .child(self.button(
                                                        "btn-page-rerun",
                                                        "Re-run",
                                                        None,
                                                        ButtonKind::Default,
                                                        false,
                                                        !can_rerun,
                                                        |this, _, window, cx| {
                                                            this.trigger_rewrite(window, cx);
                                                        },
                                                        cx,
                                                    ))
                                                    .child(self.button(
                                                        "btn-page-delete",
                                                        "Delete",
                                                        None,
                                                        ButtonKind::Danger,
                                                        false,
                                                        !has_page,
                                                        move |this, _, _, cx| {
                                                            if let Some(out_id) = active_out_id.clone() {
                                                                this.workspace
                                                                    .delete_output(&memo_id, &out_id);
                                                                this.page_feedback = None;
                                                                cx.notify();
                                                            }
                                                        },
                                                        cx,
                                                    )),
                                            )
                                            .when_some(feedback, |bar, (tone, msg)| {
                                                bar.child(
                                                    div()
                                                        .text_size(rems(0.76))
                                                        .text_color(self.status_color(tone))
                                                        .child(msg),
                                                )
                                            }),
                                    ),
                            ),
                    ),
            )
    }

    // -----------------------------------------------------------------------
    // History view — Compact Collapsible Roll-up / Roll-down Table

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

                // Compact collapsed header row
                row_container = row_container.child(
                    div()
                        .id(SharedString::from(format!("hist-row-{memo_id}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(12.0))
                        .py(px(9.0))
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
                        // Column 4: Quick row actions (Open, Delete)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_end()
                                .gap(px(6.0))
                                .w(px(126.0))
                                .flex_shrink_0()
                                .child(self.button(
                                    format!("btn-hist-open-{open_id}"),
                                    "Open",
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
                                            this.workspace.select_memo(&open_id);
                                            this.sync_active_memo_to_inputs(cx);
                                        }
                                        this.active_tab = WorkspaceTab::Compose;
                                        cx.notify();
                                    },
                                    cx,
                                ))
                                .child(self.button(
                                    format!("btn-hist-del-{del_memo_id}"),
                                    "Delete",
                                    None,
                                    ButtonKind::Danger,
                                    true,
                                    locked,
                                    move |this, _, _, cx| {
                                        this.expanded_history_memos.remove(&del_memo_id);
                                        this.workspace.delete_memo(&del_memo_id, unix_now_ms());
                                        this.sync_active_memo_to_inputs(cx);
                                        cx.notify();
                                    },
                                    cx,
                                )),
                        ),
                );

                // Expanded inline drawer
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
            // Header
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
                            .child(self.pill("Session only \u{00b7} Offline", PillTone::Neutral)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().w(px(210.0)).child(self.search_input.clone()))
                            .child(self.button(
                                "btn-new-memo",
                                "+ New memo",
                                None,
                                ButtonKind::Primary,
                                false,
                                locked,
                                |this, _, _, cx| {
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
            // Collapsible Table Surface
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
                    // Subtle Table Header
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
                                    .w(px(126.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .child("ACTIONS"),
                            ),
                    )
                    // Scrollable table body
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
            // 1. Full Transcript block with Copy & Share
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
                                    .gap(px(6.0))
                                    .child(self.button(
                                        format!("btn-hist-copy-tr-{memo_id}"),
                                        "Copy",
                                        None,
                                        ButtonKind::Default,
                                        true,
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
                                            cx.notify();
                                        },
                                        cx,
                                    ))
                                    .child(self.button(
                                        format!("btn-hist-share-tr-{memo_id}"),
                                        "Share",
                                        None,
                                        ButtonKind::Default,
                                        true,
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
            // 2. Generated Outputs tabs + active output panel with Copy, Share, Re-run, Delete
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
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(self.button(
                                    format!("btn-hist-copy-out-{}-{}", memo_id, out.id),
                                    "Copy",
                                    None,
                                    ButtonKind::Primary,
                                    true,
                                    false,
                                    move |this, _, _, cx| {
                                        this.copy_text_to_clipboard(out_text_copy.clone(), cx);
                                        this.history_feedback = Some((
                                            fb_copy_id.clone(),
                                            StatusTone::Success,
                                            "Output copied.".to_string(),
                                        ));
                                        cx.notify();
                                    },
                                    cx,
                                ))
                                .child(self.button(
                                    format!("btn-hist-share-out-{}-{}", memo_id, out.id),
                                    "Share",
                                    None,
                                    ButtonKind::Default,
                                    true,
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
                                .child(self.button(
                                    format!("btn-hist-rerun-out-{}-{}", memo_id, out.id),
                                    "Re-run",
                                    None,
                                    ButtonKind::Default,
                                    true,
                                    !has_transcript || self.workspace.workspace_locked(),
                                    move |this, _, _, cx| {
                                        match this.workspace.reencode_memo(
                                            &out_mid_rerun,
                                            &out_prof_rerun,
                                            &out_target_rerun,
                                            &out_steer_rerun,
                                            unix_now_ms(),
                                        ) {
                                            Ok(new_out) => {
                                                this.history_feedback = Some((
                                                    out_mid_rerun.clone(),
                                                    StatusTone::Success,
                                                    format!("Added {}.", new_out.tab_label()),
                                                ));
                                            }
                                            Err(b) => {
                                                this.history_feedback = Some((
                                                    out_mid_rerun.clone(),
                                                    StatusTone::Warning,
                                                    b.message().to_string(),
                                                ));
                                            }
                                        }
                                        cx.notify();
                                    },
                                    cx,
                                ))
                                .child(self.button(
                                    format!("btn-hist-del-out-{}-{}", memo_id, out.id),
                                    "Delete",
                                    None,
                                    ButtonKind::Danger,
                                    true,
                                    false,
                                    move |this, _, _, cx| {
                                        this.workspace.delete_output(&out_mid, &out_id_del);
                                        cx.notify();
                                    },
                                    cx,
                                )),
                        ),
                )
            })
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
                                ButtonKind::Primary,
                                true,
                                !has_transcript || self.workspace.workspace_locked(),
                                move |this, _, _, cx| {
                                    this.open_menu = OpenMenu::None;
                                    match this.workspace.reencode_memo(
                                        &gen_memo_id,
                                        &gen_prof_id,
                                        &gen_target_id,
                                        &gen_steering,
                                        unix_now_ms(),
                                    ) {
                                        Ok(out) => {
                                            this.history_feedback = Some((
                                                gen_memo_id.clone(),
                                                StatusTone::Success,
                                                format!("Added {}.", out.tab_label()),
                                            ));
                                        }
                                        Err(blocker) => {
                                            this.history_feedback = Some((
                                                gen_memo_id.clone(),
                                                StatusTone::Warning,
                                                blocker.message().to_string(),
                                            ));
                                        }
                                    }
                                    cx.notify();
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
    // Profiles view — Gallery with per-profile Default Model on built-ins & custom

    fn render_profiles_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let profiles = self.workspace.all_profiles();
        let selected_profile_id = self.workspace.active_memo().selected_profile_id.clone();
        let show_form = self.creating_profile || self.editing_profile_id.is_some();

        let cards: Vec<AnyElement> = profiles
            .into_iter()
            .map(|profile| {
                let p_id = profile.id.clone();
                let use_id = profile.id.clone();
                let inspect_id = profile.id.clone();
                let dup_id = profile.id.clone();
                let edit_id = profile.id.clone();
                let del_id = profile.id.clone();

                let active = selected_profile_id == p_id;
                let expanded = self.expanded_profile_id.as_deref() == Some(p_id.as_str());
                let target_label = self.target_display_label(profile.default_target.as_deref());

                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(14.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(if active { t.brand } else { t.border })
                    .bg(if active { t.brand_tint } else { t.bg })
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
                                    .child(profile.label),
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
                            .text_size(rems(0.84))
                            .text_color(t.muted)
                            .child(profile.description),
                    )
                    // Inline per-profile default model dropdown (works on BOTH built-in & custom!)
                    .child(self.render_profile_card_target_picker(
                        &p_id,
                        profile.default_target.as_deref(),
                        &target_label,
                        cx,
                    ))
                    .when(expanded, |card| {
                        card.child(
                            div()
                                .p(px(10.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(t.border)
                                .bg(t.surface)
                                .font_family(mono_font_family())
                                .text_size(rems(0.74))
                                .text_color(t.text)
                                .child(profile.prompt),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(self.button(
                                format!("btn-use-prof-{use_id}"),
                                if active { "Selected" } else { "Use in Compose" },
                                None,
                                if active {
                                    ButtonKind::Primary
                                } else {
                                    ButtonKind::Default
                                },
                                true,
                                false,
                                move |this, _, _, cx| {
                                    this.workspace.select_profile(&use_id, unix_now_ms());
                                    this.active_tab = WorkspaceTab::Compose;
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.button(
                                format!("btn-inspect-prof-{inspect_id}"),
                                if expanded { "Hide prompt" } else { "Inspect" },
                                None,
                                ButtonKind::Default,
                                true,
                                false,
                                move |this, _, _, cx| {
                                    if this.expanded_profile_id.as_deref()
                                        == Some(inspect_id.as_str())
                                    {
                                        this.expanded_profile_id = None;
                                    } else {
                                        this.expanded_profile_id = Some(inspect_id.clone());
                                    }
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.button(
                                format!("btn-dup-prof-{dup_id}"),
                                "Duplicate",
                                None,
                                ButtonKind::Default,
                                true,
                                false,
                                move |this, _, _, cx| {
                                    let _ = this.workspace.duplicate_profile(&dup_id);
                                    cx.notify();
                                },
                                cx,
                            ))
                            .when(!profile.builtin, |row| {
                                row.child(self.button(
                                    format!("btn-edit-prof-{edit_id}"),
                                    "Edit",
                                    None,
                                    ButtonKind::Default,
                                    true,
                                    false,
                                    move |this, _, _, cx| {
                                        this.begin_edit_profile(&edit_id, cx);
                                    },
                                    cx,
                                ))
                                .child(self.button(
                                    format!("btn-del-prof-{del_id}"),
                                    "Delete",
                                    None,
                                    ButtonKind::Danger,
                                    true,
                                    false,
                                    move |this, _, _, cx| {
                                        let _ = this.workspace.delete_custom_profile(&del_id);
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
            .id("profiles-scroll-container")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(14.0))
            .p(px(18.0))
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
                    .pb(px(10.0))
                    .border_b_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .text_size(rems(1.25))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child("Profiles"),
                    )
                    .child(self.button(
                        "btn-new-profile",
                        "+ New profile",
                        None,
                        ButtonKind::Primary,
                        false,
                        false,
                        |this, _, _, cx| this.begin_create_profile(cx),
                        cx,
                    )),
            )
            .when_some(self.workspace.last_error.clone(), |d, err| {
                d.child(
                    div()
                        .text_size(rems(0.84))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.warn)
                        .child(format!("\u{26a0} {err}")),
                )
            })
            .when(show_form, |d| {
                let creating = self.creating_profile;
                let form_target_label =
                    self.target_display_label(self.profile_form_default_target.as_deref());
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .p(px(14.0))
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
            })
            .child(div().grid().grid_cols(2).gap(px(12.0)).children(cards))
    }

    fn render_profile_card_target_picker(
        &self,
        profile_id: &str,
        current_target: Option<&str>,
        label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme();
        let is_open =
            matches!(&self.open_menu, OpenMenu::ProfileCardTarget(id) if id == profile_id);
        let pid_trig = profile_id.to_string();
        let all_targets = self.workspace.all_targets();
        let app_default_label = format!("App default ({})", self.workspace.default_target().model);

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(rems(0.75))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.muted)
                    .whitespace_nowrap()
                    .child("Default model"),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id(SharedString::from(format!("prof-card-tg-{profile_id}")))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(if is_open { t.link } else { t.border })
                            .bg(t.surface)
                            .text_color(t.text)
                            .text_size(rems(0.76))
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
                                    OpenMenu::ProfileCardTarget(id) if id == &pid_trig => {
                                        OpenMenu::None
                                    }
                                    _ => OpenMenu::ProfileCardTarget(pid_trig.clone()),
                                };
                                cx.notify();
                            })),
                    )
                    .when(is_open, |d| {
                        let pid_default = profile_id.to_string();
                        let mut menu = div()
                            .id(SharedString::from(format!("prof-card-tg-menu-{profile_id}")))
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

                        menu = menu.child(self.dropdown_option(
                            format!("prof-card-tg-opt-{profile_id}-default"),
                            app_default_label,
                            current_target.is_none(),
                            move |this, cx| {
                                let _ = this
                                    .workspace
                                    .set_profile_default_target(&pid_default, None);
                                this.open_menu = OpenMenu::None;
                                cx.notify();
                            },
                            cx,
                        ));

                        for tg in all_targets {
                            let pid_opt = profile_id.to_string();
                            let tid = tg.id.clone();
                            let active = current_target == Some(tid.as_str());
                            menu = menu.child(self.dropdown_option(
                                format!("prof-card-tg-opt-{profile_id}-{}", tg.id),
                                format!("{} ({})", tg.label, tg.model),
                                active,
                                move |this, cx| {
                                    let _ = this
                                        .workspace
                                        .set_profile_default_target(&pid_opt, Some(tid.clone()));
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
    // Two-Pane macOS / Antigravity Settings View (General | Models | Display | About)

    fn render_settings_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();

        let sidebar_item = |id: &'static str,
                            label: &'static str,
                            section: SettingsSection,
                            cx: &mut Context<Self>| {
            let selected = self.settings_section == section;
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(11.0))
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
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_menu = OpenMenu::None;
                    this.workspace.clear_error();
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
            // Left Sidebar (~192px)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .w(px(192.0))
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
                                "General",
                                SettingsSection::General,
                                cx,
                            ))
                            .child(sidebar_item(
                                "settings-nav-models",
                                "Models",
                                SettingsSection::Models,
                                cx,
                            ))
                            .child(sidebar_item(
                                "settings-nav-display",
                                "Display",
                                SettingsSection::Display,
                                cx,
                            ))
                            .child(sidebar_item(
                                "settings-nav-about",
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
                                ButtonKind::Default,
                                true,
                                false,
                                |this, _, _, cx| {
                                    this.active_tab = WorkspaceTab::Compose;
                                    cx.notify();
                                },
                                cx,
                            ),
                        ),
                    ),
            )
            // Right Detail Panel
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
        let settings = &self.workspace.settings;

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
            // Connection mode & Anvil Scribe server URL
            .child(
                self.settings_card(
                    "Anvil Scribe server",
                    Some(self.pill(
                        if settings.connection_mode == ConnectionMode::Scribe {
                            "Configured (offline preview)"
                        } else {
                            "Offline"
                        },
                        if settings.connection_mode == ConnectionMode::Scribe {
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
                        .child("Choose where Anvil Scribe connects. Phase 1 stays strictly offline with synthetic fixtures until live transport is explicitly enabled."),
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
                            if self.draft_conn_mode == ConnectionMode::Offline {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Default
                            },
                            true,
                            false,
                            |this, _, _, cx| {
                                this.draft_conn_mode = ConnectionMode::Offline;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(self.button(
                            "btn-mode-scribe",
                            "Anvil Scribe server",
                            None,
                            if self.draft_conn_mode == ConnectionMode::Scribe {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Default
                            },
                            true,
                            false,
                            |this, _, _, cx| {
                                this.draft_conn_mode = ConnectionMode::Scribe;
                                cx.notify();
                            },
                            cx,
                        )),
                )
                .child(self.form_field("Server URL", self.server_url_input.clone()))
                .child(
                    div().flex().flex_row().child(self.button(
                        "btn-save-endpoint",
                        "Save endpoint",
                        None,
                        ButtonKind::Primary,
                        true,
                        false,
                        |this, _, _, cx| {
                            let url = this.server_url_input.read(cx).text().to_string();
                            let _ = this
                                .workspace
                                .update_connection(this.draft_conn_mode, &url);
                            cx.notify();
                        },
                        cx,
                    )),
                ),
            )
            // Keyboard shortcuts reference
            .child(
                self.settings_card("Keyboard shortcuts", None)
                    .child(shortcut_row("\u{2318}\u{21b5} / Ctrl+\u{21b5}", "Rewrite in Compose"))
                    .child(shortcut_row(
                        "\u{2318}\u{21e7}C / Ctrl+Shift+C",
                        "Copy active Notebook page",
                    ))
                    .child(shortcut_row("Esc", "Dismiss open dropdown menu"))
                    .child(shortcut_row("\u{2318}Q / Ctrl+Q", "Quit Anvil Scribe")),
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
                            .gap(px(6.0))
                            .child(self.button(
                                format!("btn-use-target-{use_id}"),
                                if is_default {
                                    "App default"
                                } else {
                                    "Set as default"
                                },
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
                                    cx.notify();
                                },
                                cx,
                            ))
                            .when(!target.builtin, |row| {
                                row.child(self.button(
                                    format!("btn-del-target-{del_id}"),
                                    "Delete",
                                    None,
                                    ButtonKind::Danger,
                                    true,
                                    false,
                                    move |this, _, _, cx| {
                                        let _ = this.workspace.delete_custom_target(&del_id);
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
                        "+ Add model",
                        None,
                        ButtonKind::Primary,
                        true,
                        false,
                        |this, _, _, cx| this.begin_add_model(cx),
                        cx,
                    )),
            )
            // App Default summary card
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
            // Add custom model inline form (with non-secret credential_ref validation)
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
                                    ButtonKind::Primary,
                                    true,
                                    false,
                                    |this, _, _, cx| this.submit_model_form(cx),
                                    cx,
                                ))
                                .child(self.button(
                                    "btn-cancel-model",
                                    "Cancel",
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
            // Target catalog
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
            // Theme switcher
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
            // Text scale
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
            // Notebook ruled-lines toggle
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
                            if self.ruled_paper {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Default
                            },
                            false,
                            false,
                            |this, _, _, cx| {
                                this.ruled_paper = true;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(self.button(
                            "btn-ruled-off",
                            "Plain paper",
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
            .on_action(cx.listener(Self::on_rewrite_action))
            .on_action(cx.listener(Self::on_copy_page_action))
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
