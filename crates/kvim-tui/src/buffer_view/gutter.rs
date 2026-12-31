//! The sign column and the number column of one window row.

use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;

use kvim_core::HunkKind;

use super::super::theme::ThemeRole;
use super::{NUMBER_GAP_CELLS, RowPainter, RowSign, line_severity, number_label, sign_cells};

impl RowPainter<'_> {
    /// Renders the sign column and the number column of one row.
    ///
    /// The cursor line shows its absolute number. Every other line shows its
    /// distance from the cursor line. See `docs/windows.md`.
    pub(super) fn render_gutter(&self, target: &mut CellBuffer, text: Rect, y: u16, line: usize) {
        if self.gutter == 0 {
            return;
        }
        let signs = self.gutter.min(sign_cells(self.view.display));
        if signs > 0 {
            let area = Rect::new(text.x, y, signs, 1);
            target.set_style(area, self.theme.style(ThemeRole::SignColumn));
            // The strictest severity of one line owns its sign, so a warning
            // never hides an error on the same line.
            let severity = line_severity(self.view.diagnostics, line)
                .into_iter()
                .chain(line_severity(self.view.removed, line))
                .min();
            if let Some(severity) = severity {
                let sign = RowSign::Diagnostic(severity);
                target.set_stringn(
                    area.x,
                    y,
                    sign.glyph(),
                    usize::from(signs),
                    self.theme.style(sign.role()),
                );
            }
        }
        let numbers = self.gutter - signs;
        if numbers == 0 {
            return;
        }
        let cursor_line = self.view.cursor.line().get();
        let on_cursor_line = line == cursor_line;
        let style = if on_cursor_line {
            self.theme.style(ThemeRole::CursorLineNumber)
        } else {
            self.theme.style(ThemeRole::LineNumber)
        };
        // A changed line takes the color of its commit mark. The number keeps
        // its place, so no mark moves the text sideways (`docs/changes.md`).
        let style = match self.view.commit_marks.and_then(|marks| marks.kind(line)) {
            Some(kind) => style.patch(self.theme.style(commit_role(kind))),
            None => style,
        };
        let area = Rect::new(text.x.saturating_add(signs), y, numbers, 1);
        target.set_style(area, style);

        let display = self.view.display;
        let Some(label) = number_label(display, line, cursor_line) else {
            return;
        };
        let digits = usize::from(numbers.saturating_sub(NUMBER_GAP_CELLS));
        // Neovim left-aligns the absolute number of the cursor line while both
        // number settings are on, and right-aligns every other number.
        let x = if on_cursor_line && display.number && display.relative_number {
            area.x
        } else {
            let pad = u16::try_from(digits.saturating_sub(label.len())).unwrap_or(0);
            area.x.saturating_add(pad)
        };
        target.set_stringn(x, y, &label, digits, style);
    }
}

/// Returns the theme role of one commit mark.
const fn commit_role(kind: HunkKind) -> ThemeRole {
    match kind {
        HunkKind::Added => ThemeRole::CommitAdded,
        HunkKind::Changed => ThemeRole::CommitChanged,
        HunkKind::Deleted => ThemeRole::CommitDeleted,
    }
}
