//! Underline/strike geometry follows the native editor's own shaping engine.
//! Input, IME, selection and clipboard remain owned by Iced's TextEditor.
use crate::{AppMessage, message_body::{self, ComposerFormatting, ComposerHighlighter, ComposerHighlightSettings, InlineMark}};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer, widget::{Operation, Tree, tree}};
use iced::advanced::text::{Editor as _, Highlighter as _};
use iced::advanced::graphics::text::Editor;
use iced::{Border, Element, Event, Font, Length, Padding, Pixels, Point, Rectangle, Size, Theme, Vector};
use iced::widget::{text, text_editor};
use std::{cell::RefCell, ops::Deref, time::{Duration, Instant}};
use unicode_segmentation::UnicodeSegmentation;

/// The optional geometry editor receives exactly the same actions as the input
/// editor, including scrolling. It is allocated only when rich editing is shown.
pub struct Content {
    native: text_editor::Content,
    geometry: RefCell<Option<Geometry>>,
    revision: u64,
}

impl Content {
    pub fn new() -> Self { Self::with_text("") }
    pub fn with_text(value: &str) -> Self {
        Self { native: text_editor::Content::with_text(value), geometry: RefCell::new(None), revision: 0 }
    }
    pub fn perform(&mut self, action: text_editor::Action) {
        let scroll_before = self.geometry.get_mut().as_ref().map(|g| g.editor.buffer().scroll());
        if let Some(geometry) = self.geometry.get_mut() { geometry.editor.perform(action.clone()); }
        let is_edit_or_scroll = action.is_edit() || matches!(action, text_editor::Action::Scroll { .. });
        self.native.perform(action);
        let scroll_changed = self.geometry.get_mut().as_ref().map(|g| g.editor.buffer().scroll()) != scroll_before;
        if is_edit_or_scroll || scroll_changed {
            self.revision = self.revision.wrapping_add(1);
        }
    }
    pub fn move_to(&mut self, cursor: iced::advanced::text::editor::Cursor) {
        if let Some(geometry) = self.geometry.get_mut() { geometry.editor.move_to(cursor); }
        self.native.move_to(cursor);
        self.revision = self.revision.wrapping_add(1);
    }
}

impl Deref for Content {
    type Target = text_editor::Content;
    fn deref(&self) -> &Self::Target { &self.native }
}

struct Geometry {
    editor: Editor,
    highlighter: ComposerHighlighter,
    settings: ComposerHighlightSettings,
    bounds: Size,
    font: Font,
    size: f32,
    gutter: f32,
    painted_revision: Option<u64>,
    font_version: Option<iced::advanced::graphics::text::Version>,
    strokes: Vec<Stroke>,
    backgrounds: Vec<Stroke>,
    markers: Vec<Marker>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Stroke { bounds: Rectangle, color: Ink }

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ink { Text, Link, Color(u32), Background(u32), Code, Quote, QuoteBar }

#[derive(Clone, Debug, PartialEq)]
struct Marker { x: f32, y: f32, size: f32, text: String }

fn add_stroke(output: &mut Vec<Stroke>, bounds: Rectangle, color: Ink) {
    if let Some(last) = output.last_mut().filter(|last| last.color == color
        && (last.bounds.y - bounds.y).abs() < 0.01
        && bounds.x <= last.bounds.x + last.bounds.width + 0.5
        && last.bounds.x <= bounds.x + bounds.width + 0.5)
    {
        let right = (last.bounds.x + last.bounds.width).max(bounds.x + bounds.width);
        last.bounds.x = last.bounds.x.min(bounds.x);
        last.bounds.width = right - last.bounds.x;
    } else { output.push(Stroke { bounds, color }); }
}

fn flags(formatting: &ComposerFormatting, start: usize, length: usize) -> Vec<u8> {
    let mut output = vec![0; length];
    for range in &formatting.marks {
        let bit = match range.mark { InlineMark::Underline => 1, InlineMark::Strike => 2, _ => continue };
        let from = range.start.saturating_sub(start).min(length);
        let to = range.end.saturating_sub(start).min(length);
        for flag in &mut output[from..to.max(from)] { *flag |= bit; }
    }
    output
}

impl Geometry {
    fn new(content: &Content, settings: &ComposerHighlightSettings) -> Self {
        let mut editor = Editor::with_text(&content.text());
        editor.move_to(content.cursor());
        Self { editor, highlighter: ComposerHighlighter::new(settings), settings: settings.clone(),
            bounds: Size::ZERO, font: Font::default(), size: 0.0, gutter: 0.0, painted_revision: None, font_version: None,
            strokes: Vec::new(), backgrounds: Vec::new(), markers: Vec::new() }
    }

    fn update(&mut self, settings: &ComposerHighlightSettings, bounds: Size, font: Font, size: f32, gutter: f32) {
        let font_version = iced::advanced::graphics::text::font_system().read().expect("font system").version();
        if self.settings != *settings || self.bounds != bounds || self.font != font || self.size != size || self.gutter != gutter || self.font_version != Some(font_version) {
            self.painted_revision = None;
        }
        self.font_version = Some(font_version);
        self.highlighter.update(settings);
        self.settings = settings.clone();
        self.bounds = bounds;
        self.font = font;
        self.size = size;
        self.gutter = gutter;
        self.editor.update(bounds, font, Pixels(size), text::LineHeight::default(), text::Wrapping::Word, &mut self.highlighter);
    }

    fn paint(&mut self, revision: u64, theme: &Theme) {
        if self.painted_revision == Some(revision) { return; }
        self.editor.highlight(self.font, &mut self.highlighter,
            |highlight| message_body::composer_highlight_format(highlight, theme));
        self.backgrounds.clear();
        self.markers.clear();
        self.paint_structure();
        let buffer = self.editor.buffer();
        let mut line = None;
        let mut boundaries = Vec::new();
        for run in buffer.layout_runs() {
            let value = buffer.lines[run.line_i].text();
            let start = self.settings.line_starts.get(run.line_i).copied().unwrap_or(0);
            if line != Some(run.line_i) {
                boundaries.clear();
                boundaries.extend(value.grapheme_indices(true).map(|(byte, _)| byte));
                boundaries.push(value.len());
                line = Some(run.line_i);
            }
            for glyph in run.glyphs {
                let first = boundaries.partition_point(|byte| *byte <= glyph.start).saturating_sub(1);
                if let Some(color) = self.settings.formatting.highlight_at(start + first) {
                    add_stroke(
                        &mut self.backgrounds,
                        Rectangle {
                            x: glyph.x,
                            y: run.line_y - glyph.font_size * 0.9,
                            width: glyph.w,
                            height: glyph.font_size * 1.15,
                        },
                        Ink::Background(color),
                    );
                }
            }
        }
        if !self.settings.formatting.marks.iter().any(|range| matches!(range.mark, InlineMark::Underline | InlineMark::Strike)) {
            self.strokes.clear();
            self.painted_revision = Some(revision);
            return;
        }
        let buffer = self.editor.buffer();
        let mut underlines = Vec::new();
        let mut strikes = Vec::new();
        let mut line = None;
        let mut boundaries = Vec::new();
        let mut marked = Vec::new();
        for run in buffer.layout_runs() {
            let value = buffer.lines[run.line_i].text();
            let start = self.settings.line_starts.get(run.line_i).copied().unwrap_or(0);
            if line != Some(run.line_i) {
                boundaries.clear();
                boundaries.extend(value.grapheme_indices(true).map(|(byte, _)| byte));
                boundaries.push(value.len());
                marked = flags(&self.settings.formatting, start, boundaries.len().saturating_sub(1));
                line = Some(run.line_i);
            }
            for glyph in run.glyphs {
                let first = boundaries.partition_point(|byte| *byte <= glyph.start).saturating_sub(1);
                let end = boundaries.partition_point(|byte| *byte < glyph.end).min(marked.len());
                let bits = marked[first.min(marked.len())..end.max(first.min(marked.len()))]
                    .iter().fold(0, |all, flag| all | flag);
                let color = self.settings.formatting.color_at(start + first).map(Ink::Color).unwrap_or_else(|| {
                    if self.settings.formatting.links.iter().any(|range| range.start <= start + first && start + first < range.end) {
                        Ink::Link
                    } else { Ink::Text }
                });
                let thickness = (glyph.font_size / 16.0).max(1.0);
                if bits & 1 != 0 {
                    add_stroke(&mut underlines, Rectangle { x: glyph.x, y: run.line_y + glyph.font_size * 0.1,
                        width: glyph.w, height: thickness }, color);
                }
                if bits & 2 != 0 {
                    add_stroke(&mut strikes, Rectangle { x: glyph.x, y: run.line_y - glyph.font_size * 0.3,
                        width: glyph.w, height: thickness }, color);
                }
            }
        }
        underlines.extend(strikes);
        self.strokes = underlines;
        self.painted_revision = Some(revision);
    }

    fn paint_structure(&mut self) {
        let buffer = self.editor.buffer();
        let mut seen = None;
        for run in buffer.layout_runs() {
            let line_index = run.line_i;
            let first = seen != Some(line_index);
            seen = Some(line_index);
            let font_size = run.glyphs.first().map(|glyph| glyph.font_size).unwrap_or(self.size).max(1.0);
            let top = run.line_y - font_size * 0.9;
            let height = font_size * 1.25;
            let quoted = self.settings.formatting.quote_blocks.iter().any(|range| range.start <= line_index && line_index < range.end);
            let code = self.settings.formatting.code_blocks.iter().any(|range| range.start <= line_index && line_index < range.end);
            if code || quoted {
                self.backgrounds.push(Stroke {
                    bounds: Rectangle { x: 0.0, y: top, width: self.bounds.width.max(1.0), height },
                    color: if code { Ink::Code } else { Ink::Quote },
                });
            }
            if quoted && self.gutter > 0.0 {
                self.backgrounds.push(Stroke {
                    bounds: Rectangle { x: -self.gutter + 4.0, y: top, width: 3.0, height },
                    color: Ink::QuoteBar,
                });
            }
            if first {
                if let Some(list) = self.settings.formatting.lists.iter().find(|range| range.start <= line_index && line_index < range.end) {
                    let text = match list.kind {
                        message_body::ListKind::Unordered => "•".to_owned(),
                        message_body::ListKind::Ordered => format!("{}.", line_index - list.start + 1),
                    };
                    self.markers.push(Marker {
                        x: -self.gutter + if quoted { 16.0 } else { 4.0 },
                        y: top,
                        size: font_size,
                        text,
                    });
                }
            }
        }
    }
}

fn ink_color(ink: Ink, theme: &Theme) -> Option<iced::Color> {
    use crate::appearance::{tone, Tone};
    Some(match ink {
        Ink::Color(value) | Ink::Background(value) => crate::appearance::rgb(value),
        Ink::Text => tone(theme, Tone::Text),
        Ink::Link => tone(theme, Tone::Accent),
        Ink::Code | Ink::Quote => tone(theme, Tone::Canvas),
        Ink::QuoteBar => tone(theme, Tone::QuoteBar),
    })
}

#[derive(Debug, Clone, Copy)]
struct DragState {
    origin: Point,
    moved: bool,
}

#[derive(Debug, Clone, Copy)]
struct ScrollbarDrag {
    grab_offset_y: f32,
}

#[derive(Default)]
struct InteractionState {
    modifiers: iced::keyboard::Modifiers,
    last_click: Option<mouse::Click>,
    dragging: Option<DragState>,
    last_pointer: Option<Point>,
    next_auto_scroll: Option<Instant>,
    partial_scroll: f32,
    scrollbar_drag: Option<ScrollbarDrag>,
    scrollbar_hovered: bool,
}

struct FocusInner;

impl Operation for FocusInner {
    fn focusable(
        &mut self,
        _: Option<&iced::advanced::widget::Id>,
        _: Rectangle,
        state: &mut dyn iced::advanced::widget::operation::Focusable,
    ) {
        state.focus();
    }

    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
        visit(self);
    }
}

#[derive(Clone, Copy)]
struct ScrollbarMetrics {
    track: Rectangle,
    thumb: Rectangle,
    scroll_y: f32,
    max_scroll: f32,
    line_height: f32,
}

fn scrollbar_metrics(
    bounds: Rectangle,
    content: Option<&Content>,
    font_size: f32,
) -> Option<ScrollbarMetrics> {
    let content = content?;
    let guard = content.geometry.borrow();
    let geometry = guard.as_ref()?;
    let (scroll_y, content_height, viewport_height) = geometry.editor.scroll_metrics();
    let max_scroll = content_height - viewport_height;
    if max_scroll <= 2.0 || viewport_height <= 1.0 || bounds.height < 28.0 {
        return None;
    }
    let line_height = geometry
        .editor
        .buffer()
        .metrics()
        .line_height
        .max(font_size * 1.2)
        .max(12.0);
    let track = Rectangle {
        x: bounds.x + bounds.width - 10.0,
        y: bounds.y + 6.0,
        width: 10.0,
        height: (bounds.height - 12.0).max(16.0),
    };
    let thumb_height = ((viewport_height / content_height) * track.height).clamp(24.0, track.height);
    let ratio = (scroll_y / max_scroll).clamp(0.0, 1.0);
    let thumb_y = track.y + ratio * (track.height - thumb_height);
    let thumb = Rectangle {
        x: track.x,
        y: thumb_y,
        width: track.width,
        height: thumb_height,
    };
    Some(ScrollbarMetrics {
        track,
        thumb,
        scroll_y,
        max_scroll,
        line_height,
    })
}

fn clamped_text_point(pointer: Point, text_bounds: Rectangle, allow_edge_bleed: bool) -> Point {
    let (min_x, max_x) = if allow_edge_bleed {
        (-1.0, text_bounds.width + 1.0)
    } else {
        (0.0, text_bounds.width.max(0.0))
    };
    Point::new(
        (pointer.x - text_bounds.x).clamp(min_x, max_x),
        (pointer.y - text_bounds.y).clamp(0.0, (text_bounds.height - 1.0).max(0.0)),
    )
}

fn auto_scroll_step(overshoot: f32) -> (i32, Duration) {
    if overshoot > 72.0 {
        (2, Duration::from_millis(35))
    } else if overshoot > 24.0 {
        (1, Duration::from_millis(45))
    } else {
        (1, Duration::from_millis(80))
    }
}

/// Handles enhanced mouse selection, Shift+Click, double/triple-click+drag,
/// out-of-bounds drag clamping, edge auto-scroll, smooth wheel scrolling, and
/// optional vertical scrollbar dragging. Returns `true` when the event was
/// fully handled and should not be forwarded to the inner `TextEditor`.
#[allow(clippy::too_many_arguments)]
fn handle_editor_pointer(
    state: &mut InteractionState,
    inner: &mut Element<'_, AppMessage>,
    child_tree: &mut Tree,
    event: &Event,
    layout: Layout<'_>,
    cursor: mouse::Cursor,
    renderer: &iced::Renderer,
    shell: &mut Shell<'_, AppMessage>,
    padding: Padding,
    font_size: f32,
    content: Option<&Content>,
    on_action: fn(text_editor::Action) -> AppMessage,
) -> bool {
    let bounds = layout.bounds();
    let text_bounds = bounds.shrink(padding);

    match event {
        Event::Keyboard(
            iced::keyboard::Event::ModifiersChanged(modifiers)
            | iced::keyboard::Event::KeyPressed { modifiers, .. }
            | iced::keyboard::Event::KeyReleased { modifiers, .. },
        ) => {
            state.modifiers = *modifiers;
            false
        }
        Event::Window(iced::window::Event::Unfocused) => {
            state.dragging = None;
            state.scrollbar_drag = None;
            state.next_auto_scroll = None;
            state.last_pointer = None;
            false
        }
        Event::Window(iced::window::Event::RedrawRequested(now)) => {
            if state.dragging.is_some()
                && let Some(pointer) = state.last_pointer
            {
                let vertical_dir = if pointer.y < text_bounds.y {
                    Some((-1, text_bounds.y - pointer.y))
                } else if pointer.y > text_bounds.y + text_bounds.height {
                    Some((1, pointer.y - (text_bounds.y + text_bounds.height)))
                } else {
                    None
                };
                if let Some((dir, overshoot)) = vertical_dir {
                    let (step, interval) = auto_scroll_step(overshoot);
                    if state.next_auto_scroll.is_none_or(|next| *now >= next) {
                        shell.publish(on_action(text_editor::Action::Scroll {
                            lines: dir * step,
                        }));
                        let y = if dir < 0 {
                            0.0
                        } else {
                            (text_bounds.height - 1.0).max(0.0)
                        };
                        let x = (pointer.x - text_bounds.x)
                            .clamp(-1.0, text_bounds.width + 1.0);
                        shell.publish(on_action(text_editor::Action::Drag(Point::new(x, y))));
                        state.next_auto_scroll = Some(*now + interval);
                    }
                    if let Some(next) = state.next_auto_scroll {
                        shell.request_redraw_at(next);
                    }
                } else {
                    state.next_auto_scroll = None;
                }
            }
            false
        }
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
            let Some(pointer) = cursor.position() else {
                state.dragging = None;
                state.scrollbar_drag = None;
                state.next_auto_scroll = None;
                return false;
            };
            if !bounds.contains(pointer) {
                state.dragging = None;
                state.scrollbar_drag = None;
                state.next_auto_scroll = None;
                state.last_pointer = None;
                return false;
            }

            inner
                .as_widget_mut()
                .operate(child_tree, layout, renderer, &mut FocusInner);

            if let Some(sb) = scrollbar_metrics(bounds, content, font_size)
                && sb.track.contains(pointer)
            {
                let grab_offset_y = if sb.thumb.contains(pointer) {
                    pointer.y - sb.thumb.y
                } else {
                    let desired_thumb_y = (pointer.y - sb.thumb.height * 0.5)
                        .clamp(sb.track.y, sb.track.y + sb.track.height - sb.thumb.height);
                    let denom = (sb.track.height - sb.thumb.height).max(1.0);
                    let desired_scroll = ((desired_thumb_y - sb.track.y) / denom) * sb.max_scroll;
                    let delta = ((desired_scroll - sb.scroll_y) / sb.line_height).round() as i32;
                    if delta != 0 {
                        shell.publish(on_action(text_editor::Action::Scroll { lines: delta }));
                    }
                    sb.thumb.height * 0.5
                };
                state.scrollbar_drag = Some(ScrollbarDrag { grab_offset_y });
                state.dragging = None;
                state.next_auto_scroll = None;
                shell.capture_event();
                shell.request_redraw();
                return true;
            }

            let text_pos = clamped_text_point(pointer, text_bounds, false);
            state.last_pointer = Some(pointer);
            state.next_auto_scroll = None;

            if state.modifiers.shift() {
                state.last_click = None;
                state.dragging = Some(DragState {
                    origin: pointer,
                    moved: true,
                });
                shell.publish(on_action(text_editor::Action::Drag(text_pos)));
            } else {
                let click = mouse::Click::new(pointer, mouse::Button::Left, state.last_click);
                state.last_click = Some(click);
                state.dragging = Some(DragState {
                    origin: pointer,
                    moved: false,
                });
                match click.kind() {
                    mouse::click::Kind::Single => {
                        shell.publish(on_action(text_editor::Action::Click(text_pos)));
                    }
                    mouse::click::Kind::Double => {
                        shell.publish(on_action(text_editor::Action::Click(text_pos)));
                        shell.publish(on_action(text_editor::Action::SelectWord));
                    }
                    mouse::click::Kind::Triple => {
                        shell.publish(on_action(text_editor::Action::Click(text_pos)));
                        shell.publish(on_action(text_editor::Action::SelectLine));
                    }
                }
            }
            shell.capture_event();
            shell.request_redraw();
            true
        }
        Event::Mouse(mouse::Event::CursorMoved { .. }) => {
            if let Some(sb) = scrollbar_metrics(bounds, content, font_size) {
                let hovered = cursor
                    .position()
                    .is_some_and(|pos| sb.track.contains(pos));
                if hovered != state.scrollbar_hovered {
                    state.scrollbar_hovered = hovered;
                    shell.request_redraw();
                }
                if let Some(drag) = state.scrollbar_drag
                    && let Some(pointer) = cursor.position()
                {
                    let denom = (sb.track.height - sb.thumb.height).max(1.0);
                    let desired_thumb_y = (pointer.y - drag.grab_offset_y)
                        .clamp(sb.track.y, sb.track.y + sb.track.height - sb.thumb.height);
                    let desired_scroll = ((desired_thumb_y - sb.track.y) / denom) * sb.max_scroll;
                    let delta = ((desired_scroll - sb.scroll_y) / sb.line_height).round() as i32;
                    if delta != 0 {
                        shell.publish(on_action(text_editor::Action::Scroll { lines: delta }));
                    }
                    shell.capture_event();
                    return true;
                }
            } else if state.scrollbar_hovered {
                state.scrollbar_hovered = false;
                shell.request_redraw();
            }

            if let Some(drag) = &mut state.dragging
                && let Some(pointer) = cursor.position()
            {
                state.last_pointer = Some(pointer);
                if !drag.moved && pointer.distance(drag.origin) > 3.0 {
                    drag.moved = true;
                    state.last_click = None;
                }
                let text_pos = clamped_text_point(pointer, text_bounds, true);
                shell.publish(on_action(text_editor::Action::Drag(text_pos)));

                let outside_y = pointer.y < text_bounds.y
                    || pointer.y > text_bounds.y + text_bounds.height;
                if outside_y {
                    if state.next_auto_scroll.is_none() {
                        state.next_auto_scroll = Some(Instant::now());
                        shell.request_redraw();
                    }
                } else {
                    state.next_auto_scroll = None;
                }
                shell.capture_event();
                return true;
            }
            false
        }
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
            let was_active =
                state.dragging.take().is_some() || state.scrollbar_drag.take().is_some();
            state.next_auto_scroll = None;
            state.last_pointer = None;
            if was_active {
                shell.capture_event();
                shell.request_redraw();
                return true;
            }
            false
        }
        Event::Mouse(mouse::Event::WheelScrolled { delta }) if cursor.is_over(bounds) => {
            let line_px = (font_size * 1.3).max(14.0);
            let lines = match delta {
                mouse::ScrollDelta::Lines { y, .. } => {
                    if y.abs() > 0.0 {
                        -y.signum() * (y.abs() * 2.0).max(1.0)
                    } else {
                        0.0
                    }
                }
                mouse::ScrollDelta::Pixels { y, .. } => -y / line_px,
            };
            let total = lines + state.partial_scroll;
            state.partial_scroll = total.fract();
            let step = total.trunc() as i32;
            if step != 0 {
                shell.publish(on_action(text_editor::Action::Scroll { lines: step }));
                if state.dragging.is_some()
                    && let Some(pointer) = cursor.position()
                {
                    let text_pos = clamped_text_point(pointer, text_bounds, true);
                    shell.publish(on_action(text_editor::Action::Drag(text_pos)));
                }
            }
            shell.capture_event();
            true
        }
        _ => false,
    }
}

pub fn view<'a>(inner: impl Into<Element<'a, AppMessage>>, content: &'a Content,
    settings: ComposerHighlightSettings, size: u16, padding: Padding, max_height: f32, gutter: f32) -> Element<'a, AppMessage>
{
    Element::new(Decorated { inner: inner.into(), content, settings, size: f32::from(size), padding, max_height, gutter })
}

/// Wraps a standalone `TextEditor` (such as inline message editing) with the
/// same enhanced drag selection, Shift+Click, double/triple-click+drag, edge
/// auto-scroll, and smooth wheel scrolling.
pub fn selectable<'a>(
    inner: impl Into<Element<'a, AppMessage>>,
    padding: Padding,
    size: u16,
    on_action: fn(text_editor::Action) -> AppMessage,
) -> Element<'a, AppMessage> {
    Element::new(SelectableEditor {
        inner: inner.into(),
        padding,
        size: f32::from(size),
        on_action,
    })
}

struct SelectableEditor<'a> {
    inner: Element<'a, AppMessage>,
    padding: Padding,
    size: f32,
    on_action: fn(text_editor::Action) -> AppMessage,
}

impl Widget<AppMessage, Theme, iced::Renderer> for SelectableEditor<'_> {
    fn tag(&self) -> tree::Tag { tree::Tag::of::<InteractionState>() }
    fn state(&self) -> tree::State { tree::State::new(InteractionState::default()) }
    fn children(&self) -> Vec<Tree> { vec![Tree::new(&self.inner)] }
    fn diff(&self, tree: &mut Tree) { tree.diff_children(std::slice::from_ref(&self.inner)); }
    fn size(&self) -> Size<Length> { self.inner.as_widget().size() }
    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        self.inner.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
    }
    fn update(&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor, renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard, shell: &mut Shell<'_, AppMessage>, viewport: &Rectangle) {
        let state = tree.state.downcast_mut::<InteractionState>();
        if handle_editor_pointer(
            state,
            &mut self.inner,
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            shell,
            self.padding,
            self.size,
            None,
            self.on_action,
        ) {
            return;
        }
        self.inner.as_widget_mut().update(&mut tree.children[0], event, layout, cursor, renderer, clipboard, shell, viewport);
    }
    fn draw(&self, tree: &Tree, renderer: &mut iced::Renderer, theme: &Theme, style: &renderer::Style,
        layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle) {
        self.inner.as_widget().draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
    }
    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &iced::Renderer, operation: &mut dyn Operation) {
        self.inner.as_widget_mut().operate(&mut tree.children[0], layout, renderer, operation);
    }
    fn mouse_interaction(&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle, renderer: &iced::Renderer) -> mouse::Interaction {
        self.inner.as_widget().mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }
    fn overlay<'a>(&'a mut self, tree: &'a mut Tree, layout: Layout<'a>, renderer: &iced::Renderer,
        viewport: &Rectangle, translation: Vector) -> Option<overlay::Element<'a, AppMessage, Theme, iced::Renderer>> {
        self.inner.as_widget_mut().overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

struct Decorated<'a> {
    inner: Element<'a, AppMessage>, content: &'a Content,
    settings: ComposerHighlightSettings, size: f32, padding: Padding, max_height: f32, gutter: f32,
}

impl Widget<AppMessage, Theme, iced::Renderer> for Decorated<'_> {
    fn tag(&self) -> tree::Tag { tree::Tag::of::<InteractionState>() }
    fn state(&self) -> tree::State { tree::State::new(InteractionState::default()) }
    fn children(&self) -> Vec<Tree> { vec![Tree::new(&self.inner)] }
    fn diff(&self, tree: &mut Tree) { tree.diff_children(std::slice::from_ref(&self.inner)); }
    fn size(&self) -> Size<Length> { self.inner.as_widget().size() }
    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        use iced::advanced::text::Renderer as _;
        let node = self.inner.as_widget_mut().layout(&mut tree.children[0], renderer, limits);
        let mut geometry = self.content.geometry.borrow_mut();
        let geometry = geometry.get_or_insert_with(|| Geometry::new(self.content, &self.settings));
        geometry.update(&self.settings, Size::new((node.size().width - self.padding.x()).max(0.0),
            (limits.max().height.min(self.max_height) - self.padding.y()).max(0.0)), renderer.default_font(), self.size, self.gutter);
        node
    }
    fn update(&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor, renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard, shell: &mut Shell<'_, AppMessage>, viewport: &Rectangle) {
        let state = tree.state.downcast_mut::<InteractionState>();
        if handle_editor_pointer(
            state,
            &mut self.inner,
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            shell,
            self.padding,
            self.size,
            Some(self.content),
            AppMessage::DraftAction,
        ) {
            return;
        }
        self.inner.as_widget_mut().update(&mut tree.children[0], event, layout, cursor, renderer, clipboard, shell, viewport);
    }
    fn draw(&self, tree: &Tree, renderer: &mut iced::Renderer, theme: &Theme, style: &renderer::Style,
        layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle) {
        use iced::advanced::Renderer as _;
        if let Some(geometry) = self.content.geometry.borrow_mut().as_mut() {
            geometry.paint(self.content.revision, theme);
        }
        // Keep native editor primitives at the local origin. Rendering the
        // same editor at an absolute Y offset loses glyphs on the tested Iced
        // wgpu path; a renderer translation preserves glyphs, caret and clip.
        // Input/layout/IME operations keep their normal window coordinates.
        let Some(outer) = layout.bounds().intersection(viewport) else { return; };
        let Some(clip) = layout.bounds().shrink(self.padding).intersection(&outer) else { return; };
        let origin = layout.bounds().position() + Vector::new(self.padding.left, self.padding.top);
        if let Some(geometry) = self.content.geometry.borrow().as_ref() {
            for background in &geometry.backgrounds {
                let translated = background.bounds + Vector::new(origin.x, origin.y);
                let limit = if background.bounds.x < 0.0 { &outer } else { &clip };
                if let Some(bounds) = translated.intersection(limit) {
                    let Some(color) = ink_color(background.color, theme) else { continue; };
                    renderer.fill_quad(renderer::Quad { bounds, ..Default::default() }, color);
                }
            }
            use iced::advanced::text::Renderer as _;
            for marker in &geometry.markers {
                renderer.fill_text(
                    iced::advanced::text::Text {
                        content: marker.text.clone(),
                        bounds: Size::new(self.gutter.max(marker.size), marker.size * 1.4),
                        size: Pixels(marker.size),
                        line_height: iced::advanced::text::LineHeight::default(),
                        font: crate::typography::regular(),
                        align_x: iced::advanced::text::Alignment::Left,
                        align_y: iced::alignment::Vertical::Top,
                        shaping: iced::advanced::text::Shaping::Advanced,
                        wrapping: iced::advanced::text::Wrapping::None,
                    },
                    iced::Point::new(origin.x + marker.x, origin.y + marker.y),
                    crate::appearance::tone(theme, crate::appearance::Tone::Secondary),
                    outer,
                );
            }
        }
        let position = layout.position();
        let translation = Vector::new(position.x, position.y);
        let node = layout::Node::new(layout.bounds().size());
        renderer.with_translation(translation, |renderer| {
            self.inner.as_widget().draw(&tree.children[0], renderer, theme, style, Layout::new(&node),
                cursor, &(*viewport - translation));
        });
        if let Some(geometry) = self.content.geometry.borrow_mut().as_mut() {
            for stroke in &geometry.strokes {
                let translated = stroke.bounds + Vector::new(origin.x, origin.y);
                if let Some(bounds) = translated.intersection(&clip) {
                    let Some(color) = ink_color(stroke.color, theme) else { continue; };
                    renderer.fill_quad(renderer::Quad { bounds, ..Default::default() }, color);
                }
            }
        }
        if let Some(sb) = scrollbar_metrics(layout.bounds(), Some(self.content), self.size) {
            let state = tree.state.downcast_ref::<InteractionState>();
            let active = state.scrollbar_drag.is_some() || state.scrollbar_hovered;
            let bar_width = if active { 6.0 } else { 4.0 };
            let thumb_bounds = Rectangle {
                x: layout.bounds().x + layout.bounds().width - bar_width - 2.0,
                y: sb.thumb.y,
                width: bar_width,
                height: sb.thumb.height,
            };
            if let Some(visible_thumb) = thumb_bounds.intersection(&outer) {
                let color = crate::appearance::tone(
                    theme,
                    if active {
                        crate::appearance::Tone::Muted
                    } else {
                        crate::appearance::Tone::Border
                    },
                );
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: visible_thumb,
                        border: Border::default().rounded(bar_width * 0.5),
                        ..Default::default()
                    },
                    color,
                );
            }
        }
    }
    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &iced::Renderer, operation: &mut dyn Operation) {
        self.inner.as_widget_mut().operate(&mut tree.children[0], layout, renderer, operation);
    }
    fn mouse_interaction(&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle, renderer: &iced::Renderer) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<InteractionState>();
        if state.scrollbar_drag.is_some() {
            return mouse::Interaction::Grabbing;
        }
        if let Some(sb) = scrollbar_metrics(layout.bounds(), Some(self.content), self.size)
            && cursor.position().is_some_and(|pos| sb.track.contains(pos))
        {
            return mouse::Interaction::Pointer;
        }
        if state.dragging.is_some() {
            return mouse::Interaction::Text;
        }
        self.inner.as_widget().mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }
    fn overlay<'a>(&'a mut self, tree: &'a mut Tree, layout: Layout<'a>, renderer: &iced::Renderer,
        viewport: &Rectangle, translation: Vector) -> Option<overlay::Element<'a, AppMessage, Theme, iced::Renderer>> {
        self.inner.as_widget_mut().overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn shaped(value: &str, formatting: ComposerFormatting, width: f32, height: f32) -> Content {
        static FONTS: std::sync::Once = std::sync::Once::new();
        FONTS.call_once(|| {
            iced::advanced::graphics::text::font_system().write().unwrap()
                .load_font(std::borrow::Cow::Borrowed(crate::typography::REGULAR_BYTES));
        });
        let content = Content::with_text(value);
        let gutter = message_body::composer_gutter(&formatting);
        let settings = ComposerHighlightSettings::new(value, formatting, 16);
        let mut geometry = Geometry::new(&content, &settings);
        geometry.update(&settings, Size::new(width, height), crate::typography::regular(), 16.0, gutter);
        geometry.paint(content.revision, &Theme::Dark);
        *content.geometry.borrow_mut() = Some(geometry);
        content
    }

    #[test]
    fn native_replacement_and_cursor_are_shared_after_a_zwj_selection() {
        let mut formatting = ComposerFormatting::default();
        formatting.toggle_mark(1, 2, InlineMark::Underline);
        let mut content = shaped("A👩‍💻B", formatting, 300.0, 120.0);
        content.move_to(message_body::editor_cursor_for_selection("A👩‍💻B", (1, 2)));
        content.perform(text_editor::Action::Edit(text_editor::Edit::Paste(std::sync::Arc::new("🌍".into()))));
        assert_eq!(content.text(), "A🌍B");
        let geometry = content.geometry.borrow();
        let editor = &geometry.as_ref().unwrap().editor;
        assert_eq!(editor.line(0).unwrap().text, "A🌍B");
        assert_eq!(editor.cursor(), content.cursor());
    }

    #[test]
    fn wrapping_and_scrolling_keep_decoration_geometry_inside_the_visible_lines() {
        let value = "Texto longo de teste ".repeat(40);
        let mut formatting = ComposerFormatting::default();
        formatting.toggle_mark(0, value.graphemes(true).count(), InlineMark::Underline);
        let mut content = shaped(&value, formatting, 120.0, 80.0);
        let before = content.geometry.borrow().as_ref().unwrap().strokes.clone();
        assert!(before.len() >= 3);
        assert!(before.iter().all(|stroke| stroke.bounds.width > 0.0 && stroke.bounds.width <= 121.0));
        content.perform(text_editor::Action::Scroll { lines: 4 });
        let mut geometry = content.geometry.borrow_mut();
        let geometry = geometry.as_mut().unwrap();
        geometry.paint(content.revision, &Theme::Dark);
        assert!(geometry.editor.buffer().scroll().line > 0 || geometry.editor.buffer().scroll().vertical > 0.0);
        assert!(!geometry.strokes.is_empty());
        assert!(geometry.strokes.iter().all(|stroke| stroke.bounds.y < 100.0));
    }
    #[test]
    fn grapheme_marks_remain_half_open_and_do_not_bleed_into_the_next_line() {
        let mut formatting = ComposerFormatting::default();
        formatting.toggle_mark(1, 3, InlineMark::Underline);
        formatting.toggle_mark(2, 4, InlineMark::Strike);
        assert_eq!(flags(&formatting, 0, 5), [0, 1, 3, 2, 0]);
        assert_eq!(flags(&formatting, 3, 3), [2, 0, 0]);
    }

    #[test]
    fn lists_quotes_and_code_are_drawn_inside_the_input() {
        let text = "um\ndois\ncitacao\ncodigo";
        let mut formatting = ComposerFormatting::default();
        formatting.toggle_list(text, (0, 2), message_body::ListKind::Ordered);
        formatting.toggle_list(text, (3, 7), message_body::ListKind::Unordered);
        formatting.toggle_quote(text, (8, 15));
        formatting.toggle_code_block(text, (16, 22));
        let content = shaped(text, formatting, 300.0, 160.0);
        let geometry = content.geometry.borrow();
        let geometry = geometry.as_ref().unwrap();
        assert_eq!(geometry.markers.iter().map(|marker| marker.text.as_str()).collect::<Vec<_>>(), ["1.", "•"]);
        assert!(geometry.backgrounds.iter().any(|stroke| stroke.color == Ink::QuoteBar && stroke.bounds.x < 0.0));
        assert!(geometry.backgrounds.iter().any(|stroke| stroke.color == Ink::Code && stroke.bounds.width > 0.0));
    }

    #[test]
    fn highlight_geometry_tracks_the_same_shaped_glyphs_as_underlines() {
        let mut formatting = ComposerFormatting::default();
        formatting.set_highlight(0, 5, Some(0xfdd472));
        let content = shaped("Atenção", formatting, 300.0, 80.0);
        let geometry = content.geometry.borrow();
        let geometry = geometry.as_ref().unwrap();
        assert!(!geometry.backgrounds.is_empty());
        assert!(geometry.backgrounds.iter().all(|stroke| {
            stroke.bounds.width > 0.0 && stroke.bounds.height > 0.0
        }));
    }
    #[test]
    fn strokes_join_visual_neighbors_but_never_cross_a_gap_or_a_line() {
        let mut output = Vec::new();
        let rect = |x, y| Rectangle { x, y, width: 10.0, height: 1.0 };
        add_stroke(&mut output, rect(20.0, 12.0), Ink::Text);
        add_stroke(&mut output, rect(10.0, 12.0), Ink::Text);
        assert_eq!(output[0].bounds.width, 20.0);
        add_stroke(&mut output, rect(40.0, 12.0), Ink::Text);
        add_stroke(&mut output, rect(50.0, 30.0), Ink::Text);
        assert_eq!(output.len(), 3);
    }
}
