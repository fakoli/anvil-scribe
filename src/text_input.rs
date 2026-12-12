//! Native GPUI single-line and multi-line text input component.
//!
//! Supports word wrapping via `Window::text_system().shape_text`, multi-line
//! editing with `Enter`, cursor & drag selection, clipboard Copy/Cut/Paste,
//! IME composition via [`EntityInputHandler`], and masked password rendering
//! for session-only API keys.

use std::ops::Range;

use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, Hsla, InspectorElementId, IntoElement, KeyBinding, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, SharedString,
    Style, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, WrappedLine, actions, div,
    fill, point, prelude::*, px, relative, size,
};

use crate::theme::Theme;

actions!(
    scribe_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        Enter,
        Paste,
        Cut,
        Copy,
        ShowCharacterPalette,
    ]
);

/// Registers all text-editing keybindings scoped to `"ScribeTextInput"`.
pub fn bind_text_input_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some("ScribeTextInput")),
        KeyBinding::new("delete", Delete, Some("ScribeTextInput")),
        KeyBinding::new("left", Left, Some("ScribeTextInput")),
        KeyBinding::new("right", Right, Some("ScribeTextInput")),
        KeyBinding::new("up", Up, Some("ScribeTextInput")),
        KeyBinding::new("down", Down, Some("ScribeTextInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("ScribeTextInput")),
        KeyBinding::new("shift-right", SelectRight, Some("ScribeTextInput")),
        KeyBinding::new("home", Home, Some("ScribeTextInput")),
        KeyBinding::new("end", End, Some("ScribeTextInput")),
        KeyBinding::new("enter", Enter, Some("ScribeTextInput")),
        KeyBinding::new("cmd-a", SelectAll, Some("ScribeTextInput")),
        KeyBinding::new("ctrl-a", SelectAll, Some("ScribeTextInput")),
        KeyBinding::new("cmd-v", Paste, Some("ScribeTextInput")),
        KeyBinding::new("ctrl-v", Paste, Some("ScribeTextInput")),
        KeyBinding::new("cmd-c", Copy, Some("ScribeTextInput")),
        KeyBinding::new("ctrl-c", Copy, Some("ScribeTextInput")),
        KeyBinding::new("cmd-x", Cut, Some("ScribeTextInput")),
        KeyBinding::new("ctrl-x", Cut, Some("ScribeTextInput")),
        KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, Some("ScribeTextInput")),
    ]);
}

#[derive(Clone, Debug)]
pub enum TextInputEvent {
    Changed(String),
}

pub struct TextInput {
    id: SharedString,
    focus_handle: FocusHandle,
    content: String,
    placeholder: SharedString,
    multiline: bool,
    masked: bool,
    min_lines: usize,
    font_size_rems: f32,
    theme: Theme,
    border_override: Option<Hsla>,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_lines: Vec<WrappedLine>,
    last_line_height: Pixels,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
    read_only: bool,
}

impl EventEmitter<TextInputEvent> for TextInput {}

fn zero_string(s: &mut String) {
    // SAFETY: filling an owned String's UTF-8 buffer with 0x00 bytes produces valid
    // UTF-8 (NUL bytes), and we immediately reset the string length to 0.
    unsafe {
        s.as_bytes_mut().fill(0);
    }
    s.clear();
}

impl Drop for TextInput {
    fn drop(&mut self) {
        if self.masked {
            zero_string(&mut self.content);
        }
    }
}

impl TextInput {
    pub fn new(
        id: impl Into<SharedString>,
        placeholder: impl Into<SharedString>,
        multiline: bool,
        min_lines: usize,
        font_size_rems: f32,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            id: id.into(),
            focus_handle: cx.focus_handle(),
            content: String::new(),
            placeholder: placeholder.into(),
            multiline,
            masked: false,
            min_lines: min_lines.max(1),
            font_size_rems,
            theme,
            border_override: None,
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_lines: Vec::new(),
            last_line_height: px(22.0),
            last_bounds: None,
            is_selecting: false,
            read_only: false,
        }
    }

    #[allow(dead_code)]
    pub fn with_masked(mut self, masked: bool) -> Self {
        self.masked = masked;
        self
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    pub fn set_border_override(&mut self, color: Option<Hsla>, cx: &mut Context<Self>) {
        if self.border_override != color {
            self.border_override = color;
            cx.notify();
        }
    }

    /// Keeps selection and copy available while refusing user text mutations.
    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// Programmatically replaces text without emitting a redundant change event.
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let next = text.into();
        if self.content == next {
            return;
        }
        if self.masked {
            zero_string(&mut self.content);
        }
        self.content = next;
        let len = self.content.len();
        self.selected_range = len..len;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    fn emit_changed(&mut self, cx: &mut Context<Self>) {
        if !self.masked {
            cx.emit(TextInputEvent::Changed(self.content.clone()));
        }
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let clamped = self.clamp_char_boundary(offset);
        self.selected_range = clamped..clamped;
        self.selection_reversed = false;
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = self.clamp_char_boundary(offset);
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify();
    }

    fn clamp_char_boundary(&self, offset: usize) -> usize {
        let mut idx = offset.min(self.content.len());
        while idx > 0 && !self.content.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        let clamped = self.clamp_char_boundary(offset);
        if clamped == 0 {
            return 0;
        }
        self.content[..clamped]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        let clamped = self.clamp_char_boundary(offset);
        if clamped >= self.content.len() {
            return self.content.len();
        }
        let ch = self.content[clamped..].chars().next().unwrap();
        clamped + ch.len_utf8()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    /// Converts a byte offset in `self.content` to a byte offset in the rendered display string.
    fn content_to_display_offset(&self, offset: usize) -> usize {
        if !self.masked {
            return offset.min(self.content.len());
        }
        let clamped = self.clamp_char_boundary(offset);
        let char_count = self.content[..clamped].chars().count();
        char_count * '\u{2022}'.len_utf8()
    }

    /// Converts a byte offset in the rendered display string back to a byte offset in `self.content`.
    fn display_to_content_offset(&self, display_offset: usize) -> usize {
        if !self.masked {
            return self.clamp_char_boundary(display_offset);
        }
        let bullet_len = '\u{2022}'.len_utf8();
        let target_chars = display_offset / bullet_len;
        self.content
            .char_indices()
            .nth(target_chars)
            .map(|(idx, _)| idx)
            .unwrap_or(self.content.len())
    }

    fn display_string(&self) -> (SharedString, bool) {
        if self.content.is_empty() {
            (self.placeholder.clone(), true)
        } else if self.masked {
            let bullets: String = self.content.chars().map(|_| '\u{2022}').collect();
            (SharedString::from(bullets), false)
        } else {
            (SharedString::from(self.content.clone()), false)
        }
    }

    /// Maps a display-string byte offset to a local point relative to the text element origin.
    fn point_for_display_offset(&self, display_offset: usize) -> Point<Pixels> {
        point_for_offset_in_lines(&self.last_lines, self.last_line_height, display_offset)
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let Some(bounds) = self.last_bounds else {
            return 0;
        };
        if self.last_lines.is_empty() {
            return 0;
        }
        if position.y < bounds.top() {
            return 0;
        }
        let rel = point(
            (position.x - bounds.left()).max(px(0.)),
            (position.y - bounds.top()).max(px(0.)),
        );
        let display_idx =
            offset_for_point_in_lines(&self.last_lines, self.last_line_height, rel);
        self.display_to_content_offset(display_idx)
    }

    // -----------------------------------------------------------------------
    // Action handlers

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx);
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx);
        }
    }

    fn up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        if !self.multiline {
            self.move_to(0, cx);
            return;
        }
        if let Some(bounds) = self.last_bounds {
            let cur = self.point_for_display_offset(self.content_to_display_offset(self.cursor_offset()));
            let target_y = cur.y - self.last_line_height;
            if target_y < px(0.) {
                self.move_to(0, cx);
            } else {
                let idx = self.index_for_mouse_position(point(
                    bounds.left() + cur.x,
                    bounds.top() + target_y + self.last_line_height * 0.5,
                ));
                self.move_to(idx, cx);
            }
        }
    }

    fn down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        if !self.multiline {
            self.move_to(self.content.len(), cx);
            return;
        }
        if let Some(bounds) = self.last_bounds {
            let cur = self.point_for_display_offset(self.content_to_display_offset(self.cursor_offset()));
            let target_y = cur.y + self.last_line_height;
            let idx = self.index_for_mouse_position(point(
                bounds.left() + cur.x,
                bounds.top() + target_y + self.last_line_height * 0.5,
            ));
            self.move_to(idx, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.selected_range = 0..self.content.len();
        self.selection_reversed = false;
        cx.notify();
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.multiline {
            self.replace_text_in_range(None, "\n", window, cx);
        }
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let normalized = if self.multiline {
                text.replace("\r\n", "\n")
            } else {
                text.replace(['\r', '\n'], " ")
            };
            self.replace_text_in_range(None, &normalized, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() && !self.masked {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if !self.selected_range.is_empty() {
            if !self.masked {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    self.content[self.selected_range.clone()].to_string(),
                ));
            }
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        self.is_selecting = true;
        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        if self.masked {
            let bullet_count = self.content[range].chars().count();
            return Some("\u{2022}".repeat(bullet_count));
        }
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let mut clean: String = if self.multiline {
            new_text.replace("\r\n", "\n")
        } else {
            new_text.replace(['\r', '\n'], " ")
        };

        let start = self.clamp_char_boundary(range.start);
        let end = self.clamp_char_boundary(range.end).max(start);

        let mut updated = String::with_capacity(self.content.len() + clean.len());
        updated.push_str(&self.content[..start]);
        updated.push_str(&clean);
        updated.push_str(&self.content[end..]);
        let next_pos = start + clean.len();
        if self.masked {
            let mut old = std::mem::replace(&mut self.content, updated);
            zero_string(&mut old);
            zero_string(&mut clean);
        } else {
            self.content = updated;
        }

        self.selected_range = next_pos..next_pos;
        self.selection_reversed = false;
        self.marked_range = None;

        self.emit_changed(cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let start = self.clamp_char_boundary(range.start);
        let end = self.clamp_char_boundary(range.end).max(start);

        let mut updated = String::with_capacity(self.content.len() + new_text.len());
        updated.push_str(&self.content[..start]);
        updated.push_str(new_text);
        updated.push_str(&self.content[end..]);
        if self.masked {
            let mut old = std::mem::replace(&mut self.content, updated);
            zero_string(&mut old);
        } else {
            self.content = updated;
        }

        if !new_text.is_empty() {
            self.marked_range = Some(start..start + new_text.len());
        } else {
            self.marked_range = None;
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|r| {
                let local = self.range_from_utf16(r);
                let s = self.clamp_char_boundary(local.start + start);
                let e = self.clamp_char_boundary(local.end + start).max(s);
                s..e
            })
            .unwrap_or(start + new_text.len()..start + new_text.len());

        self.emit_changed(cx);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        let start_pt = self.point_for_display_offset(self.content_to_display_offset(range.start));
        let end_pt = self.point_for_display_offset(self.content_to_display_offset(range.end));
        Some(Bounds::from_corners(
            point(
                element_bounds.left() + start_pt.x,
                element_bounds.top() + start_pt.y,
            ),
            point(
                element_bounds.left() + end_pt.x + px(2.0),
                element_bounds.top() + end_pt.y + self.last_line_height,
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let utf8_idx = self.index_for_mouse_position(point);
        Some(self.offset_to_utf16(utf8_idx))
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let is_focused = self.focus_handle.is_focused(window);
        let border_color = self.border_override.unwrap_or(if is_focused {
            t.link
        } else {
            t.border_strong
        });
        let font_px = window.rem_size() * self.font_size_rems;
        let line_h = font_px * 1.48;
        let min_h = line_h * (self.min_lines as f32) + px(16.0);

        let mut outer = div()
            .id(self.id.clone())
            .key_context("ScribeTextInput")
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .w_full()
            .rounded(px(8.0))
            .border_1()
            .border_color(border_color)
            .bg(t.bg)
            .text_color(t.text)
            .text_size(font_px)
            .line_height(line_h)
            .px(px(10.0))
            .py(px(8.0))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::enter))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::show_character_palette))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move));

        if self.multiline {
            outer = outer.flex_1().min_h(min_h).overflow_y_scroll();
        } else {
            outer = outer.min_h(line_h + px(14.0)).overflow_hidden();
        }

        outer.child(TextInputElement {
            input: cx.entity(),
            placeholder_color: t.muted,
            selection_color: t.selection,
            cursor_color: t.brand,
        })
    }
}

struct TextInputElement {
    input: Entity<TextInput>,
    placeholder_color: Hsla,
    selection_color: Hsla,
    cursor_color: Hsla,
}

struct TextPrepaint {
    lines: Vec<WrappedLine>,
    line_height: Pixels,
    cursor: Option<PaintQuad>,
    selections: Vec<PaintQuad>,
}

impl IntoElement for TextInputElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextInputElement {
    type RequestLayoutState = ();
    type PrepaintState = TextPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        let input_entity = self.input.clone();
        let placeholder_color = self.placeholder_color;

        let layout_id = window.request_measured_layout(
            style,
            move |known_dimensions, available_space, window, cx| {
                let text_style = window.text_style();
                let font_size = text_style.font_size.to_pixels(window.rem_size());
                let line_height = window.line_height();

                let input = input_entity.read(cx);
                let multiline = input.multiline;
                let min_lines = input.min_lines;
                let (display_text, is_placeholder) = input.display_string();

                let wrap_width = known_dimensions.width.or(match available_space.width {
                    AvailableSpace::Definite(w) => Some(w),
                    _ => None,
                });
                let width = wrap_width.unwrap_or(px(320.0)).max(px(40.0));

                if !multiline {
                    return size(width, line_height);
                }

                let run = TextRun {
                    len: display_text.len(),
                    font: text_style.font(),
                    color: if is_placeholder {
                        placeholder_color
                    } else {
                        text_style.color
                    },
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let lines = window
                    .text_system()
                    .shape_text(display_text, font_size, &[run], Some(width), None)
                    .unwrap_or_default();

                let mut total_visual_lines = 0usize;
                for line in &lines {
                    total_visual_lines += line.wrap_boundaries.len() + 1;
                }
                let rows = total_visual_lines.max(min_lines);
                size(width, line_height * (rows as f32))
            },
        );
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let (display_text, is_placeholder) = input.display_string();
        let text_color = if is_placeholder {
            self.placeholder_color
        } else {
            style.color
        };

        let base_run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };

        let runs = if !is_placeholder && !input.masked {
            if let Some(marked) = input.marked_range.as_ref() {
                let start = marked.start.min(display_text.len());
                let end = marked.end.min(display_text.len()).max(start);
                vec![
                    TextRun {
                        len: start,
                        ..base_run.clone()
                    },
                    TextRun {
                        len: end - start,
                        underline: Some(UnderlineStyle {
                            color: Some(text_color),
                            thickness: px(1.0),
                            wavy: false,
                        }),
                        ..base_run.clone()
                    },
                    TextRun {
                        len: display_text.len() - end,
                        ..base_run
                    },
                ]
                .into_iter()
                .filter(|r| r.len > 0)
                .collect()
            } else {
                vec![base_run]
            }
        } else {
            vec![base_run]
        };

        let wrap_width = if input.multiline {
            Some(bounds.size.width.max(px(24.0)))
        } else {
            None
        };

        let lines: Vec<WrappedLine> = window
            .text_system()
            .shape_text(display_text, font_size, &runs, wrap_width, None)
            .map(|sv| sv.into_vec())
            .unwrap_or_default();

        let sel_start = if is_placeholder {
            0
        } else {
            input.content_to_display_offset(input.selected_range.start)
        };
        let sel_end = if is_placeholder {
            0
        } else {
            input.content_to_display_offset(input.selected_range.end)
        };
        let cursor_display = if is_placeholder {
            0
        } else {
            input.content_to_display_offset(input.cursor_offset())
        };

        let (selections, cursor) = if sel_start == sel_end {
            let pt = point_for_offset_in_lines(&lines, line_height, cursor_display);
            let quad = fill(
                Bounds::new(
                    point(bounds.left() + pt.x, bounds.top() + pt.y + px(1.0)),
                    size(px(2.0), (line_height - px(2.0)).max(px(10.0))),
                ),
                self.cursor_color,
            );
            (Vec::new(), Some(quad))
        } else {
            let quads = build_selection_quads(
                &lines,
                bounds,
                line_height,
                sel_start..sel_end,
                self.selection_color,
            );
            (quads, None)
        };

        TextPrepaint {
            lines,
            line_height,
            cursor,
            selections,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        for sel_quad in prepaint.selections.drain(..) {
            window.paint_quad(sel_quad);
        }

        let line_height = prepaint.line_height;
        let mut y = bounds.top();
        for line in &prepaint.lines {
            let _ = line.paint(
                point(bounds.left(), y),
                line_height,
                TextAlign::Left,
                Some(bounds),
                window,
                cx,
            );
            y += line_height * ((line.wrap_boundaries.len() + 1) as f32);
        }

        if focus_handle.is_focused(window) {
            if let Some(cursor) = prepaint.cursor.take() {
                window.paint_quad(cursor);
            }
        }

        let lines = std::mem::take(&mut prepaint.lines);
        self.input.update(cx, |input, _cx| {
            input.last_lines = lines;
            input.last_line_height = line_height;
            input.last_bounds = Some(bounds);
        });
    }
}

fn point_for_offset_in_lines(
    lines: &[WrappedLine],
    line_height: Pixels,
    target_offset: usize,
) -> Point<Pixels> {
    if lines.is_empty() {
        return point(px(0.0), px(0.0));
    }
    let mut byte_start = 0usize;
    let mut y = px(0.0);
    for (idx, line) in lines.iter().enumerate() {
        let byte_end = byte_start + line.len();
        if target_offset <= byte_end || idx + 1 == lines.len() {
            let local = target_offset.saturating_sub(byte_start).min(line.len());
            let pos = line
                .position_for_index(local, line_height)
                .unwrap_or_else(|| point(px(0.0), px(0.0)));
            return point(pos.x, y + pos.y);
        }
        byte_start = byte_end + 1;
        y += line_height * ((line.wrap_boundaries.len() + 1) as f32);
    }
    point(px(0.0), px(0.0))
}

fn offset_for_point_in_lines(
    lines: &[WrappedLine],
    line_height: Pixels,
    rel: Point<Pixels>,
) -> usize {
    if lines.is_empty() {
        return 0;
    }
    let mut byte_start = 0usize;
    let mut y = px(0.0);
    for (idx, line) in lines.iter().enumerate() {
        let block_h = line_height * ((line.wrap_boundaries.len() + 1) as f32);
        if rel.y < y + block_h || idx + 1 == lines.len() {
            let local_y = (rel.y - y).max(px(0.0)).min((block_h - px(1.0)).max(px(0.0)));
            let local = match line.closest_index_for_position(point(rel.x, local_y), line_height) {
                Ok(i) | Err(i) => i,
            };
            return byte_start + local;
        }
        byte_start += line.len() + 1;
        y += block_h;
    }
    byte_start
}

fn build_selection_quads(
    lines: &[WrappedLine],
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    selection: Range<usize>,
    color: Hsla,
) -> Vec<PaintQuad> {
    let mut quads = Vec::new();
    let mut byte_start = 0usize;
    let mut y = bounds.top();

    for line in lines {
        let line_len = line.len();
        let byte_end = byte_start + line_len;
        let rows = line.wrap_boundaries.len() + 1;

        if selection.end > byte_start && selection.start <= byte_end {
            let local_start = selection.start.saturating_sub(byte_start).min(line_len);
            let local_end = selection.end.saturating_sub(byte_start).min(line_len);

            let start_pt = line
                .position_for_index(local_start, line_height)
                .unwrap_or_else(|| point(px(0.0), px(0.0)));
            let end_pt = line
                .position_for_index(local_end, line_height)
                .unwrap_or_else(|| point(bounds.size.width, px(0.0)));

            let start_row = (start_pt.y / line_height).floor() as usize;
            let end_row = (end_pt.y / line_height).floor() as usize;

            for row in start_row..=end_row.min(rows.saturating_sub(1)) {
                let row_y = y + line_height * (row as f32);
                let left_x = if row == start_row {
                    bounds.left() + start_pt.x
                } else {
                    bounds.left()
                };
                let right_x = if row == end_row {
                    bounds.left() + end_pt.x
                } else {
                    bounds.right()
                };
                let width = (right_x - left_x).max(px(4.0));
                quads.push(fill(
                    Bounds::new(point(left_x, row_y), size(width, line_height)),
                    color,
                ));
            }
        }

        byte_start = byte_end + 1;
        y += line_height * (rows as f32);
    }

    quads
}
