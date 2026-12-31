//! One result row of the picker: the marker, the icon, the filename, the
//! directory, and the matched line of a search row. See `docs/files.md`.

use std::borrow::Cow;

use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use kvim_settings::FileTreeIcons;
use kvim_workspace::{Candidate, CandidateTarget};

use crate::cells::truncate_cells_left;
use crate::icons::{ICON_CELLS, file_icon};
use crate::theme::{Theme, ThemeRole};

/// The glyph that marks the selected result row.
pub(super) const RESULT_SELECTED_MARKER: &str = "\u{25cf} ";

/// The width of the marker column that every result row reserves, selected or
/// not, so the candidate text of every row lines up on the same column.
pub(super) const RESULT_MARKER_CELLS: u16 = 2;

/// The width of the icon column that every result row reserves while the editor
/// shows icons.
///
/// The picker reserves the same width as the file tree, so both lists show one
/// icon column of the same shape. The one icon setting turns the column off,
/// and the column then reserves no cell at all.
pub(super) const RESULT_ICON_CELLS: u16 = ICON_CELLS as u16;

/// The width of the Git mark column of a change list row: the glyph and one
/// blank cell.
pub(super) const RESULT_GIT_CELLS: u16 = 2;

/// The number of cells between two text columns of one result row.
///
/// A gap cell carries no glyph, so it keeps the background of the row and the
/// filled selection band stays unbroken across it.
pub(super) const RESULT_COLUMN_GAP_CELLS: u16 = 2;

/// Renders the columns of one result row inside the one-row `area`.
///
/// The columns follow one cursor from the left edge of the row: the marker, the
/// icon of the file, the filename, the directory that holds it, and the matched
/// line of a search row. Every column takes the width that the column before it
/// left, and each one clips at the right edge, so a narrow result column writes
/// no cell outside the row.
///
/// Every row reserves [`RESULT_MARKER_CELLS`] for the marker, selected or not,
/// so the icons and the filenames of every row line up on the same column. The
/// icon column reserves [`RESULT_ICON_CELLS`] only while the editor shows
/// icons; a hidden icon reserves no cell and the rows stay aligned without it.
pub(super) fn render_result_row(
    target: &mut CellBuffer,
    area: Rect,
    theme: Theme,
    candidate: &Candidate,
    icons: FileTreeIcons,
    selected: bool,
) {
    let style = if selected {
        theme
            .style(ThemeRole::Text)
            .patch(theme.style(ThemeRole::PickerSelection))
    } else {
        theme.style(ThemeRole::Text)
    };
    // The band covers the complete row, so the reader finds the selected row at
    // any width and the gap cells between two columns keep its background.
    target.set_style(area, style);
    let right = area.right();
    let mut x = area.x;
    if selected {
        target.set_stringn(
            x,
            area.y,
            RESULT_SELECTED_MARKER,
            usize::from(RESULT_MARKER_CELLS),
            style,
        );
    }
    x = x.saturating_add(RESULT_MARKER_CELLS);
    if let CandidateTarget::Change { git, .. } = candidate.target() {
        // A row of the change list shows the mark of the file tree. A file
        // without a Git state keeps the column, so the rows stay aligned.
        if let Some(git) = git {
            let git_style = if selected {
                style
            } else {
                style.patch(theme.style(ThemeRole::TreeGit(*git)))
            };
            target.set_stringn(
                x,
                area.y,
                git.glyph(),
                usize::from(right.saturating_sub(x)),
                git_style,
            );
        }
        x = x.saturating_add(RESULT_GIT_CELLS);
    }
    if icons == FileTreeIcons::Shown {
        let icon = file_icon(candidate.name());
        // The icon carries its own color over the row style, so a selected row
        // keeps the band behind the glyph.
        target.set_stringn(
            x,
            area.y,
            icon.glyph,
            usize::from(right.saturating_sub(x)),
            style.patch(theme.style(ThemeRole::Icon(icon.role))),
        );
        x = x.saturating_add(RESULT_ICON_CELLS);
    }
    // The filename stands before its directory, so it normally carries the
    // title color and the reader finds it first. The filled selection band
    // paints a dark foreground across the complete row, so a selected filename
    // keeps that same dark foreground instead; the title accent color would
    // vanish against the accent background.
    let name_style = if selected {
        style
    } else {
        Style {
            bg: style.bg,
            ..theme.style(ThemeRole::Title)
        }
    };
    (x, _) = target.set_stringn(
        x,
        area.y,
        candidate.name(),
        usize::from(right.saturating_sub(x)),
        name_style,
    );
    if let CandidateTarget::Match { line, .. } = candidate.target() {
        // The reader counts lines from one, so the row shows the human form of
        // the zero-based line of the match.
        let position = format!(":{}", line.saturating_add(1));
        (x, _) = target.set_stringn(
            x,
            area.y,
            &position,
            usize::from(right.saturating_sub(x)),
            style,
        );
    }
    let directory = candidate.directory();
    if !directory.is_empty() {
        x = x.saturating_add(RESULT_COLUMN_GAP_CELLS);
        // The end of a directory outside the root tells where the file is, so
        // it loses its start, as the window bar does.
        let directory = if candidate.lies_outside() {
            truncate_cells_left(directory, usize::from(right.saturating_sub(x)))
        } else {
            Cow::Borrowed(directory)
        };
        // The directory follows the name that the reader searches, so a dim
        // color holds it behind that name. A selected row keeps the readable
        // foreground of its band for the same reason the filename does.
        let directory_style = if selected {
            style
        } else {
            Style {
                bg: style.bg,
                ..theme.style(ThemeRole::PickerMuted)
            }
        };
        (x, _) = target.set_stringn(
            x,
            area.y,
            &directory,
            usize::from(right.saturating_sub(x)),
            directory_style,
        );
    }
    if let CandidateTarget::Match { text, .. } = candidate.target()
        && !text.is_empty()
    {
        x = x.saturating_add(RESULT_COLUMN_GAP_CELLS);
        target.set_stringn(x, area.y, text, usize::from(right.saturating_sub(x)), style);
    }
    if let CandidateTarget::Change { source, .. } = candidate.target()
        && !source.is_empty()
    {
        x = x.saturating_add(RESULT_COLUMN_GAP_CELLS);
        target.set_stringn(
            x,
            area.y,
            source,
            usize::from(right.saturating_sub(x)),
            style,
        );
    }
}
