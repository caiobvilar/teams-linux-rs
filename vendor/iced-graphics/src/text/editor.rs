//! Draw and edit text.
use crate::core::text::editor::{
    self, Action, Cursor, Direction, Edit, Motion, Position, Selection,
};
use crate::core::text::highlighter::{self, Highlighter};
use crate::core::text::{LineHeight, Wrapping};
use crate::core::{Font, Pixels, Point, Rectangle, Size};
use crate::text;

use cosmic_text::Edit as _;

use std::borrow::Cow;
use std::fmt;
use std::sync::{self, Arc, RwLock};

/// A multi-line text editor.
#[derive(Debug, PartialEq)]
pub struct Editor(Option<Arc<Internal>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SelectionGranularity {
    #[default]
    Char,
    Word {
        anchor_start: cosmic_text::Cursor,
        anchor_end: cosmic_text::Cursor,
    },
    Line {
        anchor_line: usize,
    },
}

struct Internal {
    editor: cosmic_text::Editor<'static>,
    selection: RwLock<Option<Selection>>,
    selection_granularity: SelectionGranularity,
    font: Font,
    bounds: Size,
    topmost_line_changed: Option<usize>,
    version: text::Version,
}

impl Editor {
    /// Creates a new empty [`Editor`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the buffer of the [`Editor`].
    pub fn buffer(&self) -> &cosmic_text::Buffer {
        buffer_from_editor(&self.internal().editor)
    }

    /// Returns `(scroll_y, content_height, viewport_height)` in logical pixels.
    pub fn scroll_metrics(&self) -> (f32, f32, f32) {
        let internal = self.internal();
        let buffer = buffer_from_editor(&internal.editor);
        let metrics = buffer.metrics();
        let default_lh = metrics.line_height.max(1.0);
        let chars_per_line = if internal.bounds.width > 0.0 && metrics.font_size > 0.0 {
            (internal.bounds.width / (metrics.font_size * 0.52)).max(1.0)
        } else {
            80.0
        };
        let scroll = buffer.scroll();
        let mut scroll_y = scroll.vertical;
        let mut total_height = 0.0;
        for (idx, line) in buffer.lines.iter().enumerate() {
            let line_h = if let Some(layout) = line.layout_opt() {
                if layout.is_empty() {
                    default_lh
                } else {
                    layout
                        .iter()
                        .map(|l| l.line_height_opt.unwrap_or(default_lh))
                        .sum()
                }
            } else {
                let wraps = ((line.text().chars().count() as f32) / chars_per_line)
                    .ceil()
                    .max(1.0);
                wraps * default_lh
            };
            if idx < scroll.line {
                scroll_y += line_h;
            }
            total_height += line_h;
        }
        let viewport_height = internal.bounds.height.max(0.0);
        let max_scroll = (total_height - viewport_height).max(0.0);
        (scroll_y.clamp(0.0, max_scroll), total_height, viewport_height)
    }

    /// Creates a [`Weak`] reference to the [`Editor`].
    ///
    /// This is useful to avoid cloning the [`Editor`] when
    /// referential guarantees are unnecessary. For instance,
    /// when creating a rendering tree.
    pub fn downgrade(&self) -> Weak {
        let editor = self.internal();

        Weak {
            raw: Arc::downgrade(editor),
            bounds: editor.bounds,
        }
    }

    fn internal(&self) -> &Arc<Internal> {
        self.0
            .as_ref()
            .expect("Editor should always be initialized")
    }

    fn with_internal_mut<T>(
        &mut self,
        f: impl FnOnce(&mut Internal) -> T,
    ) -> T {
        let editor =
            self.0.take().expect("Editor should always be initialized");

        // TODO: Handle multiple strong references somehow
        let mut internal = Arc::try_unwrap(editor)
            .expect("Editor cannot have multiple strong references");

        // Clear cursor cache
        let _ = internal
            .selection
            .write()
            .expect("Write to cursor cache")
            .take();

        let result = f(&mut internal);

        self.0 = Some(Arc::new(internal));

        result
    }
}

impl editor::Editor for Editor {
    type Font = Font;

    fn with_text(text: &str) -> Self {
        let mut buffer = cosmic_text::Buffer::new_empty(cosmic_text::Metrics {
            font_size: 1.0,
            line_height: 1.0,
        });

        let mut font_system =
            text::font_system().write().expect("Write font system");

        buffer.set_text(
            font_system.raw(),
            text,
            &cosmic_text::Attrs::new(),
            cosmic_text::Shaping::Advanced,
            None,
        );

        Editor(Some(Arc::new(Internal {
            editor: cosmic_text::Editor::new(buffer),
            version: font_system.version(),
            ..Default::default()
        })))
    }

    fn is_empty(&self) -> bool {
        let buffer = self.buffer();

        buffer.lines.is_empty()
            || (buffer.lines.len() == 1 && buffer.lines[0].text().is_empty())
    }

    fn line(&self, index: usize) -> Option<editor::Line<'_>> {
        self.buffer().lines.get(index).map(|line| editor::Line {
            text: Cow::Borrowed(line.text()),
            ending: match line.ending() {
                cosmic_text::LineEnding::Lf => editor::LineEnding::Lf,
                cosmic_text::LineEnding::CrLf => editor::LineEnding::CrLf,
                cosmic_text::LineEnding::Cr => editor::LineEnding::Cr,
                cosmic_text::LineEnding::LfCr => editor::LineEnding::LfCr,
                cosmic_text::LineEnding::None => editor::LineEnding::None,
            },
        })
    }

    fn line_count(&self) -> usize {
        self.buffer().lines.len()
    }

    fn copy(&self) -> Option<String> {
        self.internal().editor.copy_selection()
    }

    fn selection(&self) -> editor::Selection {
        let internal = self.internal();

        if let Ok(Some(cursor)) = internal.selection.read().as_deref() {
            return cursor.clone();
        }

        let cursor = internal.editor.cursor();
        let buffer = buffer_from_editor(&internal.editor);

        let selection = match internal.editor.selection_bounds() {
            Some((start, end)) if start != end => {
                let mut regions = Vec::new();
                let newline_pill = (buffer.metrics().font_size * 0.4).max(6.0);
                let max_width = internal.bounds.width.max(0.0);
                let mut runs = buffer.layout_runs().peekable();

                while let Some(run) = runs.next() {
                    if run.line_i < start.line || run.line_i > end.line {
                        continue;
                    }

                    let from = if run.line_i == start.line {
                        start.index
                    } else {
                        0
                    };
                    let to = if run.line_i == end.line {
                        end.index
                    } else {
                        run.text.len()
                    };

                    let is_last_visual_of_line = runs
                        .peek()
                        .is_none_or(|next| next.line_i != run.line_i);

                    if run.glyphs.is_empty() {
                        if run.line_i < end.line {
                            let width = if max_width > 0.0 {
                                newline_pill.min(max_width)
                            } else {
                                newline_pill
                            };
                            regions.push(Rectangle {
                                x: 0.0,
                                y: run.line_top,
                                width,
                                height: run.line_height,
                            });
                        }
                        continue;
                    }

                    let mut current_span: Option<(f32, f32)> = None;
                    for glyph in run.glyphs {
                        if glyph.end <= from || glyph.start >= to {
                            if let Some((min_x, max_x)) = current_span.take() {
                                if max_x > min_x {
                                    regions.push(Rectangle {
                                        x: min_x,
                                        y: run.line_top,
                                        width: max_x - min_x,
                                        height: run.line_height,
                                    });
                                }
                            }
                            continue;
                        }

                        let (gx0, gx1) = glyph_slice_x(run.text, glyph, from, to);
                        current_span = match current_span {
                            Some((min_x, max_x)) => {
                                Some((min_x.min(gx0), max_x.max(gx1)))
                            }
                            None => Some((gx0, gx1)),
                        };
                    }

                    if let Some((min_x, mut max_x)) = current_span.take() {
                        if is_last_visual_of_line && run.line_i < end.line {
                            max_x += 4.0;
                            if max_width > 0.0 {
                                max_x = max_x.min(max_width);
                            }
                        }
                        if max_x > min_x {
                            regions.push(Rectangle {
                                x: min_x,
                                y: run.line_top,
                                width: max_x - min_x,
                                height: run.line_height,
                            });
                        }
                    } else if is_last_visual_of_line
                        && run.line_i < end.line
                        && from == run.text.len()
                    {
                        let x = run
                            .glyphs
                            .last()
                            .map(|g| g.x + g.w)
                            .unwrap_or(0.0);
                        let width = if max_width > 0.0 {
                            (newline_pill).min((max_width - x).max(0.0))
                        } else {
                            newline_pill
                        };
                        if width > 0.0 {
                            regions.push(Rectangle {
                                x,
                                y: run.line_top,
                                width,
                                height: run.line_height,
                            });
                        }
                    }
                }

                Selection::Range(regions)
            }
            _ => {
                let mut caret_pos = None;
                let mut prev_same_line: Option<(f32, f32)> = None;
                let mut runs = buffer.layout_runs().peekable();

                while let Some(run) = runs.next() {
                    if run.line_i != cursor.line {
                        if run.line_i > cursor.line {
                            break;
                        }
                        continue;
                    }

                    if run.glyphs.is_empty() {
                        caret_pos = Some(Point::new(0.0, run.line_top));
                        break;
                    }

                    let first_start =
                        run.glyphs.first().map(|g| g.start).unwrap_or(0);
                    let last_end =
                        run.glyphs.last().map(|g| g.end).unwrap_or(0);
                    let is_last_visual_of_line = runs
                        .peek()
                        .is_none_or(|next| next.line_i != run.line_i);

                    if cursor.index < first_start {
                        if let Some((px, py)) = prev_same_line {
                            caret_pos = Some(Point::new(px, py));
                        } else {
                            caret_pos = Some(Point::new(0.0, run.line_top));
                        }
                        break;
                    }

                    let matches_here = match cursor.affinity {
                        cosmic_text::Affinity::Before => {
                            cursor.index <= last_end || is_last_visual_of_line
                        }
                        cosmic_text::Affinity::After => {
                            cursor.index < last_end || is_last_visual_of_line
                        }
                    };

                    let end_x = run
                        .glyphs
                        .last()
                        .map(|g| {
                            if g.level.is_rtl() {
                                g.x
                            } else {
                                g.x + g.w
                            }
                        })
                        .unwrap_or(0.0);

                    if matches_here {
                        let x = caret_x_in_run(&run, cursor.index)
                            .unwrap_or(end_x);
                        caret_pos = Some(Point::new(x, run.line_top));
                        break;
                    }

                    prev_same_line = Some((end_x, run.line_top));
                }

                let point = caret_pos.unwrap_or_else(|| {
                    Point::new(0.0, -buffer.metrics().line_height * 2.0)
                });
                Selection::Caret(point)
            }
        };

        *internal.selection.write().expect("Write to cursor cache") =
            Some(selection.clone());

        selection
    }

    fn cursor(&self) -> Cursor {
        let editor = &self.internal().editor;
        let active = editor.cursor();

        if let Some((start, end)) = editor.selection_bounds()
            && start != end
        {
            let (position, selection) = if active == start {
                (start, end)
            } else {
                (end, start)
            };

            return Cursor {
                position: Position {
                    line: position.line,
                    column: position.index,
                },
                selection: Some(Position {
                    line: selection.line,
                    column: selection.index,
                }),
            };
        }

        Cursor {
            position: Position {
                line: active.line,
                column: active.index,
            },
            selection: None,
        }
    }

    fn perform(&mut self, action: Action) {
        let mut font_system =
            text::font_system().write().expect("Write font system");

        self.with_internal_mut(|internal| {
            let editor = &mut internal.editor;

            match action {
                // Motion events
                Action::Move(motion) => {
                    internal.selection_granularity = SelectionGranularity::Char;

                    if let Some((start, end)) = editor.selection_bounds() {
                        editor.set_selection(cosmic_text::Selection::None);

                        match motion {
                            // These motions are performed as-is even when a selection
                            // is present
                            Motion::Home
                            | Motion::End
                            | Motion::DocumentStart
                            | Motion::DocumentEnd => {
                                editor.action(
                                    font_system.raw(),
                                    cosmic_text::Action::Motion(to_motion(
                                        motion,
                                    )),
                                );
                            }
                            // Other motions simply move the cursor to one end of the selection
                            _ => editor.set_cursor(match motion.direction() {
                                Direction::Left => start,
                                Direction::Right => end,
                            }),
                        }
                    } else {
                        editor.action(
                            font_system.raw(),
                            cosmic_text::Action::Motion(to_motion(motion)),
                        );
                    }
                }

                // Selection events
                Action::Select(motion) => {
                    internal.selection_granularity = SelectionGranularity::Char;
                    let cursor = editor.cursor();

                    if let Some((start, end)) = editor.selection_bounds() {
                        if !matches!(
                            editor.selection(),
                            cosmic_text::Selection::Normal(_)
                        ) {
                            let (anchor, active) = if cursor == start {
                                (end, start)
                            } else {
                                (start, end)
                            };
                            editor.set_selection(
                                cosmic_text::Selection::Normal(anchor),
                            );
                            editor.set_cursor(active);
                        }
                    } else {
                        editor.set_selection(cosmic_text::Selection::Normal(
                            cursor,
                        ));
                    }

                    editor.action(
                        font_system.raw(),
                        cosmic_text::Action::Motion(to_motion(motion)),
                    );

                    // Deselect if selection matches cursor position
                    if let Some((start, end)) = editor.selection_bounds()
                        && start.line == end.line
                        && start.index == end.index
                    {
                        editor.set_selection(cosmic_text::Selection::None);
                    }
                }
                Action::SelectWord => {
                    let cursor = editor.cursor();
                    let (start_idx, end_idx) = {
                        let buffer = buffer_from_editor(editor);
                        buffer
                            .lines
                            .get(cursor.line)
                            .map(|line| {
                                word_bounds(
                                    line.text(),
                                    cursor.index,
                                    cursor.affinity,
                                )
                            })
                            .unwrap_or((cursor.index, cursor.index))
                    };
                    let anchor_start = cosmic_text::Cursor::new(
                        cursor.line,
                        start_idx,
                    );
                    let anchor_end = cosmic_text::Cursor::new_with_affinity(
                        cursor.line,
                        end_idx,
                        cosmic_text::Affinity::Before,
                    );

                    if start_idx < end_idx {
                        editor.set_selection(cosmic_text::Selection::Normal(
                            anchor_start,
                        ));
                        editor.set_cursor(anchor_end);
                    } else {
                        editor.set_selection(cosmic_text::Selection::None);
                    }
                    internal.selection_granularity =
                        SelectionGranularity::Word {
                            anchor_start,
                            anchor_end,
                        };
                }
                Action::SelectLine => {
                    let cursor = editor.cursor();
                    let line_len = {
                        let buffer = buffer_from_editor(editor);
                        buffer
                            .lines
                            .get(cursor.line)
                            .map(|line| line.text().len())
                            .unwrap_or(0)
                    };
                    let line_start = cosmic_text::Cursor::new(cursor.line, 0);
                    let line_end = cosmic_text::Cursor::new_with_affinity(
                        cursor.line,
                        line_len,
                        cosmic_text::Affinity::Before,
                    );
                    if line_len > 0 {
                        editor.set_selection(cosmic_text::Selection::Normal(
                            line_start,
                        ));
                        editor.set_cursor(line_end);
                    } else {
                        editor.set_selection(cosmic_text::Selection::None);
                        editor.set_cursor(line_start);
                    }
                    internal.selection_granularity =
                        SelectionGranularity::Line {
                            anchor_line: cursor.line,
                        };
                }
                Action::SelectAll => {
                    internal.selection_granularity = SelectionGranularity::Char;
                    let buffer = buffer_from_editor(editor);

                    if buffer.lines.len() > 1
                        || buffer
                            .lines
                            .first()
                            .is_some_and(|line| !line.text().is_empty())
                    {
                        let cursor = editor.cursor();

                        editor.set_selection(cosmic_text::Selection::Normal(
                            cosmic_text::Cursor {
                                line: 0,
                                index: 0,
                                ..cursor
                            },
                        ));

                        editor.action(
                            font_system.raw(),
                            cosmic_text::Action::Motion(
                                cosmic_text::Motion::BufferEnd,
                            ),
                        );
                    }
                }

                // Editing events
                Action::Edit(edit) => {
                    internal.selection_granularity = SelectionGranularity::Char;
                    let topmost_line_before_edit = editor
                        .selection_bounds()
                        .map(|(start, _)| start)
                        .unwrap_or_else(|| editor.cursor())
                        .line;

                    match edit {
                        Edit::Insert(c) => {
                            editor.action(
                                font_system.raw(),
                                cosmic_text::Action::Insert(c),
                            );
                        }
                        Edit::Paste(text) => {
                            editor.insert_string(&text, None);
                        }
                        Edit::Indent => {
                            editor.action(
                                font_system.raw(),
                                cosmic_text::Action::Indent,
                            );
                        }
                        Edit::Unindent => {
                            editor.action(
                                font_system.raw(),
                                cosmic_text::Action::Unindent,
                            );
                        }
                        Edit::Enter => {
                            editor.action(
                                font_system.raw(),
                                cosmic_text::Action::Enter,
                            );
                        }
                        Edit::Backspace => {
                            editor.action(
                                font_system.raw(),
                                cosmic_text::Action::Backspace,
                            );
                        }
                        Edit::Delete => {
                            editor.action(
                                font_system.raw(),
                                cosmic_text::Action::Delete,
                            );
                        }
                    }

                    let cursor = editor.cursor();
                    let selection_start = editor
                        .selection_bounds()
                        .map(|(start, _)| start)
                        .unwrap_or(cursor);

                    internal.topmost_line_changed = Some(
                        selection_start.line.min(topmost_line_before_edit),
                    );
                }

                // Mouse events
                Action::Click(position) => {
                    internal.selection_granularity = SelectionGranularity::Char;
                    editor.set_selection(cosmic_text::Selection::None);
                    let hit = {
                        let buffer = buffer_from_editor(editor);
                        hit_test(buffer, position.x, position.y)
                    };
                    if let Some(new_cursor) = hit {
                        editor.set_cursor(new_cursor);
                    }
                }
                Action::Drag(position) => {
                    let hit = {
                        let buffer = buffer_from_editor(editor);
                        hit_test(buffer, position.x, position.y)
                    };
                    let Some(hit_cursor) = hit else {
                        return;
                    };

                    match internal.selection_granularity {
                        SelectionGranularity::Char => {
                            if editor.selection()
                                == cosmic_text::Selection::None
                            {
                                let anchor = editor.cursor();
                                editor.set_selection(
                                    cosmic_text::Selection::Normal(anchor),
                                );
                            }
                            editor.set_cursor(hit_cursor);

                            // Deselect if selection matches cursor position
                            if let Some((start, end)) = editor.selection_bounds()
                                && start.line == end.line
                                && start.index == end.index
                            {
                                editor.set_selection(
                                    cosmic_text::Selection::None,
                                );
                            }
                        }
                        SelectionGranularity::Word {
                            anchor_start,
                            anchor_end,
                        } => {
                            let (w_start, w_end) = {
                                let buffer = buffer_from_editor(editor);
                                buffer
                                    .lines
                                    .get(hit_cursor.line)
                                    .map(|line| {
                                        word_bounds(
                                            line.text(),
                                            hit_cursor.index,
                                            hit_cursor.affinity,
                                        )
                                    })
                                    .unwrap_or((
                                        hit_cursor.index,
                                        hit_cursor.index,
                                    ))
                            };
                            let hit_start = cosmic_text::Cursor::new(
                                hit_cursor.line,
                                w_start,
                            );
                            let hit_end =
                                cosmic_text::Cursor::new_with_affinity(
                                    hit_cursor.line,
                                    w_end,
                                    cosmic_text::Affinity::Before,
                                );
                            if cursor_order(hit_cursor, anchor_start)
                                == std::cmp::Ordering::Less
                            {
                                editor.set_selection(
                                    cosmic_text::Selection::Normal(anchor_end),
                                );
                                editor.set_cursor(hit_start);
                            } else {
                                editor.set_selection(
                                    cosmic_text::Selection::Normal(
                                        anchor_start,
                                    ),
                                );
                                editor.set_cursor(hit_end);
                            }
                        }
                        SelectionGranularity::Line { anchor_line } => {
                            let (anchor_len, hit_len) = {
                                let buffer = buffer_from_editor(editor);
                                (
                                    buffer
                                        .lines
                                        .get(anchor_line)
                                        .map(|l| l.text().len())
                                        .unwrap_or(0),
                                    buffer
                                        .lines
                                        .get(hit_cursor.line)
                                        .map(|l| l.text().len())
                                        .unwrap_or(0),
                                )
                            };
                            if hit_cursor.line < anchor_line {
                                editor.set_selection(
                                    cosmic_text::Selection::Normal(
                                        cosmic_text::Cursor::new(
                                            anchor_line,
                                            anchor_len,
                                        ),
                                    ),
                                );
                                editor.set_cursor(cosmic_text::Cursor::new(
                                    hit_cursor.line,
                                    0,
                                ));
                            } else {
                                editor.set_selection(
                                    cosmic_text::Selection::Normal(
                                        cosmic_text::Cursor::new(
                                            anchor_line,
                                            0,
                                        ),
                                    ),
                                );
                                editor.set_cursor(
                                    cosmic_text::Cursor::new_with_affinity(
                                        hit_cursor.line,
                                        hit_len,
                                        cosmic_text::Affinity::Before,
                                    ),
                                );
                            }
                        }
                    }
                }
                Action::Scroll { lines } => {
                    editor.action(
                        font_system.raw(),
                        cosmic_text::Action::Scroll {
                            pixels: lines as f32
                                * buffer_from_editor(editor)
                                    .metrics()
                                    .line_height,
                        },
                    );
                    editor.shape_as_needed(font_system.raw(), false);
                }
            }
        });
    }

    fn move_to(&mut self, cursor: Cursor) {
        self.with_internal_mut(|internal| {
            internal.selection_granularity = SelectionGranularity::Char;
            // TODO: Expose `Affinity`
            internal.editor.set_cursor(cosmic_text::Cursor {
                line: cursor.position.line,
                index: cursor.position.column,
                affinity: cosmic_text::Affinity::Before,
            });

            if let Some(selection) = cursor.selection {
                internal
                    .editor
                    .set_selection(cosmic_text::Selection::Normal(
                        cosmic_text::Cursor {
                            line: selection.line,
                            index: selection.column,
                            affinity: cosmic_text::Affinity::Before,
                        },
                    ));
            } else {
                internal.editor.set_selection(cosmic_text::Selection::None);
            }
        });
    }

    fn bounds(&self) -> Size {
        self.internal().bounds
    }

    fn min_bounds(&self) -> Size {
        let internal = self.internal();

        let (bounds, _has_rtl) =
            text::measure(buffer_from_editor(&internal.editor));

        bounds
    }

    fn update(
        &mut self,
        new_bounds: Size,
        new_font: Font,
        new_size: Pixels,
        new_line_height: LineHeight,
        new_wrapping: Wrapping,
        new_highlighter: &mut impl Highlighter,
    ) {
        self.with_internal_mut(|internal| {
            let mut font_system =
                text::font_system().write().expect("Write font system");

            let buffer = buffer_mut_from_editor(&mut internal.editor);

            if font_system.version() != internal.version {
                log::trace!("Updating `FontSystem` of `Editor`...");

                for line in buffer.lines.iter_mut() {
                    line.reset();
                }

                internal.version = font_system.version();
                internal.topmost_line_changed = Some(0);
            }

            if new_font != internal.font {
                log::trace!("Updating font of `Editor`...");

                for line in buffer.lines.iter_mut() {
                    let _ = line.set_attrs_list(cosmic_text::AttrsList::new(
                        &text::to_attributes(new_font),
                    ));
                }

                internal.font = new_font;
                internal.topmost_line_changed = Some(0);
            }

            let metrics = buffer.metrics();
            let new_line_height = new_line_height.to_absolute(new_size);

            if new_size.0 != metrics.font_size
                || new_line_height.0 != metrics.line_height
            {
                log::trace!("Updating `Metrics` of `Editor`...");

                buffer.set_metrics(
                    font_system.raw(),
                    cosmic_text::Metrics::new(new_size.0, new_line_height.0),
                );
            }

            let new_wrap = text::to_wrap(new_wrapping);

            if new_wrap != buffer.wrap() {
                log::trace!("Updating `Wrap` strategy of `Editor`...");

                buffer.set_wrap(font_system.raw(), new_wrap);
            }

            if new_bounds != internal.bounds {
                log::trace!("Updating size of `Editor`...");

                buffer.set_size(
                    font_system.raw(),
                    Some(new_bounds.width),
                    Some(new_bounds.height),
                );

                internal.bounds = new_bounds;
            }

            if let Some(topmost_line_changed) =
                internal.topmost_line_changed.take()
            {
                log::trace!(
                    "Notifying highlighter of line \
                    change: {topmost_line_changed}"
                );

                new_highlighter.change_line(topmost_line_changed);
            }

            internal.editor.shape_as_needed(font_system.raw(), false);
        });
    }

    fn highlight<H: Highlighter>(
        &mut self,
        font: Self::Font,
        highlighter: &mut H,
        format_highlight: impl Fn(&H::Highlight) -> highlighter::Format<Self::Font>,
    ) {
        let internal = self.internal();
        let buffer = buffer_from_editor(&internal.editor);

        let scroll = buffer.scroll();
        let mut window = (internal.bounds.height / buffer.metrics().line_height)
            .ceil() as i32;

        let last_visible_line = buffer.lines[scroll.line..]
            .iter()
            .enumerate()
            .find_map(|(i, line)| {
                let visible_lines = line
                    .layout_opt()
                    .map_or(1, Vec::len) as i32;

                if window > visible_lines {
                    window -= visible_lines;
                    None
                } else {
                    Some(scroll.line + i)
                }
            })
            .unwrap_or(buffer.lines.len().saturating_sub(1));

        let current_line = highlighter.current_line();

        if current_line > last_visible_line {
            return;
        }

        let metrics = buffer.metrics();
        let line_ratio = if metrics.font_size > 0.0 {
            (metrics.line_height / metrics.font_size).clamp(1.0, 2.0)
        } else {
            1.2
        };

        let editor =
            self.0.take().expect("Editor should always be initialized");

        let mut internal = Arc::try_unwrap(editor)
            .expect("Editor cannot have multiple strong references");

        let mut font_system =
            text::font_system().write().expect("Write font system");

        let attributes = text::to_attributes(font);

        for line in &mut buffer_mut_from_editor(&mut internal.editor).lines
            [current_line..=last_visible_line]
        {
            let mut list = cosmic_text::AttrsList::new(&attributes);

            for (range, highlight) in highlighter.highlight_line(line.text()) {
                let format = format_highlight(&highlight);

                if format.color.is_some() || format.font.is_some() || format.size.is_some() {
                    let mut attrs = if let Some(font) = format.font {
                        text::to_attributes(font)
                    } else {
                        attributes.clone()
                    };
                    if let Some(color) = format.color {
                        attrs.color_opt = Some(text::to_color(color));
                    }
                    if let Some(size) = format.size {
                        attrs = attrs.metrics(cosmic_text::Metrics {
                            font_size: size,
                            line_height: size * line_ratio,
                        });
                    }
                    list.add_span(range, &attrs);
                }
            }

            let _ = line.set_attrs_list(list);
        }

        internal.editor.shape_as_needed(font_system.raw(), false);

        self.0 = Some(Arc::new(internal));
    }
}

impl Default for Editor {
    fn default() -> Self {
        Self(Some(Arc::new(Internal::default())))
    }
}

impl PartialEq for Internal {
    fn eq(&self, other: &Self) -> bool {
        self.font == other.font
            && self.bounds == other.bounds
            && buffer_from_editor(&self.editor).metrics()
                == buffer_from_editor(&other.editor).metrics()
    }
}

impl Default for Internal {
    fn default() -> Self {
        Self {
            editor: cosmic_text::Editor::new(cosmic_text::Buffer::new_empty(
                cosmic_text::Metrics {
                    font_size: 1.0,
                    line_height: 1.0,
                },
            )),
            selection: RwLock::new(None),
            selection_granularity: SelectionGranularity::Char,
            font: Font::default(),
            bounds: Size::ZERO,
            topmost_line_changed: None,
            version: text::Version::default(),
        }
    }
}

impl fmt::Debug for Internal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Internal")
            .field("font", &self.font)
            .field("bounds", &self.bounds)
            .finish()
    }
}

/// A weak reference to an [`Editor`].
#[derive(Debug, Clone)]
pub struct Weak {
    raw: sync::Weak<Internal>,
    /// The bounds of the [`Editor`].
    pub bounds: Size,
}

impl Weak {
    /// Tries to update the reference into an [`Editor`].
    pub fn upgrade(&self) -> Option<Editor> {
        self.raw.upgrade().map(Some).map(Editor)
    }
}

impl PartialEq for Weak {
    fn eq(&self, other: &Self) -> bool {
        match (self.raw.upgrade(), other.raw.upgrade()) {
            (Some(p1), Some(p2)) => p1 == p2,
            _ => false,
        }
    }
}

fn cursor_order(
    a: cosmic_text::Cursor,
    b: cosmic_text::Cursor,
) -> std::cmp::Ordering {
    a.line.cmp(&b.line).then_with(|| a.index.cmp(&b.index))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharKind {
    Word,
    Space,
    Punct,
}

fn char_kind(c: char) -> CharKind {
    if c.is_alphanumeric() || c == '_' {
        CharKind::Word
    } else if c.is_whitespace() {
        CharKind::Space
    } else {
        CharKind::Punct
    }
}

fn word_bounds(
    text: &str,
    byte_index: usize,
    affinity: cosmic_text::Affinity,
) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }

    let clamped = byte_index.min(text.len());
    // Choose the character that was clicked: if affinity is Before (right half
    // of a glyph or end-of-line), prefer the character ending at `clamped`.
    let target_start = if clamped == text.len()
        || (clamped > 0 && affinity == cosmic_text::Affinity::Before)
    {
        text[..clamped]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    } else {
        // Snap down to valid char boundary if needed.
        let mut i = clamped;
        while i > 0 && !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };

    let Some(target_char) = text[target_start..].chars().next() else {
        return (0, 0);
    };
    let kind = char_kind(target_char);

    if kind == CharKind::Punct {
        return (target_start, target_start + target_char.len_utf8());
    }

    let mut start = target_start;
    for (i, c) in text[..target_start].char_indices().rev() {
        if char_kind(c) == kind {
            start = i;
        } else {
            break;
        }
    }

    let mut end = target_start + target_char.len_utf8();
    for (rel, c) in text[end..].char_indices() {
        if char_kind(c) == kind {
            end = target_start + target_char.len_utf8() + rel + c.len_utf8();
        } else {
            break;
        }
    }

    (start, end)
}

fn glyph_slice_x(
    text: &str,
    glyph: &cosmic_text::LayoutGlyph,
    from: usize,
    to: usize,
) -> (f32, f32) {
    let sel_start = from.max(glyph.start);
    let sel_end = to.min(glyph.end);
    if sel_start <= glyph.start && sel_end >= glyph.end {
        return (glyph.x, glyph.x + glyph.w);
    }

    let cluster = text.get(glyph.start..glyph.end).unwrap_or("");
    let total_chars = cluster.chars().count();
    if total_chars <= 1 {
        return (glyph.x, glyph.x + glyph.w);
    }

    let before_chars = cluster
        .char_indices()
        .take_while(|(i, _)| glyph.start + i < sel_start)
        .count();
    let end_chars = cluster
        .char_indices()
        .take_while(|(i, _)| glyph.start + i < sel_end)
        .count();

    let step = glyph.w / total_chars as f32;
    if glyph.level.is_rtl() {
        let x1 = glyph.x + glyph.w - before_chars as f32 * step;
        let x0 = glyph.x + glyph.w - end_chars as f32 * step;
        (x0.min(x1), x0.max(x1))
    } else {
        let x0 = glyph.x + before_chars as f32 * step;
        let x1 = glyph.x + end_chars as f32 * step;
        (x0, x1)
    }
}

fn caret_x_in_run(
    run: &cosmic_text::LayoutRun<'_>,
    index: usize,
) -> Option<f32> {
    for glyph in run.glyphs {
        if index == glyph.start {
            return Some(if glyph.level.is_rtl() {
                glyph.x + glyph.w
            } else {
                glyph.x
            });
        }
        if index > glyph.start && index < glyph.end {
            let cluster = run.text.get(glyph.start..glyph.end).unwrap_or("");
            let total = cluster.chars().count().max(1);
            let before = cluster
                .char_indices()
                .take_while(|(i, _)| glyph.start + i < index)
                .count();
            let offset = glyph.w * (before as f32 / total as f32);
            return Some(if glyph.level.is_rtl() {
                glyph.x + glyph.w - offset
            } else {
                glyph.x + offset
            });
        }
        if index == glyph.end {
            return Some(if glyph.level.is_rtl() {
                glyph.x
            } else {
                glyph.x + glyph.w
            });
        }
    }
    None
}

fn hit_test(
    buffer: &cosmic_text::Buffer,
    x: f32,
    y: f32,
) -> Option<cosmic_text::Cursor> {
    let runs: Vec<_> = buffer.layout_runs().collect();
    if runs.is_empty() {
        return buffer.hit(x, y);
    }

    // Match the run containing `y`, or clamp cleanly to the first/last visible run.
    let target_run = if let Some(run) = runs
        .iter()
        .find(|run| y >= run.line_top && y < run.line_top + run.line_height)
    {
        run
    } else if y < runs[0].line_top {
        runs.iter()
            .find(|run| run.line_top + run.line_height > 4.0)
            .unwrap_or(&runs[0])
    } else {
        let last = runs.last().unwrap();
        // If clicking well below the final line of the entire buffer, go to end of buffer.
        let is_doc_end = last.line_i + 1 == buffer.lines.len()
            && buffer.lines[last.line_i]
                .layout_opt()
                .is_none_or(|layout| {
                    layout
                        .last()
                        .and_then(|l| l.glyphs.last())
                        .map(|g| g.end)
                        == last.glyphs.last().map(|g| g.end)
                });
        if is_doc_end && y >= last.line_top + last.line_height {
            let index = last
                .glyphs
                .last()
                .map(|g| g.end)
                .unwrap_or(0);
            return Some(cosmic_text::Cursor::new_with_affinity(
                last.line_i,
                index,
                cosmic_text::Affinity::Before,
            ));
        }
        last
    };

    if target_run.rtl {
        return buffer.hit(x, target_run.line_top + target_run.line_height * 0.5);
    }

    Some(hit_ltr_run(target_run, x))
}

fn hit_ltr_run(
    run: &cosmic_text::LayoutRun<'_>,
    x: f32,
) -> cosmic_text::Cursor {
    if run.glyphs.is_empty() {
        return cosmic_text::Cursor::new(run.line_i, 0);
    }

    let first = &run.glyphs[0];
    if x <= first.x {
        return cosmic_text::Cursor::new_with_affinity(
            run.line_i,
            first.start,
            cosmic_text::Affinity::After,
        );
    }

    let last = run.glyphs.last().unwrap();
    if x >= last.x + last.w {
        return cosmic_text::Cursor::new_with_affinity(
            run.line_i,
            last.end,
            cosmic_text::Affinity::Before,
        );
    }

    let mut prev: Option<&cosmic_text::LayoutGlyph> = None;
    for glyph in run.glyphs {
        if x < glyph.x {
            // Fell in a subpixel gap between `prev` and `glyph`: pick closer edge.
            if let Some(prev) = prev {
                let dist_prev = (x - (prev.x + prev.w)).abs();
                let dist_curr = (glyph.x - x).abs();
                if dist_prev <= dist_curr {
                    return cosmic_text::Cursor::new_with_affinity(
                        run.line_i,
                        prev.end,
                        cosmic_text::Affinity::Before,
                    );
                }
            }
            return cosmic_text::Cursor::new_with_affinity(
                run.line_i,
                glyph.start,
                cosmic_text::Affinity::After,
            );
        }

        if x <= glyph.x + glyph.w {
            let cluster = run.text.get(glyph.start..glyph.end).unwrap_or("");
            let chars: Vec<(usize, char)> = cluster.char_indices().collect();
            if chars.len() > 1 && glyph.w > 0.0 {
                let step = glyph.w / chars.len() as f32;
                let rel = ((x - glyph.x) / step).clamp(0.0, chars.len() as f32);
                let idx = (rel.floor() as usize).min(chars.len() - 1);
                let frac = rel - idx as f32;
                let (char_off, ch) = chars[idx];
                return if frac >= 0.5 {
                    cosmic_text::Cursor::new_with_affinity(
                        run.line_i,
                        glyph.start + char_off + ch.len_utf8(),
                        cosmic_text::Affinity::Before,
                    )
                } else {
                    cosmic_text::Cursor::new_with_affinity(
                        run.line_i,
                        glyph.start + char_off,
                        cosmic_text::Affinity::After,
                    )
                };
            }

            return if x >= glyph.x + glyph.w * 0.5 {
                cosmic_text::Cursor::new_with_affinity(
                    run.line_i,
                    glyph.end,
                    cosmic_text::Affinity::Before,
                )
            } else {
                cosmic_text::Cursor::new_with_affinity(
                    run.line_i,
                    glyph.start,
                    cosmic_text::Affinity::After,
                )
            };
        }

        prev = Some(glyph);
    }

    cosmic_text::Cursor::new_with_affinity(
        run.line_i,
        last.end,
        cosmic_text::Affinity::Before,
    )
}

fn to_motion(motion: Motion) -> cosmic_text::Motion {
    match motion {
        Motion::Left => cosmic_text::Motion::Left,
        Motion::Right => cosmic_text::Motion::Right,
        Motion::Up => cosmic_text::Motion::Up,
        Motion::Down => cosmic_text::Motion::Down,
        Motion::WordLeft => cosmic_text::Motion::LeftWord,
        Motion::WordRight => cosmic_text::Motion::RightWord,
        Motion::Home => cosmic_text::Motion::Home,
        Motion::End => cosmic_text::Motion::End,
        Motion::PageUp => cosmic_text::Motion::PageUp,
        Motion::PageDown => cosmic_text::Motion::PageDown,
        Motion::DocumentStart => cosmic_text::Motion::BufferStart,
        Motion::DocumentEnd => cosmic_text::Motion::BufferEnd,
    }
}

fn buffer_from_editor<'a, 'b>(
    editor: &'a impl cosmic_text::Edit<'b>,
) -> &'a cosmic_text::Buffer
where
    'b: 'a,
{
    match editor.buffer_ref() {
        cosmic_text::BufferRef::Owned(buffer) => buffer,
        cosmic_text::BufferRef::Borrowed(buffer) => buffer,
        cosmic_text::BufferRef::Arc(buffer) => buffer,
    }
}

fn buffer_mut_from_editor<'a, 'b>(
    editor: &'a mut impl cosmic_text::Edit<'b>,
) -> &'a mut cosmic_text::Buffer
where
    'b: 'a,
{
    match editor.buffer_ref_mut() {
        cosmic_text::BufferRef::Owned(buffer) => buffer,
        cosmic_text::BufferRef::Borrowed(buffer) => buffer,
        cosmic_text::BufferRef::Arc(_buffer) => unreachable!(),
    }
}
