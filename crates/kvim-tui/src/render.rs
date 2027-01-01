//! The one frame builder of the editor.
//!
//! The builder reads visible state and writes terminal cells. It performs no
//! input, no output, and no state change, so a frame is a pure function of the
//! session. See `docs/responsiveness.md`.

use kvim_language::{buffer_span, document_position};

use super::finding_moves::{Finding, MarkedText};
use ratatui::Frame;
use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::{Position, Rect};

use kvim_core::{TextBuffer, TextRead};
use kvim_input::{Mode, PromptKind};
use kvim_ui::{DialogStyles, RegionKind};

use super::buffer_view::{BracketHighlight, RegionFocus, WindowView, cursor_cell, render_window};
use super::chrome::{
    Findings, StatuslineParts, render_message_rows, render_prompt, render_statusline, shell_areas,
};
use super::completion::draw_completion_menu_viewport;
use super::overlay::{render_float, render_notifications, render_which_key};
use super::picker::render_picker;
use super::session::Visible;
use super::source_presentation::{SourcePresentationView, render_panel, source_area};
use super::theme::ThemeRole;
use super::tree::{TreeChrome, render_tree};

/// Renders one complete frame and applies the cursor of that frame.
///
/// The terminal owns its cursor, so the standalone adapter applies the request
/// that [`draw`] returns.
///
/// A window whose text is not resident ends the frame at that window. The page
/// arrives as a result of a worker, and the frame after it draws the text.
pub(super) fn frame(frame: &mut Frame<'_>, view: &Visible<'_>) {
    if let Ok(Some(position)) = draw(frame.buffer_mut(), view) {
        frame.set_cursor_position(position);
    }
}

/// Renders one complete frame into the supplied cells.
///
/// The caller validated that every band of `view.area` fits inside the buffer,
/// so this function writes no cell outside that rectangle. It returns the one
/// cursor cell of the frame instead of moving a terminal cursor.
pub(super) fn draw(target: &mut CellBuffer, view: &Visible<'_>) -> TextRead<Option<Position>> {
    let cursor = draw_editor(target, view)?;
    let Some(question) = view.confirmation else {
        return Ok(cursor);
    };
    // The question renders last, so no other layer hides what a key answers.
    // It owns the keys, so the frame reports no cursor.
    let theme = view.theme;
    let styles = DialogStyles {
        dim: theme.style(ThemeRole::DialogDim),
        surface: theme.style(ThemeRole::Surface),
        rail: theme.style(ThemeRole::DialogRail),
        icon: theme.style(ThemeRole::DialogIcon),
        body: theme.style(ThemeRole::DialogBody),
        question: theme.style(ThemeRole::DialogQuestion),
        footer: theme.style(ThemeRole::DialogFooter),
        choice: theme.style(ThemeRole::DialogChoice),
        default_choice: theme.style(ThemeRole::DialogDefaultChoice),
        focused_choice: theme.style(ThemeRole::DialogFocusedChoice),
    };
    question.render(
        target,
        view.area,
        shell_areas(view.area, view.presentation).body,
        styles,
        theme
            .style(ThemeRole::Text)
            .patch(theme.style(ThemeRole::Warning)),
    );
    Ok(None)
}

/// Renders every layer below an open question.
fn draw_editor(target: &mut CellBuffer, view: &Visible<'_>) -> TextRead<Option<Position>> {
    let bands = shell_areas(view.area, view.presentation);
    let theme = view.theme;
    target.set_style(view.area, theme.style(ThemeRole::Text));

    // A region is focused only while it holds the input focus, so a focused
    // sidebar leaves every editor window unfocused. See `docs/windows.md`.
    let focused_region = view.windows.focused_region();
    // The terminal draws its own cursor, so one frame reports at most one
    // cursor cell: the one of the region that holds the focus. Every other
    // region reports none, and the terminal then shows no cursor there. See
    // `docs/windows.md`.
    let mut cursor_at = None;
    // The language float belongs to the window that holds the focus, so it
    // needs that rectangle as well as the cursor cell inside it. See
    // `docs/windows.md`.
    let mut focused_area = None;
    // A focused sidebar owns the keys, so its selected row wins the one cursor
    // cell that a frame reports.
    let mut sidebar_cursor = None;
    let marked = view
        .search
        .filter(|_| view.settings.search.highlight_matches)
        .map(|search| (&search.query, &view.settings.search));
    for region in view.windows.layout().regions() {
        match region.kind {
            RegionKind::Surface => {
                let Some(state) = view.windows.state(region.id) else {
                    debug_assert!(false, "every editor region belongs to one leaf window");
                    continue;
                };
                let Some(id) = view.windows.buffer(region.id) else {
                    debug_assert!(false, "every editor region belongs to one leaf window");
                    continue;
                };
                let Some(file) = view.buffers.get(id) else {
                    debug_assert!(false, "every window points at one loaded buffer");
                    continue;
                };
                let text = file.text();
                let focus = if region.id == focused_region {
                    RegionFocus::Focused
                } else {
                    RegionFocus::Unfocused
                };
                // Every window owns its cursor, so its relative line numbers
                // count from its own cursor line. The mode is global and belongs
                // to the region that holds the focus, so a window paints a
                // selection only while it holds that focus. See
                // `docs/windows.md`.
                // The active search belongs to the active buffer only.
                let presentation = view.source_presentation.filter(|presentation| {
                    id == view.active
                        && file.target().is_some_and(|target| {
                            target.relative_path() == Some(presentation.path())
                        })
                });
                let (source_region, panel) = source_area(
                    region.area,
                    focus == RegionFocus::Focused && presentation.is_some(),
                );
                // The frame reads the findings of its own lines alone.
                let first = state.first_line();
                let found = view.findings(id).overlapping(
                    server_line(text, first)?,
                    server_line(text, first.saturating_add(usize::from(region.area.height)))?,
                );
                // The renderer marks buffer lines, and a server counts its own.
                let moved: Vec<Finding> = if text.lone_carriage_returns().is_empty() {
                    Vec::new()
                } else {
                    let mut moved = Vec::with_capacity(found.len());
                    for &finding in &found {
                        let mut finding = finding.clone();
                        finding.diagnostic.span = buffer_span(finding.diagnostic.span, text)?;
                        moved.push(finding);
                    }
                    moved
                };
                let found = if moved.is_empty() {
                    found
                } else {
                    moved.iter().collect()
                };
                // A finding of removed text keeps its sign and marks no text.
                let (mut diagnostics, mut removed) = (Vec::new(), Vec::new());
                for finding in found {
                    match finding.text {
                        MarkedText::Held => diagnostics.push(&finding.diagnostic),
                        MarkedText::Removed => removed.push(&finding.diagnostic),
                    }
                }
                // The load state of a large file stands in front of the
                // follow label of the winbar.
                let follow = view
                    .follow
                    .as_ref()
                    .filter(|(window, _)| *window == region.id)
                    .map(|(_, label)| label.as_str());
                let status = match (view.large.percent(id), follow) {
                    (Some(percent), Some(follow)) => Some(format!("loading {percent} % {follow}")),
                    (Some(percent), None) => Some(format!("loading {percent} %")),
                    (None, follow) => follow.map(str::to_owned),
                };
                let window = WindowView {
                    buffer: text,
                    name: file.name(),
                    path: file.path(),
                    external: file.external_change(),
                    root: view.tree.tree().root(),
                    home: view.tree.home(),
                    first_line: state.first_line(),
                    left_column: state.left_column(),
                    cursor: state.cursor(),
                    selection: match focus {
                        RegionFocus::Focused => view.editing.selection(text, &state)?,
                        RegionFocus::Unfocused => None,
                    },
                    search: marked.filter(|_| id == view.active),
                    highlights: view.highlights(id),
                    diagnostics: &diagnostics,
                    removed: &removed,
                    changes: view.incoming.ranges(id, text.revision().generation()),
                    commit_marks: view.commit_marks.marks(id),
                    follow: status.as_deref(),
                    source_presentation: presentation.map(|presentation| {
                        let annotation = presentation.selected();
                        (annotation.first_line(), annotation.last_line())
                    }),
                    focus,
                    // The bracket pair answers a Normal-mode `%`, and that key
                    // reaches no window while a sidebar holds the focus, so
                    // only the focused window paints the pair.
                    brackets: if focus == RegionFocus::Focused
                        && view.editing.mode() == Mode::Normal
                    {
                        BracketHighlight::Shown
                    } else {
                        BracketHighlight::Hidden
                    },
                    display: &view.settings.display,
                    tab_width: usize::from(view.settings.indent.tab_width.get()),
                };
                render_window(target, source_region, theme, &window)?;
                if focus == RegionFocus::Focused {
                    if let (Some(presentation), Some(panel)) = (presentation, panel) {
                        let selected = presentation.selected();
                        render_panel(
                            target,
                            panel,
                            theme,
                            SourcePresentationView {
                                message: selected.message(),
                                current: presentation.selected_index() + 1,
                                total: presentation.annotation_count(),
                            },
                        );
                    }
                    focused_area = Some(source_region);
                    cursor_at = cursor_cell(source_region, &window)?;
                }
            }
            // The file tree is the one sidebar of the first release. It paints
            // its own rows, so no editor window covers its rectangle.
            RegionKind::Sidebar(_) => {
                let focus = if region.id == focused_region {
                    RegionFocus::Focused
                } else {
                    RegionFocus::Unfocused
                };
                let selected = render_tree(
                    target,
                    region.area,
                    theme,
                    view.tree,
                    TreeChrome {
                        focus,
                        icons: view.settings.windows.file_tree_icons,
                        display: &view.settings.display,
                    },
                );
                // The keys reach the sidebar, so the terminal cursor sits on
                // the selected row instead of in an editor window.
                if focus == RegionFocus::Focused {
                    sidebar_cursor = selected;
                }
            }
        }
    }

    // The candidate list ends on the statusline row, and its own width covers
    // only some of that row at some terminal widths. The statusline therefore
    // decides its own visibility as one fact for the whole row instead of
    // leaving a part to survive beside the list at the widths the list does
    // not reach. See `docs/windows.md`.
    let completion = view
        .presentation
        .command_line_embedded()
        .then(|| view.prompt.and_then(|prompt| prompt.completion.as_ref()))
        .flatten();
    let statusline_parts = if completion.is_some() {
        StatuslineParts::Hidden
    } else {
        StatuslineParts::Shown
    };

    let status = view.status();
    render_statusline(
        target,
        bands.statusline,
        theme,
        status.mode,
        status.cursor,
        status.format_on_save(),
        if status.older_findings {
            Findings::Older
        } else {
            Findings::Current
        },
        statusline_parts,
    );
    let internal_prompt = view.prompt.filter(|prompt| {
        matches!(
            prompt.kind,
            PromptKind::Search | PromptKind::Tree(_) | PromptKind::Picker
        )
    });
    let internal_message_area = if bands.message.is_empty()
        && view.picker.is_none()
        && internal_prompt.is_some()
        && !bands.body.is_empty()
    {
        Rect::new(bands.body.x, bands.body.bottom() - 1, bands.body.width, 1)
    } else {
        bands.message
    };
    let visible_prompt = if bands.message.is_empty() {
        internal_prompt
    } else {
        view.prompt
    };
    let message_cursor = render_prompt(target, internal_message_area, theme, visible_prompt);
    // The notification overlay reports the background work of the editor, so
    // the two overlays that answer the last key paint over it.
    if !view.notifications.is_empty() {
        render_notifications(target, bands.body, theme, &view.notifications.rows());
    }
    if let Some(float) = view.float {
        // The float answers a question about the cursor, so it sits beside that
        // cursor inside its own window instead of at the bottom of the body.
        render_float(
            target,
            focused_area.unwrap_or(bands.body),
            cursor_at,
            theme,
            float,
        );
    }
    // The list answers the last key of the user, so it paints over the
    // notification overlay, which reports background work instead. It draws
    // into the body and the statusline together, so its last row lands
    // directly above the message line, on the statusline row. The statusline
    // already drew no part there, so the list stands where the mode was. See
    // `docs/windows.md`.
    if let Some(completion) = completion {
        draw_completion_menu_viewport(
            target,
            bands.above_command_line(),
            theme,
            completion,
            view.prompt.map(|prompt| &prompt.completion_viewport),
        );
    }
    if let Some(which_key) = view.which_key {
        // The overlay reads the one icon setting of the file tree, so a
        // terminal without a patched font turns every glyph off together.
        render_which_key(
            target,
            bands.body,
            theme,
            which_key,
            view.settings.windows.file_tree_icons,
        );
    }
    // A long message continues on the rows above the message line (D-016). It
    // reports the last command, so it paints over every layer of the editor.
    // The terminal cursor never stands inside its text.
    let message_area = match view.message {
        Some(message) if visible_prompt.is_none() && view.picker.is_none() => {
            render_message_rows(target, view.area, bands.message, theme, message)
        }
        _ => Rect::default(),
    };
    let outside_message = |position: &Position| !message_area.contains(*position);
    // The picker covers the complete terminal, so it renders last and owns the
    // one cursor cell that the frame reports. See `docs/files.md`.
    // The result rows read the one icon setting of the file tree, so a terminal
    // without a patched font turns every glyph off together.
    let picker_cursor = view.picker.and_then(|picker| {
        render_picker(
            target,
            view.area,
            theme,
            picker,
            view.prompt,
            view.settings.windows.file_tree_icons,
        )
    });
    // The candidate list is decoration: it changes no cursor position. The
    // prompt cursor would move the terminal cursor onto the command line, so
    // the frame reports the buffer cursor while the list is open. See
    // `docs/windows.md`.
    let message_cursor = if completion.is_some() {
        None
    } else {
        message_cursor
    };
    Ok(picker_cursor
        .or(message_cursor)
        .or(sidebar_cursor.filter(outside_message))
        .or(cursor_at.filter(outside_message)))
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;

/// Returns the line that a server counts for the start of one buffer line.
///
/// The two differ only behind a lone carriage return. A line behind the buffer
/// stands for every further line.
fn server_line(text: &TextBuffer, line: usize) -> TextRead<u32> {
    let Ok(index) = text.line_index(line) else {
        return Ok(u32::MAX);
    };
    Ok(document_position(text, text.line_start(index)?)?.line)
}
