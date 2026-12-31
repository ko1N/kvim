//! The winbar of one window: the path, the changed marker, and the scroll
//! position. See `docs/windows.md`.

use std::borrow::Cow;

use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;

use kvim_ui::{BandRank, BandSegment, ChromeBand};

use super::super::cells::{text_cells, truncate_cells_left};
use super::super::chrome::draw_band;
use super::super::theme::{Theme, ThemeRole};
use super::super::tree::home_label;
use super::{RegionFocus, WINBAR_ROWS, WindowView};

/// The marker that follows the name of a modified buffer.
const MODIFIED_MARKER: &str = " [+]";

/// The marker that follows the name of a buffer whose file changed or is gone.
///
/// The state hides the modified marker, because it is the state that the reader
/// must act on: kvim could not make the buffer current. See `docs/files.md`.
const EXTERNAL_MARKER: &str = " [!]";

/// The number of cells that the scroll position of the winbar occupies.
///
/// Every label occupies three cells, and one blank separates the label from the
/// right edge of the window, so the right edge never moves while a window
/// scrolls.
const POSITION_CELLS: u16 = 4;

/// The number of cells that the blank left of the path occupies.
const PATH_INDENT_CELLS: usize = 1;

/// The smallest path region that the winbar keeps, in cells.
///
/// The region holds the blank, the truncation marker, and four cells of the
/// file name. A winbar that cannot spare this much drops the scroll position,
/// and then the changed marker, because the path names the file.
const PATH_CELLS_MIN: usize = 6;

/// How long the path survives a narrow winbar.
///
/// The path always survives, because it names the file.
const PATH_RANK: BandRank = BandRank::new(2);

/// How long the changed marker survives a narrow winbar.
const MARKER_RANK: BandRank = BandRank::new(1);

/// How long the follow label survives a narrow winbar.
///
/// It sheds after the scroll position and before the changed marker, because
/// the marker names a state that the reader must act on.
const FOLLOW_RANK: BandRank = BandRank::new(1);

/// How long the scroll position survives a narrow winbar.
///
/// The scroll position sheds first, because it reports where the view sits and
/// not which file it shows.
const POSITION_RANK: BandRank = BandRank::new(0);

/// Where the visible rows of one window sit inside its buffer.
///
/// kvim follows the Vim convention: the percentage reports the share of the
/// buffer above the first visible line, and the three named outcomes take
/// precedence over a number. See `docs/windows.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScrollPosition {
    /// Every line of the buffer is visible.
    All,
    /// The first line of the buffer is visible, and later lines are not.
    Top,
    /// The last line of the buffer is visible, and earlier lines are not.
    Bottom,
    /// The share of the buffer above the first visible line, in percent.
    Percent(u8),
}

impl ScrollPosition {
    /// Returns the position of one window over its buffer.
    fn measure(first_line: usize, rows: usize, lines: usize) -> Self {
        let above = first_line;
        let below = lines.saturating_sub(first_line.saturating_add(rows));
        match (above, below) {
            (0, 0) => Self::All,
            (_, 0) => Self::Bottom,
            (0, _) => Self::Top,
            (above, below) => {
                let total = above.saturating_add(below);
                let percent = above.saturating_mul(100) / total;
                debug_assert!(
                    percent < 100,
                    "one line below the view keeps the share under the whole buffer"
                );
                Self::Percent(u8::try_from(percent).unwrap_or(99))
            }
        }
    }

    /// Returns the label that the winbar shows.
    ///
    /// Every label occupies exactly three cells, so the right edge of the
    /// winbar never moves while a window scrolls.
    fn label(self) -> Cow<'static, str> {
        match self {
            Self::All => Cow::Borrowed("ALL"),
            Self::Top => Cow::Borrowed("TOP"),
            Self::Bottom => Cow::Borrowed("BOT"),
            Self::Percent(percent) => Cow::Owned(format!("{percent:>2}%")),
        }
    }
}

impl<'a> WindowView<'a> {
    /// Returns the path that the winbar shows for one window.
    ///
    /// A file inside the workspace root shows its path relative to that root, so
    /// the winbar names the file the way the user opened it. A file outside the
    /// root shows its absolute path, with `~` for the home directory. A buffer that
    /// holds no file shows its short name.
    fn window_path(&self) -> Cow<'a, str> {
        let Some(path) = self.path else {
            return Cow::Borrowed(self.name);
        };
        match path.strip_prefix(self.root) {
            Ok(relative) => relative.to_string_lossy(),
            Err(_) => Cow::Owned(home_label(path, self.home)),
        }
    }
}

/// Returns the cells that the winbar leaves to the path of the buffer.
///
/// The path fills whatever the other parts leave, so it joins the shed at the
/// smallest region that still names a file, and it takes back every cell that a
/// shed part frees. A band narrower than that region gives the path every cell
/// it holds. See `docs/windows.md`.
fn path_region(band: Rect, marker: &str, follow: &str, position: &str) -> usize {
    let width = usize::from(band.width);
    let reserve_cells = PATH_CELLS_MIN.min(width);
    let reserved = " ".repeat(reserve_cells);
    let plan = ChromeBand::new(vec![
        BandSegment::left(&reserved, PATH_RANK),
        BandSegment::left(marker, MARKER_RANK),
        BandSegment::right(follow, FOLLOW_RANK),
        BandSegment::right(position, POSITION_RANK),
    ]);
    let kept: usize = plan
        .placements(band)
        .iter()
        .map(|placement| placement.segment.cells())
        .sum();
    // The reserve stands for the path itself, so every other kept cell is a
    // cell that the path cannot use.
    let taken = kept.saturating_sub(reserve_cells);
    width.saturating_sub(taken.saturating_add(PATH_INDENT_CELLS))
}

/// Renders the winbar band of one window.
///
/// The band shows, from the left, one blank, the path of the buffer, and the
/// changed marker. It shows the follow label and the scroll position at the
/// right edge. A band that cannot hold every part drops the scroll position
/// first, the follow label second, and the changed marker third, because the
/// path names the file. The band of `kvim-ui` holds
/// that rule, so a host that ranks its own parts sheds them the same way.
pub(super) fn render_winbar(
    target: &mut CellBuffer,
    area: Rect,
    theme: Theme,
    view: &WindowView<'_>,
    rows: u16,
) {
    let band = Rect {
        height: WINBAR_ROWS,
        ..area
    };
    target.set_style(band, theme.style(ThemeRole::Winbar));
    if band.width == 0 {
        return;
    }
    let title = match view.focus {
        RegionFocus::Focused => ThemeRole::Title,
        RegionFocus::Unfocused => ThemeRole::TitleMuted,
    };
    let marker = match (view.external, view.buffer.is_modified()) {
        (Some(_), _) => EXTERNAL_MARKER,
        (None, true) => MODIFIED_MARKER,
        (None, false) => "",
    };
    let position =
        ScrollPosition::measure(view.first_line, usize::from(rows), view.buffer.line_count());
    let position = format!("{} ", position.label());
    debug_assert_eq!(
        text_cells(&position),
        usize::from(POSITION_CELLS),
        "every scroll label holds three cells and one blank"
    );
    let follow = view
        .follow
        .map_or_else(String::new, |label| format!(" {label} "));
    let path = view.window_path();
    let name = format!(
        " {}",
        truncate_cells_left(&path, path_region(band, marker, &follow, &position))
    );
    // The marker follows the path directly, so both carry the title color of
    // the window and the position reads as band chrome.
    draw_band(
        target,
        band,
        theme,
        &[
            (title, BandSegment::left(&name, PATH_RANK)),
            (title, BandSegment::left(marker, MARKER_RANK)),
            (title, BandSegment::right(&follow, FOLLOW_RANK)),
            (
                ThemeRole::Winbar,
                BandSegment::right(&position, POSITION_RANK),
            ),
        ],
    );
}
