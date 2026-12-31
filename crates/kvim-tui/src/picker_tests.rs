//! Tests for the picker overlay: its layout, its rows, its keys, and the
//! obsolete results that it rejects.
//!
//! Every test drives one temporary workspace. The session performs no
//! filesystem work and starts no process itself, so each test runs the queued
//! picker requests as the event loop does.

use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use tokio_util::sync::CancellationToken;

use kvim_runtime::{ProcessOutput, ProcessPart};
use kvim_settings::{EditorSettings, FileTreeIcons};
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_workspace::{
    PickerRequest, PickerResult, PickerSlot, Preview, PreviewKey, PreviewTarget, temp::TempDir,
};

use crate::cells::text_cells;
use crate::icons::file_icon;
use crate::picker::row::{
    RESULT_COLUMN_GAP_CELLS, RESULT_ICON_CELLS, RESULT_MARKER_CELLS, RESULT_SELECTED_MARKER,
};
use crate::picker::{PREVIEW_WIDTH_PERCENT, PickerFailure, picker_areas};
use crate::session::{Redraw, Session, test_root};
use crate::theme::{Theme, ThemeRole};

const NOW: Duration = Duration::ZERO;

/// The terminal width of every test session.
const WIDTH: u16 = 80;

/// The terminal height of every test session.
const HEIGHT: u16 = 16;

/// The first result row of the picker.
///
/// The title row and its gap, then the query row and its gap, then the header
/// row of the result list sit above the results.
const FIRST_RESULT_ROW: u16 = 5;

/// Returns the style that the theme gives one semantic role.
///
/// The tests read every expected color through this lookup, so the palette
/// stays owned by the theme module alone and a recolor never edits a test.
fn role(role: ThemeRole) -> Style {
    Theme::new().style(role)
}

/// The largest number of picker operations that one test drains.
const PICKER_STEPS_MAX: usize = 8;

/// Creates one workspace and one session over it.
///
/// The root is the canonical path of the temporary directory, so it matches
/// the path that a loaded buffer holds.
fn workspace() -> (TempDir, Session) {
    workspace_sized(WIDTH, HEIGHT)
}

/// Creates one workspace and one session of one terminal size over it.
fn workspace_sized(width: u16, height: u16) -> (TempDir, Session) {
    workspace_with(width, height, EditorSettings::default())
}

/// Creates one workspace and one session of one terminal size and one settings
/// value over it.
fn workspace_with(width: u16, height: u16, settings: EditorSettings) -> (TempDir, Session) {
    let dir = TempDir::new("picker");
    dir.file(
        "src/main.rs",
        "fn main() {\n    // one\n    let needle = 1;\n}\n",
    );
    dir.file("src/mode.rs", "pub enum Mode {}\n");
    dir.file("README.md", "kvim\n");
    dir.file(".gitignore", "target/\n");
    dir.file("target/debug/kvim", "binary\n");
    let root = dir.path.clone();
    let session = Session::new(Rect::new(0, 0, width, height), settings, test_root(root));
    (dir, session)
}

/// Creates one workspace of `files` root files, and one session over it.
///
/// Every file carries its own name in its first line, so the preview of one
/// selected row names the row that asked for it. The names sit at the root, so
/// the file picker lists exactly `files` rows and none of them scrolls while
/// the count stays inside the visible result rows.
fn numbered_workspace(files: usize) -> (TempDir, Session) {
    let dir = TempDir::new("picker-page");
    for index in 0..files {
        let name = format!("row{index}.rs");
        dir.file(&name, &format!("// {name}\n"));
    }
    let session = Session::new(
        Rect::new(0, 0, WIDTH, HEIGHT),
        EditorSettings::default(),
        test_root(dir.path.clone()),
    );
    (dir, session)
}

/// Feeds one plain character key.
fn press(session: &mut Session, value: char) {
    session.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char(value))), NOW);
}

/// Feeds one key with the control chord.
fn press_ctrl(session: &mut Session, value: char) {
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char(value))), NOW);
}

/// Feeds one plain key without a character.
fn press_code(session: &mut Session, code: KeyCode) {
    session.handle_event(TerminalEvent::Key(Key::plain(code)), NOW);
}

/// Feeds one key without a character with the control chord.
fn press_ctrl_code(session: &mut Session, code: KeyCode) {
    session.handle_event(TerminalEvent::Key(Key::ctrl(code)), NOW);
}

/// Feeds a run of plain character keys.
fn type_keys(session: &mut Session, keys: &str) {
    for value in keys.chars() {
        press(session, value);
    }
}

/// Opens one picker through its first-release binding.
fn open_picker(session: &mut Session, keys: &str) {
    press(session, ' ');
    type_keys(session, keys);
}

/// Runs every queued worker picker operation, as the event loop does.
///
/// A search reaches the process service, so this helper leaves it for the test
/// that publishes its output.
fn drain(session: &mut Session) {
    for _ in 0..PICKER_STEPS_MAX {
        let Some(request) = session.take_picker_request() else {
            return;
        };
        if request.command().is_some() {
            continue;
        }
        let _ = session.apply_picker_result(request.run(&CancellationToken::new()));
    }
    panic!("one transition queues fewer picker requests than the bound");
}

/// Runs the queued file operation, as the event loop does.
fn drain_file(session: &mut Session) {
    if let Some(request) = session.take_file_request() {
        let _ = session.apply_file_result(request.run());
    }
}

/// Runs the queued analysis job, as the event loop does.
///
/// An open picker covers the buffer below it, so the one job that this call
/// runs is the highlight of the shown preview.
fn drain_analysis(session: &mut Session) -> Redraw {
    let Some(request) = session.take_analysis_request() else {
        return Redraw::Skipped;
    };
    session.apply_analysis_result(request.run(&CancellationToken::new()))
}

/// Returns the body of the preview column, below its title row and the gap.
fn preview_body(session: &Session) -> Rect {
    let preview = picker_areas(session.area())
        .preview
        .expect("the test terminal is wide");
    Rect::new(
        preview.x,
        preview.y + 2,
        preview.width,
        preview.height.saturating_sub(2),
    )
}

/// Renders one session and returns the terminal cell buffer.
fn draw(session: &Session) -> CellBuffer {
    let area = session.area();
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("the test backend never fails");
    terminal
        .draw(|frame| session.render(frame))
        .expect("the test backend never fails");
    terminal.backend().buffer().clone()
}

/// Renders one session and returns the cell that holds the terminal cursor.
///
/// The picker covers the complete terminal and owns the one cursor cell that
/// the frame reports, so this cell is the cursor of the query row.
fn cursor_position(session: &Session) -> (u16, u16) {
    let area = session.area();
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("the test backend never fails");
    terminal
        .draw(|frame| session.render(frame))
        .expect("the test backend never fails");
    let position = terminal
        .get_cursor_position()
        .expect("the test backend never fails");
    (position.x, position.y)
}

/// Returns one row of a rendered buffer as text, without trailing blanks.
fn row_of(buffer: &CellBuffer, y: u16) -> String {
    let area = *buffer.area();
    let mut text = String::new();
    for x in area.x..area.right() {
        if let Some(cell) = buffer.cell((x, y)) {
            text.push_str(cell.symbol());
        }
    }
    text.trim_end().to_owned()
}

/// Returns one row of one region as text, without trailing blanks.
fn region_row(buffer: &CellBuffer, area: Rect, y: u16) -> String {
    let mut text = String::new();
    for x in area.x..area.right() {
        if let Some(cell) = buffer.cell((x, y)) {
            text.push_str(cell.symbol());
        }
    }
    text.trim_end().to_owned()
}

/// Returns the visible result rows of the picker, without the leading marker
/// column and the icon column, so the assertions read the candidate text alone.
///
/// Every test session keeps the shown icons of the default settings, so the
/// icon column stands between the marker and the filename.
fn results(session: &Session) -> Vec<String> {
    result_rows(session, RESULT_MARKER_CELLS + RESULT_ICON_CELLS)
}

/// Returns the visible result rows of the picker after `skip` leading cells.
fn result_rows(session: &Session, skip: u16) -> Vec<String> {
    let buffer = draw(session);
    let mut area = picker_areas(session.area()).results;
    area.x = area.x.saturating_add(skip);
    area.width = area.width.saturating_sub(skip);
    (area.y..area.bottom())
        .map(|y| region_row(&buffer, area, y))
        .filter(|row| !row.is_empty())
        .collect()
}

/// Returns the complete query row of the picker, match counter included.
fn query_row(session: &Session) -> String {
    let buffer = draw(session);
    let area = picker_areas(session.area()).prompt;
    region_row(&buffer, area, area.y)
}

/// Returns the query row of the picker without its match counter.
///
/// The counter stands at the right edge of the same row, so at least two blanks
/// separate it from the typed query in every test terminal.
fn prompt_row(session: &Session) -> String {
    let row = query_row(session);
    match row.rsplit_once("  ") {
        Some((query, _)) => query.trim_end().to_owned(),
        None => row,
    }
}

/// Returns the glyph that one rendered cell holds.
fn symbol_at(buffer: &CellBuffer, x: u16, y: u16) -> String {
    buffer
        .cell((x, y))
        .expect("the tests read cells of the rendered terminal")
        .symbol()
        .to_owned()
}

/// Returns the foreground color of one rendered cell.
fn foreground_at(buffer: &CellBuffer, x: u16, y: u16) -> Option<Color> {
    buffer
        .cell((x, y))
        .expect("the tests read cells of the rendered terminal")
        .style()
        .fg
}

/// Returns the background color of one rendered cell.
fn background_at(buffer: &CellBuffer, x: u16, y: u16) -> Option<Color> {
    buffer
        .cell((x, y))
        .expect("the tests read cells of the rendered terminal")
        .style()
        .bg
}

/// Splits one painted result row into its filename and its directory.
///
/// The row leaves [`RESULT_COLUMN_GAP_CELLS`] blank cells between the two, so
/// the first run of two blanks names the boundary.
fn split_result_row(row: &str) -> (&str, &str) {
    row.split_once("  ")
        .map_or((row, ""), |(name, rest)| (name, rest.trim_start()))
}

/// Returns the number of blank cells before the first glyph of one row.
fn leading_blanks(row: &str) -> usize {
    row.chars().take_while(|value| *value == ' ').count()
}

/// Returns the offset of the selected result row.
fn selected_row(session: &Session) -> Option<u16> {
    let buffer = draw(session);
    (FIRST_RESULT_ROW..HEIGHT).find_map(|y| {
        let cell = buffer.cell((0, y))?;
        (cell.style().bg == role(ThemeRole::PickerSelection).bg).then_some(y - FIRST_RESULT_ROW)
    })
}

/// Returns the filename of the selected result row.
///
/// The offset that [`selected_row`] answers counts from the first visible row,
/// so the caller must keep every row visible for this lookup to name the
/// selected candidate.
fn selected_name(session: &Session) -> String {
    let row = selected_row(session).expect("one result row is selected");
    let rows = results(session);
    let row = rows
        .get(usize::from(row))
        .expect("the painted selection sits on one listed row");
    split_result_row(row).0.trim_end().to_owned()
}

/// Returns the first text row of the preview column.
fn preview_first_row(session: &Session) -> String {
    let body = preview_body(session);
    let buffer = draw(session);
    region_row(&buffer, body, body.y).trim_start().to_owned()
}

/// Publishes one complete search output as its two parts: the output and the
/// end.
fn search_parts(request: PickerRequest, stdout: &[u8]) -> Vec<PickerResult> {
    let Ok((_, mut stream)) = request.into_search() else {
        panic!("the query starts one search");
    };
    vec![
        stream.publish(ProcessPart::Output(stdout.to_vec())),
        stream.publish(ProcessPart::End(ProcessOutput {
            status_code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
            truncated: false,
        })),
    ]
}

/// Applies each part of one search.
fn apply_parts(session: &mut Session, parts: Vec<PickerResult>) {
    for part in parts {
        let _ = session.apply_picker_result(part);
    }
}

#[test]
fn the_file_picker_lists_the_workspace_with_the_filename_first() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);

    assert_eq!(
        prompt_row(&session),
        "> Search",
        "the empty query shows the placeholder"
    );
    let rows = results(&session);
    assert!(
        rows.iter().any(|row| row.starts_with("main.rs  src")),
        "the row shows the filename before its directory: {rows:?}"
    );
    assert!(
        rows.iter().all(|row| !row.contains("target")),
        "the walk honours the ignore rules: {rows:?}"
    );
}

#[test]
fn the_query_ranks_the_best_match_next_to_the_prompt() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "main");
    drain(&mut session);

    assert_eq!(prompt_row(&session), "> main");
    let rows = results(&session);
    assert!(
        rows.first().is_some_and(|row| row.starts_with("main.rs")),
        "the best match sits at the top: {rows:?}"
    );
}

#[test]
fn the_control_w_chord_removes_one_word_from_the_query() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "mode");
    drain(&mut session);
    assert_eq!(prompt_row(&session), "> mode");
    assert!(
        results(&session)
            .iter()
            .all(|row| !row.starts_with("main.rs")),
        "the query holds the result list to one file"
    );

    press_ctrl(&mut session, 'w');
    drain(&mut session);
    assert_eq!(
        prompt_row(&session),
        "> Search",
        "the chord removes the word and the placeholder returns"
    );
    let rows = results(&session);
    assert!(
        rows.iter().any(|row| row.starts_with("main.rs")),
        "the result list follows the query that the chord shortened: {rows:?}"
    );
}

#[test]
fn the_query_row_draws_its_cursor_at_the_position_of_the_prompt() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "fb");
    drain(&mut session);
    let (start, row) = cursor_position(&session);
    let prompt = picker_areas(session.area()).prompt;
    assert_eq!(
        row, prompt.y,
        "the cursor of the frame sits on the query row"
    );
    assert_eq!(
        start,
        prompt.x + 2,
        "the prefix `> ` takes two cells before the first character of the query"
    );

    type_keys(&mut session, "main");
    drain(&mut session);
    assert_eq!(
        cursor_position(&session),
        (start + 4, row),
        "the cursor follows the four typed characters"
    );

    // The picker reads its query through the prompt line, so the query row
    // draws the cursor of that line and follows every motion of it.
    press_code(&mut session, KeyCode::Home);
    assert_eq!(
        cursor_position(&session),
        (start, row),
        "`Home` returns the cursor to the first character of the query"
    );

    press_ctrl_code(&mut session, KeyCode::Right);
    assert_eq!(
        cursor_position(&session),
        (start + 4, row),
        "the word motion reaches the end of the one query word"
    );
    assert_eq!(
        prompt_row(&session),
        "> main",
        "no motion changes the query"
    );
}

#[test]
fn the_control_keys_move_the_selection_inside_the_picker() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    assert_eq!(selected_row(&session), Some(0));

    press_ctrl(&mut session, 'j');
    drain(&mut session);
    assert_eq!(selected_row(&session), Some(1));

    press_ctrl(&mut session, 'k');
    drain(&mut session);
    assert_eq!(selected_row(&session), Some(0));
}

#[test]
fn the_half_page_keys_step_the_picker_selection_and_stop_at_both_ends() {
    // Seven rows sit inside the nine visible rows of the test terminal, so no
    // row scrolls and the painted offset names the selected candidate.
    const ROWS: usize = 7;
    let (_dir, mut session) = numbered_workspace(ROWS);
    open_picker(&mut session, "ff");
    drain(&mut session);
    let step = picker_areas(session.area()).results.height / 2;
    let last = u16::try_from(ROWS - 1).expect("the row count is small");
    assert!(
        step > 1,
        "the test terminal shows more than three result rows"
    );
    assert!(step < last, "the step reaches the last row in two moves");
    assert_eq!(
        results(&session).len(),
        ROWS,
        "every row fits without a scroll"
    );
    assert_eq!(selected_row(&session), Some(0));

    press_ctrl(&mut session, 'd');
    drain(&mut session);
    assert_eq!(selected_row(&session), Some(step));

    // The second step passes the end of the list, so the last row holds it.
    press_ctrl(&mut session, 'd');
    drain(&mut session);
    assert_eq!(selected_row(&session), Some(last));

    press_ctrl(&mut session, 'd');
    drain(&mut session);
    assert_eq!(
        selected_row(&session),
        Some(last),
        "a step from the last row keeps the last row"
    );

    press_ctrl(&mut session, 'u');
    drain(&mut session);
    assert_eq!(selected_row(&session), Some(last - step));

    // The step passes the prompt, so the first row holds it.
    press_ctrl(&mut session, 'u');
    drain(&mut session);
    assert_eq!(selected_row(&session), Some(0));

    press_ctrl(&mut session, 'u');
    drain(&mut session);
    assert_eq!(
        selected_row(&session),
        Some(0),
        "a step from the first row keeps the first row"
    );
}

#[test]
fn the_half_page_keys_move_the_picker_preview_with_the_selection() {
    let (_dir, mut session) = numbered_workspace(7);
    open_picker(&mut session, "ff");
    drain(&mut session);
    let first = selected_name(&session);
    assert_eq!(preview_first_row(&session), format!("// {first}"));

    press_ctrl(&mut session, 'd');
    drain(&mut session);
    let stepped = selected_name(&session);
    assert_ne!(stepped, first, "the step selected another row");
    assert_eq!(
        preview_first_row(&session),
        format!("// {stepped}"),
        "the preview follows the stepped selection"
    );

    press_ctrl(&mut session, 'u');
    drain(&mut session);
    assert_eq!(selected_name(&session), first);
    assert_eq!(
        preview_first_row(&session),
        format!("// {first}"),
        "the preview follows the selection back"
    );
}

#[test]
fn the_half_page_keys_move_nothing_while_no_result_matches() {
    let (_dir, mut session) = numbered_workspace(7);
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "zqxjv");
    drain(&mut session);
    assert!(results(&session).is_empty(), "the query matches no row");

    for key in ['d', 'u'] {
        press_ctrl(&mut session, key);
        drain(&mut session);
        assert_eq!(
            selected_row(&session),
            None,
            "an empty result list selects no row"
        );
    }
}

#[test]
fn the_selected_row_paints_its_filename_with_the_row_foreground_not_the_title_color() {
    // The picker normally colors a candidate's filename with the title accent
    // so the reader finds it first, but that accent disappears against the
    // filled selection band, so the selected row must keep the band's own
    // readable foreground across the complete row, filename included.
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);

    let buffer = draw(&session);
    let area = picker_areas(session.area()).results;
    let filename_x = area.x + RESULT_MARKER_CELLS + RESULT_ICON_CELLS;
    let filename_fg = buffer
        .cell((filename_x, area.y))
        .expect("the selected row paints its first result")
        .style()
        .fg;
    assert_eq!(
        filename_fg,
        role(ThemeRole::PickerSelection).fg,
        "the filename keeps the readable foreground of the filled selection band"
    );
    assert_ne!(
        filename_fg,
        role(ThemeRole::Title).fg,
        "the title accent color would vanish against the accent selection band"
    );

    let marker_fg = buffer
        .cell((area.x, area.y))
        .expect("the selected row paints its marker")
        .style()
        .fg;
    assert_eq!(
        marker_fg, filename_fg,
        "the marker and the filename share the one readable foreground"
    );
}

#[test]
fn a_file_row_paints_the_marker_column_the_icon_the_name_and_the_dim_directory() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    // Both files of `src` match the query, and the selection moves to the
    // second of them, so the first row shows the colors of a plain row.
    type_keys(&mut session, "src");
    drain(&mut session);
    press_ctrl(&mut session, 'j');
    drain(&mut session);

    let buffer = draw(&session);
    let area = picker_areas(session.area()).results;
    let y = area.y;
    for x in area.x..area.x + RESULT_MARKER_CELLS {
        assert_eq!(
            symbol_at(&buffer, x, y),
            " ",
            "a row that is not selected keeps its marker column blank"
        );
    }

    let mut text_area = area;
    let text_x = RESULT_MARKER_CELLS + RESULT_ICON_CELLS;
    text_area.x += text_x;
    text_area.width -= text_x;
    let text = region_row(&buffer, text_area, y);
    let (name, directory) = split_result_row(&text);
    assert_eq!(directory, "src", "the row names the directory of the file");

    let icon = file_icon(name);
    let icon_x = area.x + RESULT_MARKER_CELLS;
    assert_eq!(
        symbol_at(&buffer, icon_x, y),
        icon.glyph,
        "the icon column shows the one file icon of `{name}`"
    );
    assert_eq!(
        foreground_at(&buffer, icon_x, y),
        role(ThemeRole::Icon(icon.role)).fg,
        "the icon carries the color of its own role"
    );
    assert_eq!(
        foreground_at(&buffer, text_area.x, y),
        role(ThemeRole::Title).fg,
        "the filename carries the title color, so the reader finds it first"
    );
    let directory_x = text_area.x
        + u16::try_from(text_cells(name)).expect("the filename stays inside the terminal")
        + RESULT_COLUMN_GAP_CELLS;
    assert_eq!(
        foreground_at(&buffer, directory_x, y),
        role(ThemeRole::PickerMuted).fg,
        "the directory follows the filename in a dim color"
    );
}

#[test]
fn a_search_row_names_its_line_its_directory_and_its_matched_text_after_the_icon() {
    // The result column of the default test terminal is too narrow for the
    // matched text, so this session takes a wider one.
    let (_dir, mut session) = workspace_sized(160, HEIGHT);
    open_picker(&mut session, "f/");
    type_keys(&mut session, "needle");
    let request = session
        .take_picker_request()
        .expect("the query starts one search");
    let result = search_parts(request, b"./src/main.rs\x003:9:    let needle = 1;\n");
    apply_parts(&mut session, result);

    assert_eq!(
        results(&session),
        vec!["main.rs:3  src  let needle = 1;".to_owned()],
        "the matched row keeps the filename, the line, the directory, and the text"
    );
    let buffer = draw(&session);
    let area = picker_areas(session.area()).results;
    assert_eq!(
        symbol_at(&buffer, area.x + RESULT_MARKER_CELLS, area.y),
        file_icon("main.rs").glyph,
        "a search row carries the icon of the file that holds the match"
    );
}

#[test]
fn a_buffer_row_without_a_directory_ends_after_its_name() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "o");

    assert_eq!(
        results(&session),
        vec!["[Scratch]".to_owned()],
        "a buffer without a file shows its name alone"
    );
    let buffer = draw(&session);
    let area = picker_areas(session.area()).results;
    assert_eq!(
        symbol_at(&buffer, area.x + RESULT_MARKER_CELLS, area.y),
        file_icon("[Scratch]").glyph,
        "a buffer name without an extension takes the default file icon"
    );
}

#[test]
fn hidden_icons_reserve_no_cell_and_keep_the_result_columns_aligned() {
    let mut settings = EditorSettings::default();
    settings.windows.file_tree_icons = FileTreeIcons::Hidden;
    let (_dir, mut session) = workspace_with(WIDTH, HEIGHT, settings);
    open_picker(&mut session, "ff");
    drain(&mut session);

    let rows = result_rows(&session, RESULT_MARKER_CELLS);
    assert!(
        rows.iter().any(|row| row.starts_with("main.rs  src")),
        "the hidden icon column moves the name to the marker column: {rows:?}"
    );
    let buffer = draw(&session);
    let area = picker_areas(session.area()).results;
    for (offset, row) in rows.iter().enumerate() {
        let y = area.y
            + u16::try_from(offset).expect("the visible rows stay inside the terminal height");
        assert_eq!(
            symbol_at(&buffer, area.x + RESULT_MARKER_CELLS, y),
            row.chars()
                .next()
                .expect("every listed row holds one glyph")
                .to_string(),
            "every name starts on the same column when the icons stay hidden"
        );
    }
}

#[test]
fn the_marker_and_the_selection_band_mark_the_selected_row_alone() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    press_ctrl(&mut session, 'j');
    drain(&mut session);

    let buffer = draw(&session);
    let area = picker_areas(session.area()).results;
    let selected = area.y + 1;
    let marker = Rect::new(area.x, selected, RESULT_MARKER_CELLS, 1);
    assert_eq!(
        region_row(&buffer, marker, selected),
        RESULT_SELECTED_MARKER.trim_end(),
        "the marker names the selected row"
    );
    let band = role(ThemeRole::PickerSelection).bg;
    for x in area.x..area.right() {
        assert_eq!(
            background_at(&buffer, x, selected),
            band,
            "the band covers the complete selected row"
        );
    }
    assert_eq!(
        region_row(
            &buffer,
            Rect::new(area.x, area.y, RESULT_MARKER_CELLS, 1),
            area.y
        ),
        "",
        "no other row shows the marker"
    );
    assert_ne!(
        background_at(&buffer, area.x, area.y),
        band,
        "no other row carries the band"
    );
}

#[test]
fn a_narrow_results_column_clips_every_result_row_inside_its_rectangle() {
    // The width keeps the preview beside the smallest result column that the
    // layout allows, so every row of the search picker runs past its edge.
    let (_dir, mut session) = workspace_sized(68, HEIGHT);
    open_picker(&mut session, "f/");
    type_keys(&mut session, "needle");
    let request = session
        .take_picker_request()
        .expect("the query starts one search");
    let result = search_parts(request, b"./src/main.rs\x003:9:    let needle = 1;\n");
    apply_parts(&mut session, result);

    let areas = picker_areas(session.area());
    let column = areas.results;
    let preview = areas.preview.expect("the width keeps one preview");
    assert!(
        usize::from(column.width) < text_cells("main.rs:3  src  let needle = 1;"),
        "the narrow column cannot hold the complete row"
    );
    assert_eq!(
        results(&session),
        vec!["main.rs:3  s".to_owned()],
        "the row stops at the right edge of the result column"
    );

    let buffer = draw(&session);
    for y in column.y..column.bottom() {
        for x in column.right()..preview.x {
            assert_eq!(
                symbol_at(&buffer, x, y),
                " ",
                "no row writes a cell outside the result column"
            );
        }
    }
    assert_eq!(
        background_at(&buffer, column.right() - 1, column.y),
        role(ThemeRole::PickerSelection).bg,
        "the band of the selected row reaches the right edge of the column"
    );
    assert_ne!(
        background_at(&buffer, column.right(), column.y),
        role(ThemeRole::PickerSelection).bg,
        "the band stops at that edge"
    );
}

#[test]
fn each_picker_kind_centers_its_own_title_beside_the_close_hint() {
    for (keys, title) in [("ff", "Files"), ("f/", "Search"), ("o", "Buffers")] {
        let (_dir, mut session) = workspace();
        open_picker(&mut session, keys);
        drain(&mut session);

        let area = picker_areas(session.area())
            .title
            .expect("the test terminal shows the title row");
        let row = region_row(&draw(&session), area, area.y);
        assert!(
            row.ends_with("esc"),
            "the close hint keeps the right edge of the title row: {row}"
        );
        assert_eq!(
            row.trim_end_matches("esc").trim(),
            title,
            "the title row names this picker kind: {row}"
        );
        assert_eq!(
            leading_blanks(&row),
            (usize::from(area.width) - title.len()) / 2,
            "the title centers over the results column: {row}"
        );
    }
}

#[test]
fn a_narrow_results_column_keeps_the_centered_title_clear_of_the_close_hint() {
    // A narrow column cannot center `Buffers` and still clear the `esc` hint,
    // so the title moves left and then clips. The hint always survives.
    for width in [10, 12] {
        let (_dir, mut session) = workspace_sized(width, HEIGHT);
        open_picker(&mut session, "o");
        drain(&mut session);

        let area = picker_areas(session.area())
            .title
            .expect("the test terminal shows the title row");
        let row = region_row(&draw(&session), area, area.y);
        assert!(
            row.ends_with("esc"),
            "the close hint survives the narrow column: {row}"
        );
        let title = row.trim_end_matches("esc");
        assert!(
            title.ends_with(' '),
            "one blank stands between the title and the hint: {row}"
        );
        let title = title.trim();
        assert!(
            !title.is_empty() && "Buffers".starts_with(title),
            "the title clips instead of printing over the hint: {row}"
        );
    }
}

#[test]
fn the_query_row_reports_the_matched_count_beside_the_candidate_count() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);

    // The fixture holds four files that the ignore rules keep.
    assert!(
        query_row(&session).ends_with("4 / 4"),
        "the empty query matches every candidate: {}",
        query_row(&session)
    );

    type_keys(&mut session, "main");
    drain(&mut session);
    assert!(
        query_row(&session).ends_with("1 / 4"),
        "the query narrows the matched count alone: {}",
        query_row(&session)
    );
    assert_eq!(
        prompt_row(&session),
        "> main",
        "the counter never prints over the typed query"
    );
}

#[test]
fn the_results_header_and_the_preview_title_center_over_their_columns() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "main");
    drain(&mut session);

    let areas = picker_areas(session.area());
    let buffer = draw(&session);
    let header = areas
        .results_header
        .expect("the test terminal shows the header row");
    let row = region_row(&buffer, header, header.y);
    assert_eq!(row.trim(), "Results");
    assert_eq!(
        leading_blanks(&row),
        (usize::from(header.width) - "Results".len()) / 2,
        "the header centers over the results column: {row}"
    );

    let preview = areas.preview.expect("the test terminal is wide");
    let title = region_row(&buffer, preview, preview.y);
    assert_eq!(title.trim(), "main.rs");
    assert_eq!(
        leading_blanks(&title),
        (usize::from(preview.width) - " main.rs ".len()) / 2 + 1,
        "the preview title centers over the preview column: {title}"
    );
}

#[test]
fn the_wide_layout_gives_the_preview_three_quarters_of_the_width() {
    let areas = picker_areas(Rect::new(0, 0, 120, 40));
    let preview = areas.preview.expect("a wide terminal shows the preview");
    assert_eq!(preview.width, 120 * PREVIEW_WIDTH_PERCENT / 100);
    assert_eq!(
        preview.x,
        areas.results.width + 1,
        "one column separates them"
    );
    let title = areas.title.expect("a tall terminal shows the title row");
    assert_eq!(title.y, 0, "the title sits at the top");
    assert_eq!(
        areas.prompt.y,
        title.y + 2,
        "the title row and its gap sit above the prompt"
    );
    let header = areas
        .results_header
        .expect("a tall terminal shows the header row");
    assert_eq!(
        header.y,
        areas.prompt.y + 2,
        "one row separates the prompt from the header of the result list"
    );
    assert_eq!(
        areas.results.y,
        header.y + 1,
        "the results start directly below their header"
    );
    let hint = areas.hint.expect("a tall terminal shows the hint row");
    assert_eq!(
        hint.y,
        areas.results.bottom(),
        "the hint row sits directly below the results"
    );
}

#[test]
fn a_terminal_that_just_affords_the_complete_chrome_keeps_one_result_row() {
    let areas = picker_areas(Rect::new(0, 0, 80, 8));
    assert!(
        areas.title.is_some() && areas.results_header.is_some() && areas.hint.is_some(),
        "eight rows are the shortest terminal that affords the complete chrome"
    );
    assert_eq!(areas.results.height, 1, "one result row remains");
}

#[test]
fn a_short_terminal_drops_the_title_row_and_the_hint_row_but_keeps_one_result_row() {
    let areas = picker_areas(Rect::new(0, 0, 80, 3));
    assert_eq!(
        areas.title, None,
        "three rows cannot afford the title row and one result row too"
    );
    assert_eq!(
        areas.hint, None,
        "the hint row drops together with the title row"
    );
    assert_eq!(areas.prompt.height, 1, "the prompt stays mandatory");
    assert_eq!(
        areas.results.height, 1,
        "the picker always shows at least one match"
    );
}

#[test]
fn a_terminal_too_short_for_the_header_row_drops_it_and_keeps_the_result_rows() {
    // Seven rows afford the complete chrome of every row except the header of
    // the result list, so the chrome drops together rather than eating the one
    // row that the results need.
    let areas = picker_areas(Rect::new(0, 0, 80, 7));
    assert_eq!(
        areas.results_header, None,
        "the header row drops with the rest of the optional chrome"
    );
    assert_eq!(areas.title, None, "the title row drops with the header row");
    assert_eq!(areas.hint, None, "the hint row drops with the header row");
    assert_eq!(
        areas.results.y,
        areas.prompt.y + 2,
        "without the header the results follow the notice row directly"
    );
    assert!(
        areas.results.height >= 1,
        "a short terminal still shows a result row"
    );
}

#[test]
fn a_narrow_terminal_drops_the_preview() {
    let areas = picker_areas(Rect::new(0, 0, 40, 12));
    assert_eq!(areas.preview, None);
    assert_eq!(areas.results.width, 40, "the results take the full width");
    assert_eq!(areas.prompt.width, 40);
}

#[test]
fn the_picker_shows_the_preview_of_the_selected_row() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "main");
    drain(&mut session);

    let buffer = draw(&session);
    let preview = picker_areas(session.area())
        .preview
        .expect("the test terminal is wide");
    let rows: Vec<String> = (preview.y..HEIGHT).map(|y| row_of(&buffer, y)).collect();
    assert!(
        rows.iter().any(|row| row.contains("fn main()")),
        "the preview shows the file: {rows:?}"
    );
}

#[test]
fn a_stale_preview_never_reaches_the_screen() {
    let (dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);

    let stale = PickerResult::Preview {
        key: PreviewKey::new(
            test_root(dir.path.clone()),
            kvim_path::WorktreeRelativePath::new("src/mode.rs").expect("the preview path is valid"),
            PreviewTarget::Match { line: 400 },
            12,
        ),
        outcome: Ok(Preview {
            first_line: 400,
            lines: vec!["stale preview line".to_owned()],
            truncated: false,
        }),
    };
    assert_eq!(session.apply_picker_result(stale), Redraw::Skipped);
    let buffer = draw(&session);
    let rows: Vec<String> = (0..HEIGHT).map(|y| row_of(&buffer, y)).collect();
    assert!(
        rows.iter().all(|row| !row.contains("stale preview line")),
        "the reader already moved past that row: {rows:?}"
    );
}

#[cfg(feature = "grammar-rust")]
#[test]
fn the_preview_paints_the_syntax_of_a_rust_file() {
    use kvim_language::SyntaxRole;

    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "main");
    drain(&mut session);
    assert_eq!(
        drain_analysis(&mut session),
        Redraw::Needed,
        "the highlight of a Rust preview reaches the screen"
    );

    let body = preview_body(&session);
    let buffer = draw(&session);
    // The first line of the previewed file is `fn main() {`, and the text of
    // every preview row starts one cell inside the column.
    assert_eq!(
        symbol_at(&buffer, body.x + 1, body.y),
        "f",
        "the preview starts at the first line of the file"
    );
    assert_eq!(
        foreground_at(&buffer, body.x + 1, body.y),
        role(ThemeRole::Syntax(SyntaxRole::Keyword)).fg,
        "the keyword of the preview carries its syntax color"
    );
    assert_ne!(
        foreground_at(&buffer, body.x + 1, body.y),
        role(ThemeRole::Text).fg,
        "a highlighted preview no longer paints one plain color"
    );
}

#[test]
fn a_preview_of_an_unsupported_file_paints_plain_text() {
    // No adapter of any build serves a `.gitignore` file, so its preview asks
    // for no highlight job at all.
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "gitig");
    drain(&mut session);
    assert_eq!(
        drain_analysis(&mut session),
        Redraw::Skipped,
        "an unsupported preview publishes no span"
    );

    let body = preview_body(&session);
    let buffer = draw(&session);
    assert_eq!(
        region_row(&buffer, body, body.y),
        " target/",
        "the preview shows the file"
    );
    for x in body.x..body.right() {
        assert_eq!(
            foreground_at(&buffer, x, body.y),
            role(ThemeRole::Text).fg,
            "every cell of an unsupported preview keeps the text color"
        );
    }
}

#[cfg(feature = "grammar-rust")]
#[test]
fn a_stale_preview_highlight_never_reaches_the_screen() {
    // The query keeps the two Rust files alone, so both rows ask for one
    // highlight and the stale answer names the row that the reader left.
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "rs");
    drain(&mut session);
    let stale = session
        .take_analysis_request()
        .expect("the selected Rust preview asks for one highlight");

    press_ctrl(&mut session, 'j');
    drain(&mut session);
    assert_eq!(
        session.apply_analysis_result(stale.run(&CancellationToken::new())),
        Redraw::Skipped,
        "the reader already moved past that row"
    );

    let body = preview_body(&session);
    let buffer = draw(&session);
    for x in body.x..body.right() {
        assert_eq!(
            foreground_at(&buffer, x, body.y),
            role(ThemeRole::Text).fg,
            "the newer preview keeps its plain text until its own answer arrives"
        );
    }

    // The rejection kept the slot of the newer row free, so that row still
    // receives its own highlight.
    assert_eq!(
        drain_analysis(&mut session),
        Redraw::Needed,
        "the newer selection asks for its own highlight and paints it"
    );
    let buffer = draw(&session);
    assert_ne!(
        foreground_at(&buffer, body.x + 1, body.y),
        role(ThemeRole::Text).fg,
        "the answer of the newer row reaches the screen"
    );
}

#[cfg(feature = "grammar-rust")]
#[test]
fn a_running_preview_highlight_keeps_the_shared_analysis_slot() {
    // The preview highlight and the buffer analysis submit through one slot,
    // and a submission cancels the job that held it. A buffer job taken while
    // a preview highlight runs would therefore cancel that highlight, the
    // preview would ask again and cancel the buffer job in turn, and neither
    // kind would ever answer. The preview keeps the slot until it answers.
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "rs");
    drain(&mut session);

    let running = session
        .take_analysis_request()
        .expect("the selected Rust preview asks for one highlight");
    assert_eq!(
        running.buffer(),
        None,
        "the job names the preview, no buffer"
    );
    assert!(
        session.take_analysis_request().is_none(),
        "the buffer analysis waits for the running preview highlight"
    );

    assert_eq!(
        session.apply_analysis_result(running.run(&CancellationToken::new())),
        Redraw::Needed,
        "the highlight of the selected row reaches the screen"
    );
    assert!(
        session.take_analysis_request().is_none(),
        "the answered highlight is never asked for a second time"
    );
}

#[test]
fn an_oversized_ignore_file_is_named_in_the_picker_message() {
    // A wide terminal keeps the whole message, because a split picker clips it
    // at the width of its list column.
    let (dir, mut session) = workspace_sized(240, HEIGHT);
    let ignore = dir.file(".gitignore", "target\n");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&ignore)
        .and_then(|file| file.set_len(kvim_workspace::IGNORE_FILE_BYTES_MAX + 1))
        .expect("the temporary file grows");
    open_picker(&mut session, "ff");
    drain(&mut session);

    let buffer = draw(&session);
    let rows: Vec<String> = (0..HEIGHT).map(|y| row_of(&buffer, y)).collect();
    assert!(
        rows.iter()
            .any(|row| row.contains("ignore file too large: .gitignore")),
        "the message names the file: {rows:?}"
    );
}

#[test]
fn a_search_shows_each_part_while_it_runs_and_completes_a_split_record() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "f/");
    type_keys(&mut session, "needle");
    let request = session
        .take_picker_request()
        .expect("the query starts one search");
    let Ok((_, mut stream)) = request.into_search() else {
        panic!("the query starts one search");
    };
    // The first part ends inside the second record.
    let first = stream.publish(ProcessPart::Output(
        b"./src/main.rs\x003:9:    let needle = 1;\n./src/main.rs\x004:".to_vec(),
    ));
    assert_eq!(session.apply_picker_result(first), Redraw::Needed);
    assert_eq!(
        results(&session).len(),
        1,
        "the first part is shown at once"
    );

    let second = stream.publish(ProcessPart::Output(b"1:needle again\n".to_vec()));
    assert_eq!(session.apply_picker_result(second), Redraw::Needed);
    let buffer = draw(&session);
    let rows: Vec<String> = (0..HEIGHT).map(|y| row_of(&buffer, y)).collect();
    assert!(
        rows.iter().any(|row| row.contains("main.rs:4")),
        "the split record is one row: {rows:?}"
    );
    assert!(
        rows.iter().all(|row| !row.contains("first part only")),
        "a streamed list is no first part: {rows:?}"
    );
}

#[cfg(feature = "grammar-rust")]
#[test]
fn the_matched_line_of_a_search_preview_paints_over_the_highlight() {
    use kvim_language::SyntaxRole;

    let (_dir, mut session) = workspace();
    open_picker(&mut session, "f/");
    type_keys(&mut session, "needle");
    let request = session
        .take_picker_request()
        .expect("the query starts one search");
    let result = search_parts(request, b"./src/main.rs\x003:9:    let needle = 1;\n");
    apply_parts(&mut session, result);
    drain(&mut session);
    assert_eq!(
        drain_analysis(&mut session),
        Redraw::Needed,
        "the highlight of a Rust preview reaches the screen"
    );

    let body = preview_body(&session);
    let buffer = draw(&session);
    assert_eq!(
        foreground_at(&buffer, body.x + 1, body.y),
        role(ThemeRole::Syntax(SyntaxRole::Keyword)).fg,
        "the unmarked rows of the same preview carry their syntax colors"
    );

    // The match stands on the third line of the file, and the preview starts
    // at the first one, so the marked row is the third row of the body. Its
    // text is `    let needle = 1;`, whose keyword would otherwise be colored.
    let marked = role(ThemeRole::Text).patch(role(ThemeRole::CurrentSearchMatch));
    assert_eq!(
        symbol_at(&buffer, body.x + 5, body.y + 2),
        "l",
        "the marked row holds the matched line"
    );
    for x in body.x..body.right() {
        assert_eq!(
            background_at(&buffer, x, body.y + 2),
            marked.bg,
            "the band of the matched line covers the complete row"
        );
        assert_eq!(
            foreground_at(&buffer, x, body.y + 2),
            marked.fg,
            "the marker of the matched line paints over its syntax colors"
        );
    }
}

#[test]
fn a_truncated_preview_shows_its_own_notice() {
    let (dir, mut session) = workspace();
    std::fs::write(
        dir.join("src/main.rs"),
        "x".repeat(kvim_workspace::PREVIEW_LINE_CHARS_MAX + 1),
    )
    .expect("the temporary directory is writable");
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "main");
    drain(&mut session);

    let buffer = draw(&session);
    let rows: Vec<String> = (0..HEIGHT).map(|y| row_of(&buffer, y)).collect();
    assert!(
        rows.iter().any(|row| row.contains("preview stops")),
        "the picker reports preview clipping: {rows:?}"
    );
}

#[test]
fn a_superseded_search_never_reaches_the_screen() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "f/");
    type_keys(&mut session, "need");
    let request = session
        .take_picker_request()
        .expect("the query starts one search");
    assert!(request.command().is_some(), "a search runs one command");

    // The next key makes the running search obsolete.
    press(&mut session, 'l');
    let obsolete = search_parts(request, b"./src/main.rs\x003:9:let needle = 1;\n");
    for part in obsolete {
        assert_eq!(session.apply_picker_result(part), Redraw::Skipped);
    }
    assert!(
        results(&session)
            .iter()
            .all(|row| !row.contains("main.rs:3")),
        "the result of the older query never reaches the screen"
    );
}

#[test]
fn accepting_one_search_row_opens_the_file_at_the_matched_line() {
    // The statusline names the full path, so a wide terminal keeps the cursor
    // position visible however long the temporary directory path is.
    let (_dir, mut session) = workspace_sized(400, HEIGHT);
    open_picker(&mut session, "f/");
    type_keys(&mut session, "needle");
    let request = session
        .take_picker_request()
        .expect("the query starts one search");
    let result = search_parts(request, b"./src/main.rs\x003:9:    let needle = 1;\n");
    apply_parts(&mut session, result);
    let rows = results(&session);
    assert!(
        rows.iter().any(|row| row.starts_with("main.rs:3  src")),
        "the matched line names its file, its line, and its directory: {rows:?}"
    );

    press_code(&mut session, KeyCode::Enter);
    drain_file(&mut session);
    assert_eq!(session.active_buffer().name(), "main.rs");
    let buffer = draw(&session);
    let statusline = row_of(&buffer, HEIGHT - 2);
    assert!(
        statusline.ends_with("3:9"),
        "the cursor sits at the matched position: {statusline}"
    );
}

#[test]
fn cancelling_the_picker_restores_the_previous_view() {
    let (_dir, mut session) = workspace();
    let before = draw(&session);

    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "ma");
    drain(&mut session);
    press_ctrl(&mut session, 'j');
    assert_ne!(draw(&session), before, "the picker covers the terminal");

    press_code(&mut session, KeyCode::Esc);
    assert_eq!(draw(&session), before, "the previous view returns exactly");
}

#[test]
fn a_missing_search_command_is_reported_once_and_keeps_the_editor_usable() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "f/");
    type_keys(&mut session, "x");
    session
        .take_picker_request()
        .expect("the query starts one search");

    let _ = session.abandon_picker_request(PickerSlot::Candidates, PickerFailure::CommandMissing);
    let reported = session
        .message()
        .map(|message| message.text().to_owned())
        .unwrap_or_default();
    assert!(
        reported.contains("`rg`"),
        "the editor names the missing command: {reported}"
    );

    // The next key clears the message line, and the second failure adds no
    // second report.
    press_ctrl(&mut session, 'j');
    let _ = session.abandon_picker_request(PickerSlot::Candidates, PickerFailure::CommandMissing);
    assert_eq!(session.message().map(|message| message.text()), None);

    // The editor stays fully usable without the search picker.
    press_code(&mut session, KeyCode::Esc);
    press(&mut session, 'i');
    type_keys(&mut session, "ok");
    assert_eq!(session.buffer().to_string(), "ok\n");
}

#[test]
fn the_buffer_picker_lists_the_loaded_buffers() {
    let (dir, mut session) = workspace();
    session.open_path(dir.join("src/main.rs"));
    drain_file(&mut session);

    open_picker(&mut session, "o");
    let rows = results(&session);
    assert!(
        rows.iter().any(|row| row.starts_with("main.rs  src")),
        "the loaded buffer is one row: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.starts_with("[Scratch]")),
        "the scratch buffer is one row: {rows:?}"
    );
}

#[test]
fn an_accepted_picker_row_records_the_position_that_it_left() {
    let (_dir, mut session) = workspace();
    assert_eq!(session.active_buffer().name(), "[Scratch]");

    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "main");
    drain(&mut session);
    press_code(&mut session, KeyCode::Enter);
    drain_file(&mut session);
    assert_eq!(session.active_buffer().name(), "main.rs");

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.active_buffer().name(),
        "[Scratch]",
        "`Ctrl-O` returns to the buffer that the accepted row left"
    );

    // A terminal reports `Ctrl-I` as `Tab`.
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(
        session.active_buffer().name(),
        "main.rs",
        "`Tab` returns to the accepted row"
    );
}

#[test]
fn the_preview_rows_follow_a_resize_of_the_terminal() {
    let (_dir, mut session) = workspace();
    open_picker(&mut session, "ff");
    drain(&mut session);
    type_keys(&mut session, "main");
    drain(&mut session);

    let _ = session.handle_event(
        TerminalEvent::Resize {
            columns: WIDTH,
            rows: 20,
        },
        Duration::ZERO,
    );
    let request = session
        .take_picker_request()
        .expect("a new pane height asks for a new preview");
    let kvim_workspace::PickerRequest::Preview(key) = request else {
        panic!("the request is the preview of the selected row");
    };
    assert_eq!(key.rows(), 20, "the preview reads the rows of the new pane");
}

/// Starts one streamed search whose command writes matches without an end.
///
/// The parts are small, so a part holds a few rows.
fn endless_search(
    session: &mut Session,
) -> (
    kvim_runtime::Runtime<PickerResult>,
    kvim_runtime::EventReceiver<PickerResult>,
) {
    use kvim_runtime::{
        OutputBound, ProcessRequest, PublicationGate, RequestSlot, Runtime, RuntimeLimits,
    };

    open_picker(session, "f/");
    type_keys(session, "needle");
    let request = session
        .take_picker_request()
        .expect("the query starts one search");
    let Ok((_, mut stream)) = request.into_search() else {
        panic!("the query starts one search");
    };
    let mut command = ProcessRequest::new("sh", OutputBound::Unbounded, OutputBound::Unbounded);
    command.args = vec![
        "-c".into(),
        "while :; do printf './src/main.rs\\0003:1:needle\\n'; done".into(),
    ];
    let (runtime, events) = Runtime::with_limits(RuntimeLimits::new(1, 1).unwrap());
    let handle =
        PublicationGate::default().begin(RequestSlot::new(1), &runtime.cancellation_root());
    let part_bytes = 1024;
    let demand = runtime
        .submit_streamed_process(handle, command, part_bytes, move |part| {
            stream.publish(part)
        })
        .unwrap();
    session.attach_search_demand(demand);
    (runtime, events)
}

/// Waits a short while for the next part of a search.
async fn next_part(
    events: &mut kvim_runtime::EventReceiver<PickerResult>,
) -> Option<Result<PickerResult, kvim_runtime::RuntimeError>> {
    tokio::time::timeout(Duration::from_millis(300), events.recv())
        .await
        .ok()
        .flatten()
        .map(|event| event.result)
}

#[tokio::test]
async fn the_search_picker_asks_for_rows_only_when_the_user_scrolls_to_them() {
    let (_dir, mut session) = workspace();
    let (runtime, mut events) = endless_search(&mut session);

    // The list asks until it holds the visible rows and one screen more, and
    // then it asks for nothing.
    let mut parts = 0;
    while let Some(part) = next_part(&mut events).await {
        let _ = session.apply_picker_result(part.unwrap());
        drain(&mut session);
        parts += 1;
        assert!(parts < 1000, "the list stops asking");
    }
    assert!(parts > 0, "the first part needs no request");

    // The selection reaches the end of the rows, and the list asks for the
    // next part.
    let mut asked = None;
    for _ in 0..200 {
        press_ctrl(&mut session, 'd');
        drain(&mut session);
        if let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(5), events.recv()).await
        {
            asked = Some(event.result);
            break;
        }
    }
    let part = asked.expect("a scroll to the end asks for the next part");
    assert!(matches!(
        part,
        Ok(PickerResult::Matches {
            complete: false,
            ..
        })
    ));

    // A closed picker drops the demand, which ends the command.
    press_code(&mut session, KeyCode::Esc);
    drain(&mut session);
    let mut ended = None;
    while let Some(result) = next_part(&mut events).await {
        if result.is_err() {
            ended = Some(result);
            break;
        }
    }
    assert!(matches!(
        ended,
        Some(Err(kvim_runtime::RuntimeError::Cancelled))
    ));
    runtime.shutdown().await;
}

#[test]
fn the_file_picker_ranks_every_file_and_loads_rows_while_the_user_scrolls() {
    // Far more files than two screens, so the list holds only a part of them.
    const FILES: usize = 200;
    let (_dir, mut session) = numbered_workspace(FILES);
    open_picker(&mut session, "ff");
    let walk = session.take_picker_request().expect("the picker walks");
    let _ = session.apply_picker_result(walk.run(&CancellationToken::new()));
    let rank = session
        .take_picker_request()
        .expect("the walk asks for a rank");
    let PickerRequest::Rank { rows, .. } = &rank else {
        panic!("the walk asks the worker for a rank: {rank:?}");
    };
    assert!(
        *rows < FILES,
        "the list asks for two screens, not {rows} rows"
    );
    let _ = session.apply_picker_result(rank.run(&CancellationToken::new()));
    drain(&mut session);
    assert!(
        query_row(&session).ends_with(&format!("{FILES} / {FILES}")),
        "the counter counts every file of the walk: {}",
        query_row(&session)
    );

    // Each step asks the worker for the rows below the selection, so the
    // selection reaches the last file.
    let mut seen = std::collections::BTreeSet::new();
    seen.insert(selected_name(&session));
    for _ in 1..FILES {
        press_ctrl(&mut session, 'j');
        drain(&mut session);
        seen.insert(selected_name(&session));
    }
    assert_eq!(seen.len(), FILES, "the selection reached every file");

    // The worker ranks every file, also the ones that the list never held.
    type_keys(&mut session, "row199");
    drain(&mut session);
    assert_eq!(selected_name(&session), "row199.rs");
    assert!(
        query_row(&session).ends_with(&format!("1 / {FILES}")),
        "the counter counts the matched files: {}",
        query_row(&session)
    );
}
