//! Tests for the pointer input of the session.

use std::time::Duration;

use kvim_input::{BindingScope, Mode, PromptKind};
use kvim_path::WorktreeRelativePath;
use kvim_terminal::{Key, KeyCode, PasteText, PointerButton, PointerWheelDirection, TerminalEvent};
use kvim_workspace::{
    Candidate, DirectoryIdentity, DirectoryListing, LinkKind, PickerKind, TreeEntry, Truncation,
    WorkspaceResult,
};

use crate::buffer_view::{WINBAR_ROWS, gutter_cells};
use crate::completion::LineCompletion;
use crate::language::Float;
use crate::picker::{PickerState, picker_areas};
use crate::session::test_root;
use crate::tree::TREE_TITLE_ROWS;

use super::*;
use crate::session::test_support::*;

#[test]
fn buffer_drag_selects_forward_and_reverse_and_release_keeps_visual_mode() {
    let mut session = with_text(&["alpha beta"]);
    let area = session
        .windows
        .layout()
        .area(session.windows.focused_window())
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);

    let _ = session.handle_event(click(x.saturating_add(1), y), NOW);
    assert_eq!(
        session.handle_event(drag(x.saturating_add(4), y), NOW),
        Redraw::Needed
    );
    assert_eq!(session.mode(), Mode::Visual);
    assert_eq!(character_selection(&session), (1, 5));
    assert_eq!(
        session.handle_event(release(x.saturating_add(4), y), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.mode(), Mode::Visual);
    assert_eq!(character_selection(&session), (1, 5));

    press_code(&mut session, KeyCode::Esc);
    let _ = session.handle_event(click(x.saturating_add(4), y), NOW);
    let _ = session.handle_event(drag(x.saturating_add(1), y), NOW);
    assert_eq!(character_selection(&session), (1, 5));
}

#[test]
fn plain_buffer_click_cancels_visual_and_a_later_drag_starts_a_fresh_selection() {
    let mut session = with_text(&["alpha beta"]);
    let area = session
        .windows
        .layout()
        .area(session.windows.focused_window())
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);

    let _ = session.handle_event(click(x, y), NOW);
    let _ = session.handle_event(drag(x.saturating_add(3), y), NOW);
    assert_eq!(session.mode(), Mode::Visual);

    let _ = session.handle_event(click(x.saturating_add(5), y), NOW);
    assert_eq!(session.mode(), Mode::Normal);
    assert!(selection(&session).is_none());

    let _ = session.handle_event(drag(x.saturating_add(7), y), NOW);
    assert_eq!(session.mode(), Mode::Visual);
    assert_eq!(character_selection(&session), (5, 8));
}

#[test]
fn escape_and_control_c_exit_visual_immediately_after_pointer_drag() {
    for cancel in [Key::plain(KeyCode::Esc), Key::ctrl(KeyCode::Char('c'))] {
        let mut session = with_text(&["alpha beta"]);
        let area = session
            .windows
            .layout()
            .area(session.windows.focused_window())
            .expect("the window is visible");
        let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
        let x = area.x.saturating_add(gutter);
        let y = area.y.saturating_add(WINBAR_ROWS);

        let _ = session.handle_event(click(x, y), NOW);
        let _ = session.handle_event(drag(x.saturating_add(3), y), NOW);
        let _ = session.handle_event(release(x.saturating_add(3), y), NOW);
        assert_eq!(session.mode(), Mode::Visual);
        assert_eq!(
            session.input_context().scope,
            BindingScope::Mode(Mode::Visual)
        );

        let _ = session.handle_event(TerminalEvent::Key(cancel), NOW);
        assert_eq!(session.mode(), Mode::Normal);
        assert!(selection(&session).is_none());
    }
}

#[test]
fn buffer_drag_maps_both_wide_glyph_cells_and_clamps_outside_text() {
    let mut session = with_text(&["a界z"]);
    let area = session
        .windows
        .layout()
        .area(session.windows.focused_window())
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);

    let _ = session.handle_event(click(x, y), NOW);
    let _ = session.handle_event(drag(x.saturating_add(1), y), NOW);
    assert_eq!(session.cursor().column().get(), 1);
    let _ = session.handle_event(drag(x.saturating_add(2), y), NOW);
    assert_eq!(session.cursor().column().get(), 1);
    let _ = session.handle_event(drag(u16::MAX, y), NOW);
    assert_eq!(session.cursor().column().get(), 2);
}

#[test]
fn edge_drag_scrolls_once_by_the_configured_bound() {
    let mut session = with_text(&(0..40).map(|_| "line").collect::<Vec<_>>());
    let window = session.windows.focused_window();
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);

    let before = first_line(&session, window);
    assert_eq!(
        session.handle_event(drag(x, area.bottom()), NOW),
        Redraw::Needed
    );
    assert_eq!(
        first_line(&session, window).saturating_sub(before),
        usize::from(session.env.settings.mouse.scroll_rows)
    );
}

#[test]
fn a_wheel_scrolls_during_a_buffer_drag_and_keeps_the_selection_updating() {
    let mut session = with_text(&(0..40).map(|_| "line").collect::<Vec<_>>());
    let window = session.windows.focused_window();
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);

    let before = first_line(&session, window);
    let _ = session.handle_event(wheel(x, y, PointerWheelDirection::Down), NOW);
    assert!(first_line(&session, window) > before, "the wheel scrolls");

    let _ = session.handle_event(drag(x, y.saturating_add(2)), NOW);
    assert_eq!(session.mode(), Mode::Visual);
    assert!(selection(&session).is_some());
    assert!(
        session.cursor().line().get() > 0,
        "the drag after the wheel moved the cursor"
    );
}

#[test]
fn buffer_drag_updates_only_its_captured_split() {
    let (mut session, left, right) = split_session(20);
    let right_before = session
        .windows
        .state(right)
        .expect("the right split has state");
    let area = session
        .windows
        .layout()
        .area(left)
        .expect("the left split is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);
    let _ = session.handle_event(drag(x, y.saturating_add(3)), NOW);

    assert_eq!(session.windows.state(right), Some(right_before));
    assert_eq!(cursor_line(&session, left), 3);
}

#[test]
fn drag_capture_cancels_on_non_pointer_input_resize_and_overlay_change() {
    let cancellation_events = [
        TerminalEvent::Key(Key::plain(KeyCode::Char('j'))),
        TerminalEvent::Paste(PasteText::new("x").expect("the paste is bounded")),
        TerminalEvent::Unsupported,
        TerminalEvent::Resize {
            columns: 61,
            rows: 20,
        },
    ];
    for event in cancellation_events {
        let mut session = with_text(&["alpha", "beta"]);
        let area = session
            .windows
            .layout()
            .area(session.windows.focused_window())
            .expect("the window is visible");
        let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
        let x = area.x.saturating_add(gutter);
        let y = area.y.saturating_add(WINBAR_ROWS);
        let _ = session.handle_event(click(x, y), NOW);
        let _ = session.handle_event(event, NOW);
        let before = session.cursor();
        let _ = session.handle_event(drag(x, y.saturating_add(1)), NOW);
        assert_eq!(session.cursor(), before);
    }

    let mut session = with_text(&["alpha", "beta"]);
    let area = session
        .windows
        .layout()
        .area(session.windows.focused_window())
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);
    session.picker.open = Some(PickerState::open(
        PickerKind::Buffers,
        test_root(workspace_root()),
        Vec::new(),
    ));
    let before = session.cursor();
    let _ = session.handle_event(drag(x, y.saturating_add(1)), NOW);
    assert_eq!(session.cursor(), before);

    let mut session = with_text(&["alpha", "beta"]);
    let area = session
        .windows
        .layout()
        .area(session.windows.focused_window())
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);
    let _ = session.open_prompt(PromptKind::CommandLine);
    let completion = LineCompletion::open(
        "",
        vec!["first".to_owned(), "second".to_owned()],
        64,
        crate::completion::CompletionCycle::Next,
    )
    .expect("the fixture opens a completion");
    session.prompt.line.as_mut().unwrap().completion = Some(completion);
    session.reconcile_completion();
    let before = session.cursor();
    assert_eq!(
        session.handle_event(drag(x, y.saturating_add(1)), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.cursor(), before);
}

#[test]
fn drag_capture_cancels_when_its_window_is_lost() {
    let (mut session, left, _) = split_session(20);
    let area = session
        .windows
        .layout()
        .area(left)
        .expect("the left split is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);
    assert!(matches!(
        session.windows.close_focused(),
        kvim_ui::CloseOutcome::Closed(_)
    ));
    let before = session.cursor();

    assert_eq!(
        session.handle_event(drag(x, y.saturating_add(1)), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.cursor(), before);
}

#[test]
fn drag_without_press_and_release_without_press_are_inert() {
    let mut session = with_text(&["alpha", "beta"]);
    let before = session.cursor();
    assert_eq!(session.handle_event(drag(10, 3), NOW), Redraw::Skipped);
    assert_eq!(session.handle_event(release(10, 3), NOW), Redraw::Skipped);
    assert_eq!(session.cursor(), before);
    assert_eq!(session.mode(), Mode::Normal);
}

#[test]
fn a_border_drag_moves_the_edge_and_keeps_the_focus_and_the_cursor() {
    let (mut session, left, right) = split_session(20);
    let focused = session.windows.focused_region();
    let cursor = session.cursor();
    let border = vertical_border(&session);
    let column = border.area().x;
    let row = border.area().y + 5;

    // The press holds the border, so it selects nothing and focuses nothing.
    assert_eq!(
        session.handle_event(click(column, row), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.windows.focused_region(), focused);
    assert_eq!(session.cursor(), cursor);

    // The border follows the pointer, and the panes across it give up the
    // cells.
    assert_eq!(
        session.handle_event(drag(column + 6, row), NOW),
        Redraw::Needed
    );
    let left_width = session
        .windows
        .layout()
        .area(left)
        .expect("the split is visible")
        .width;
    let right_width = session
        .windows
        .layout()
        .area(right)
        .expect("the split is visible")
        .width;
    assert_eq!(left_width, 46);
    assert_eq!(right_width, 34);
    assert_eq!(session.windows.focused_region(), focused);
    assert_eq!(session.cursor(), cursor);
    assert_eq!(
        session.mode(),
        Mode::Normal,
        "a border drag starts no selection"
    );

    // The border keeps following the pointer back, without a drift.
    assert_eq!(session.handle_event(drag(column, row), NOW), Redraw::Needed);
    assert_eq!(
        session
            .windows
            .layout()
            .area(left)
            .expect("the split is visible")
            .width,
        40
    );
}

#[test]
fn a_border_drag_ends_at_the_release_and_a_later_drag_is_inert() {
    let (mut session, left, _right) = split_session(20);
    let border = vertical_border(&session);
    let column = border.area().x;
    let row = border.area().y + 5;

    session.handle_event(click(column, row), NOW);
    session.handle_event(drag(column + 4, row), NOW);
    assert_eq!(
        session.handle_event(release(column + 4, row), NOW),
        Redraw::Skipped
    );
    let width = session
        .windows
        .layout()
        .area(left)
        .expect("the split is visible")
        .width;

    assert_eq!(
        session.handle_event(drag(column + 12, row), NOW),
        Redraw::Skipped
    );
    assert_eq!(
        session
            .windows
            .layout()
            .area(left)
            .expect("the split is visible")
            .width,
        width,
        "a drag without a press moves no border"
    );
}

#[test]
fn a_key_and_a_terminal_resize_each_cancel_a_border_drag() {
    for cancel in [
        TerminalEvent::Key(Key::plain(KeyCode::Esc)),
        TerminalEvent::Resize {
            columns: 80,
            rows: 24,
        },
    ] {
        let (mut session, left, _right) = split_session(20);
        let border = vertical_border(&session);
        let column = border.area().x;
        let row = border.area().y + 5;
        session.handle_event(click(column, row), NOW);
        session.handle_event(cancel.clone(), NOW);
        let width = session
            .windows
            .layout()
            .area(left)
            .expect("the split is visible")
            .width;

        assert_eq!(
            session.handle_event(drag(column + 8, row), NOW),
            Redraw::Skipped
        );
        assert_eq!(
            session
                .windows
                .layout()
                .area(left)
                .expect("the split is visible")
                .width,
            width,
            "the cancelled capture moves no border"
        );
    }
}

#[test]
fn a_drag_on_the_sidebar_border_resizes_the_sidebar() {
    let mut session = sidebar_session(&["alpha.rs", "beta.rs"]);
    let sidebar = session.sidebar.region.expect("the sidebar is visible");
    let before = session
        .windows
        .layout()
        .area(sidebar)
        .expect("the sidebar is visible");
    let selected = session.sidebar.tree.selected_entry_name();
    // The border is the last column of the pane left of the sidebar.
    let column = before.x - 1;
    let row = before.y + 2;

    session.handle_event(click(column, row), NOW);
    assert_eq!(
        session.handle_event(drag(column - 5, row), NOW),
        Redraw::Needed
    );
    let after = session
        .windows
        .layout()
        .area(sidebar)
        .expect("the sidebar is visible");
    assert_eq!(after.width, before.width + 5);
    assert_eq!(after.x, before.x - 5);
    assert_eq!(
        session.sidebar.tree.selected_entry_name(),
        selected,
        "a border drag selects no entry"
    );
}

#[test]
fn a_press_on_a_border_intersection_follows_the_first_movement() {
    // The left pane holds a horizontal split, so its border row crosses the
    // vertical border column of the outer split.
    let (mut session, left, right) = split_session(20);
    press_ctrl(&mut session, 'h');
    assert_eq!(session.windows.focused_window(), left);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let lower = session.windows.focused_window();

    let vertical = vertical_border(&session);
    let horizontal = *session
        .windows
        .layout()
        .borders()
        .iter()
        .find(|placement| placement.orientation() == kvim_ui::Orientation::Horizontal)
        .expect("the second split publishes one horizontal border");
    let column = vertical.area().x;
    let row = horizontal.area().y;
    assert!(
        kvim_ui::contains_cell(horizontal.area(), kvim_ui::Cell::new(column, row)),
        "the two borders cross at one cell"
    );

    // A movement along the columns names the vertical border, so the row edge
    // of the lower pane stays where it is.
    let lower_height = session
        .windows
        .layout()
        .area(lower)
        .expect("the split is visible")
        .height;
    session.handle_event(click(column, row), NOW);
    assert_eq!(
        session.handle_event(drag(column + 5, row + 1), NOW),
        Redraw::Needed
    );
    assert_eq!(
        session
            .windows
            .layout()
            .area(right)
            .expect("the split is visible")
            .width,
        35
    );
    assert_eq!(
        session
            .windows
            .layout()
            .area(lower)
            .expect("the split is visible")
            .height,
        lower_height,
        "the movement chose the vertical border alone"
    );
}

#[test]
fn left_click_focuses_only_the_target_split_and_places_its_cursor() {
    let (mut session, left, right) = split_session(20);
    let area = session
        .windows
        .layout()
        .area(left)
        .expect("the split is visible");
    let row = area.y.saturating_add(WINBAR_ROWS).saturating_add(3);
    assert_eq!(
        session.handle_event(click(area.x, row), NOW),
        Redraw::Needed
    );
    assert_eq!(session.windows.focused_window(), left);
    assert_eq!(cursor_line(&session, left), 3);
    assert_eq!(cursor_line(&session, right), 0);
}

#[test]
fn buffer_click_maps_gutter_tabs_wide_glyphs_horizontal_offset_and_line_end() {
    let mut session = with_text(&[
        "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
        "\t界x",
    ]);
    let window = session.windows.focused_window();
    type_keys(&mut session, "55l");
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    assert!(
        session.windows.state(window).unwrap().left_column() > 0,
        "the long first line establishes a horizontal viewport offset"
    );
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let text_x = area.x.saturating_add(gutter);
    let first_row = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(text_x, first_row), NOW);
    assert!(session.cursor().column().get() > 0);

    let row = first_row.saturating_add(1);
    let _ = session.handle_event(click(area.x, row), NOW);

    for (column, expected) in [
        (area.x, 0),
        (text_x.saturating_add(2), 0),
        (text_x.saturating_add(4), 1),
        (text_x.saturating_add(5), 1),
        (text_x.saturating_add(20), 2),
    ] {
        let _ = session.handle_event(click(column, row), NOW);
        assert_eq!(session.cursor().column().get(), expected, "cell {column}");
    }
}

#[test]
fn sidebar_click_selects_once_and_activates_the_same_row_twice() {
    let mut session = session(80, 10);
    let root = workspace_root();
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: root.clone(),
        outcome: Ok(DirectoryListing {
            path: root,
            identity: DirectoryIdentity::Root,
            entries: vec![TreeEntry {
                name: "clicked.rs".to_owned(),
                kind: kvim_workspace::EntryKind::File,
                link: LinkKind::Direct,
            }],
            truncation: Truncation::Complete,
        }),
    });
    press_ctrl(&mut session, 'e');
    press_ctrl(&mut session, 'h');
    let sidebar = session.sidebar.region.expect("the sidebar is visible");
    let area = session
        .windows
        .layout()
        .area(sidebar)
        .expect("the sidebar is visible");
    let event = click(area.x, area.y.saturating_add(TREE_TITLE_ROWS));

    assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
    assert_eq!(
        session.handle_event(release_for(&event), Duration::from_millis(50)),
        Redraw::Skipped
    );
    let TerminalEvent::Pointer(pointer) = &event else {
        panic!("the sidebar click is one pointer event");
    };
    let _ = session.handle_event(
        motion(pointer.position().column(), pointer.position().row()),
        Duration::from_millis(75),
    );
    assert_eq!(session.windows.focused_region(), sidebar);
    assert_eq!(
        session.sidebar.tree.selected_entry_name().as_deref(),
        Some("clicked.rs")
    );
    assert!(
        session.take_file_request().is_none(),
        "one click does not activate"
    );

    assert_eq!(
        session.handle_event(event.clone(), Duration::from_millis(100)),
        Redraw::Needed
    );
    let _ = session.handle_event(release_for(&event), Duration::from_millis(150));
    assert_ne!(session.windows.focused_region(), sidebar);
    assert!(
        session.take_file_request().is_some(),
        "the second click opens the file"
    );
}

#[test]
fn sidebar_double_click_toggles_a_directory_and_ignores_its_stale_read() {
    let mut session = session(80, 10);
    let root = workspace_root();
    let directory = root.join("docs");
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: root.clone(),
        outcome: Ok(DirectoryListing {
            path: root,
            identity: DirectoryIdentity::Root,
            entries: vec![TreeEntry {
                name: "docs".to_owned(),
                kind: kvim_workspace::EntryKind::Directory,
                link: LinkKind::Direct,
            }],
            truncation: Truncation::Complete,
        }),
    });
    press_ctrl(&mut session, 'e');
    press_ctrl(&mut session, 'h');
    let event = sidebar_first_entry_click(&session);

    let _ = session.handle_event(event.clone(), NOW);
    let _ = session.handle_event(release_for(&event), Duration::from_millis(50));
    let _ = session.handle_event(event.clone(), Duration::from_millis(100));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(150));
    assert!(matches!(
        session
            .sidebar
            .tree
            .tree()
            .selected_row()
            .and_then(|row| row.kind()),
        Some(kvim_workspace::EntryKind::Directory)
    ));
    assert!(session.take_workspace_request().is_some());

    let _ = session.handle_event(event.clone(), Duration::from_millis(200));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(250));
    let _ = session.handle_event(event.clone(), Duration::from_millis(300));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(350));
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: directory.clone(),
        outcome: Ok(DirectoryListing {
            path: directory.clone(),
            identity: DirectoryIdentity::Relative(
                WorktreeRelativePath::new("docs").expect("the fixture path is valid"),
            ),
            entries: vec![TreeEntry {
                name: "guide.md".to_owned(),
                kind: kvim_workspace::EntryKind::File,
                link: LinkKind::Direct,
            }],
            truncation: Truncation::Complete,
        }),
    });

    assert_eq!(session.sidebar.tree.tree().rows().len(), 1);
    assert!(
        session.take_workspace_request().is_none(),
        "collapsing a pending directory queues no duplicate read"
    );

    let event = sidebar_first_entry_click(&session);
    let _ = session.handle_event(event.clone(), Duration::from_millis(400));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(450));
    let _ = session.handle_event(event.clone(), Duration::from_millis(500));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(550));
    assert!(session.take_workspace_request().is_some());
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: directory.clone(),
        outcome: Ok(DirectoryListing {
            path: directory,
            identity: DirectoryIdentity::Relative(
                WorktreeRelativePath::new("docs").expect("the fixture path is valid"),
            ),
            entries: vec![TreeEntry {
                name: "guide.md".to_owned(),
                kind: kvim_workspace::EntryKind::File,
                link: LinkKind::Direct,
            }],
            truncation: Truncation::Complete,
        }),
    });
    assert_eq!(session.sidebar.tree.tree().rows().len(), 2);

    let _ = session.handle_event(event.clone(), Duration::from_millis(600));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(650));
    let _ = session.handle_event(event.clone(), Duration::from_millis(700));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(750));
    assert_eq!(session.sidebar.tree.tree().rows().len(), 1);
}

#[test]
fn sidebar_double_click_requires_consecutive_left_clicks() {
    for intervening in [
        TerminalEvent::Key(Key::plain(KeyCode::Char('j'))),
        wheel(0, 0, PointerWheelDirection::Down),
        drag(0, 0),
    ] {
        let mut session = sidebar_session(&["clicked.rs"]);
        let event = sidebar_first_entry_click(&session);

        assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
        let _ = session.handle_event(release_for(&event), Duration::from_millis(25));
        let _ = session.handle_event(intervening, Duration::from_millis(50));
        assert_eq!(
            session.handle_event(event, Duration::from_millis(100)),
            Redraw::Needed
        );
        assert!(
            session.take_file_request().is_none(),
            "an intervening input cancels the pending sidebar click"
        );
    }
}

#[test]
fn sidebar_release_over_a_different_cell_cancels_activation() {
    let mut session = sidebar_session(&["clicked.rs"]);
    let event = sidebar_first_entry_click(&session);
    let TerminalEvent::Pointer(pointer) = &event else {
        panic!("the sidebar click is one pointer event");
    };

    assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
    let _ = session.handle_event(
        release(
            pointer.position().column().saturating_add(1),
            pointer.position().row(),
        ),
        Duration::from_millis(50),
    );
    assert_eq!(
        session.handle_event(event, Duration::from_millis(100)),
        Redraw::Needed
    );
    assert!(session.take_file_request().is_none());
}

#[test]
fn sidebar_double_click_requires_a_release_between_presses() {
    let mut session = sidebar_session(&["clicked.rs"]);
    let event = sidebar_first_entry_click(&session);

    assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
    assert_eq!(
        session.handle_event(event, Duration::from_millis(100)),
        Redraw::Needed
    );
    assert!(
        session.take_file_request().is_none(),
        "two press reports are not one physical double-click"
    );
}

#[test]
fn sidebar_double_click_requires_the_same_stable_entry() {
    let mut session = sidebar_session(&["alpha.rs", "beta.rs"]);
    let event = sidebar_first_entry_click(&session);
    assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
    let _ = session.handle_event(release_for(&event), Duration::from_millis(50));

    let root = workspace_root();
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: root.clone(),
        outcome: Ok(DirectoryListing {
            path: root,
            identity: DirectoryIdentity::Root,
            entries: vec![TreeEntry {
                name: "beta.rs".to_owned(),
                kind: kvim_workspace::EntryKind::File,
                link: LinkKind::Direct,
            }],
            truncation: Truncation::Complete,
        }),
    });

    assert_eq!(
        session.handle_event(event, Duration::from_millis(100)),
        Redraw::Needed
    );
    assert_eq!(
        session.sidebar.tree.selected_entry_name().as_deref(),
        Some("beta.rs")
    );
    assert!(
        session.take_file_request().is_none(),
        "a changed entry at the rendered row cannot activate the first entry"
    );
}

#[test]
fn sidebar_click_after_the_interval_selects_without_activation() {
    let mut session = sidebar_session(&["clicked.rs"]);
    let event = sidebar_first_entry_click(&session);
    assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
    let _ = session.handle_event(release_for(&event), Duration::from_millis(1));
    let after_interval =
        session.env.settings.mouse.double_click_interval + Duration::from_millis(1);

    assert_eq!(session.handle_event(event, after_interval), Redraw::Needed);
    assert!(session.take_file_request().is_none());
    assert_eq!(
        session.sidebar.tree.selected_entry_name().as_deref(),
        Some("clicked.rs")
    );
}

#[test]
fn buffer_click_maps_the_visible_row_through_the_scrolled_viewport() {
    let text = (0..40)
        .map(|index| format!("line-{index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut session = session(80, 10);
    press(&mut session, 'i');
    let _ = session.handle_event(
        TerminalEvent::Paste(PasteText::new(&text).expect("the fixture text is bounded")),
        NOW,
    );
    press_code(&mut session, KeyCode::Esc);
    let window = session.windows.focused_window();
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    let text_row = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(wheel(area.x, text_row, PointerWheelDirection::Down), NOW);
    let first = first_line(&session, window);
    assert!(
        first > 0,
        "the wheel establishes a vertically scrolled viewport"
    );

    assert_eq!(
        session.handle_event(click(area.x, text_row), Duration::from_millis(1)),
        Redraw::Needed
    );
    assert_eq!(session.cursor().line().get(), first);
}

#[test]
fn completion_click_selects_its_row_and_does_not_reach_the_buffer() {
    let mut session = with_text(&["alpha", "beta", "gamma"]);
    press(&mut session, ':');
    let completion = LineCompletion::open(
        "",
        vec!["first".to_owned(), "second".to_owned()],
        64,
        crate::completion::CompletionCycle::Next,
    )
    .expect("the fixture opens a completion");
    session.prompt.line.as_mut().unwrap().completion = Some(completion);
    session.reconcile_completion();
    let before = session.cursor();
    let layout = session
        .completion_layout()
        .expect("the completion is visible");

    assert_eq!(
        session.handle_event(click(layout.area.x, layout.area.y.saturating_add(1)), NOW),
        Redraw::Needed
    );
    assert_eq!(prompt_text(&session), "second");
    assert_eq!(session.cursor(), before);
}

#[test]
fn completion_click_on_the_overflow_note_is_ignored() {
    let mut session = session(80, 10);
    press(&mut session, ':');
    let completion = LineCompletion::open(
        "",
        (0..12)
            .map(|index| format!("candidate-{index:02}"))
            .collect(),
        64,
        crate::completion::CompletionCycle::Next,
    )
    .expect("the fixture opens a completion");
    session.prompt.line.as_mut().unwrap().completion = Some(completion);
    session.reconcile_completion();
    let layout = session
        .completion_layout()
        .expect("the completion is visible");
    assert!(layout.hidden, "the final row is the overflow note");
    let selected = session
        .prompt
        .line
        .as_ref()
        .unwrap()
        .completion
        .as_ref()
        .unwrap()
        .selected_row();
    let text = prompt_text(&session);

    assert_eq!(
        session.handle_event(click(layout.area.x, layout.area.bottom() - 1), NOW),
        Redraw::Skipped
    );
    assert_eq!(
        session
            .prompt
            .line
            .as_ref()
            .unwrap()
            .completion
            .as_ref()
            .unwrap()
            .selected_row(),
        selected
    );
    assert_eq!(prompt_text(&session), text);
}

#[test]
fn picker_click_on_an_empty_result_row_is_ignored() {
    let mut session = with_text(&["alpha", "beta"]);
    let root = test_root(workspace_root());
    let candidates = (0..2)
        .map(|index| {
            Candidate::file(
                &root,
                WorktreeRelativePath::new(format!("file-{index}.rs")).unwrap(),
            )
        })
        .collect();
    session.picker.open = Some(PickerState::open(PickerKind::Buffers, root, candidates));
    let _ = session.open_prompt(PromptKind::Picker);
    session.reconcile_picker();
    let area = picker_areas(session.env.area).results;
    let selected = session
        .picker
        .open
        .as_ref()
        .unwrap()
        .picker()
        .selected_row();

    assert_eq!(
        session.handle_event(click(area.x, area.y.saturating_add(3)), NOW),
        Redraw::Skipped
    );
    assert_eq!(
        session
            .picker
            .open
            .as_ref()
            .unwrap()
            .picker()
            .selected_row(),
        selected
    );
}

#[test]
fn picker_click_selects_the_clicked_result_without_reaching_the_buffer() {
    let mut session = with_text(&["alpha", "beta"]);
    let root = test_root(workspace_root());
    let candidates = (0..4)
        .map(|index| {
            Candidate::file(
                &root,
                WorktreeRelativePath::new(format!("file-{index}.rs"))
                    .expect("the fixture path is valid"),
            )
        })
        .collect();
    session.picker.open = Some(PickerState::open(PickerKind::Buffers, root, candidates));
    let _ = session.open_prompt(PromptKind::Picker);
    session.reconcile_picker();
    let before = session.cursor();
    let area = picker_areas(session.env.area).results;

    assert_eq!(
        session.handle_event(click(area.x, area.y.saturating_add(2)), NOW),
        Redraw::Needed
    );
    assert_eq!(
        session
            .picker
            .open
            .as_ref()
            .and_then(|picker| picker.picker().selected_row()),
        Some(2)
    );
    assert_eq!(session.cursor(), before);
}

#[test]
fn decorative_float_passes_click_through_to_the_buffer() {
    let mut session = with_text(&["alpha", "beta", "gamma"]);
    session
        .language_wait
        .show_float(Float::text("note", "decoration"));
    assert_eq!(session.handle_event(click(10, 4), NOW), Redraw::Needed);
    assert_eq!(
        session.cursor().line().get(),
        3.min(session.buffer().line_count() - 1)
    );
    assert!(
        session.language_wait.float().is_some(),
        "pointer input keeps decoration open"
    );
}

#[test]
fn chrome_and_unsupported_pointer_buttons_do_nothing() {
    let mut session = with_text(&["alpha"]);
    let before = session.cursor();
    assert_eq!(
        session.handle_event(click(1, session.env.area.bottom().saturating_sub(1)), NOW),
        Redraw::Skipped
    );
    assert_eq!(
        session.handle_event(pointer_button(10, 3, PointerButton::Right), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.cursor(), before);
}

#[test]
fn wheel_scrolls_the_hovered_buffer_without_resolving_pending_keys() {
    let mut session = session(80, 12);
    press(&mut session, 'i');
    let text = "line\n".repeat(100);
    session.handle_event(
        TerminalEvent::Paste(PasteText::new(&text).expect("the test paste is bounded")),
        NOW,
    );
    press_code(&mut session, KeyCode::Esc);
    press(&mut session, 'g');
    press(&mut session, 'g');
    press(&mut session, 'g');
    let pending = session.resolver.which_key(NOW);
    let wheel = wheel(10, 2, PointerWheelDirection::Down);
    assert_eq!(session.handle_event(wheel, NOW), Redraw::Needed);
    assert_eq!(session.resolver.which_key(NOW), pending);
    let window = session.windows.focused_window();
    assert_eq!(
        session
            .windows
            .viewport(window)
            .map(|view| view.first_line()),
        Some(3)
    );
}

#[test]
fn wheel_over_file_sidebar_scrolls_without_focus_or_selection_change() {
    let mut session = session(80, 10);
    let root = workspace_root();
    let entries = (0..20)
        .map(|index| TreeEntry {
            name: format!("file-{index:02}.rs"),
            kind: kvim_workspace::EntryKind::File,
            link: LinkKind::Direct,
        })
        .collect();
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: root.clone(),
        outcome: Ok(DirectoryListing {
            path: root,
            identity: DirectoryIdentity::Root,
            entries,
            truncation: Truncation::Complete,
        }),
    });
    press_ctrl(&mut session, 'e');
    let focused = session.windows.focused_region();
    let selected = session.sidebar.tree.selected_entry_name();
    let before = session.sidebar.tree.view().first_line();
    let frame_before = draw(&session);
    let area = session
        .sidebar
        .region
        .and_then(|id| session.windows.layout().area(id))
        .expect("the file sidebar is visible");

    assert_eq!(
        session.handle_event(
            wheel(
                area.x,
                area.y.saturating_add(1),
                PointerWheelDirection::Down
            ),
            NOW,
        ),
        Redraw::Needed
    );
    assert_eq!(session.windows.focused_region(), focused);
    assert_eq!(session.sidebar.tree.selected_entry_name(), selected);
    assert!(session.sidebar.tree.view().first_line() > before);
    let frame_after = draw(&session);
    assert_ne!(
        frame_after, frame_before,
        "the first frame after the wheel must show the new sidebar window"
    );
}

#[test]
fn sidebar_wheel_stays_at_bottom_through_time_only_frames_then_selection_reconciles() {
    let names: Vec<String> = (0..32).map(|index| format!("file-{index:02}.rs")).collect();
    let entry_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut session = sidebar_session(&entry_refs);
    session
        .language_wait
        .show_float(Float::text("note", "decorative overlay"));
    let area = session
        .sidebar
        .region
        .and_then(|id| session.windows.layout().area(id))
        .expect("the file sidebar is visible");
    let height = u32::from(area.height.saturating_sub(TREE_TITLE_ROWS));
    let expected_bottom = session
        .sidebar
        .tree
        .view()
        .total_lines()
        .saturating_sub(height);

    for _ in 0..32 {
        let _ = session.handle_event(
            wheel(
                area.x,
                area.y.saturating_add(TREE_TITLE_ROWS),
                PointerWheelDirection::Down,
            ),
            NOW,
        );
    }
    assert_eq!(session.sidebar.tree.view().first_line(), expected_bottom);

    for frame in 1..=4 {
        let first_line = session.sidebar.tree.view().first_line();
        let _ = session.tick(Duration::from_millis(frame));
        assert_eq!(
            session.sidebar.tree.view().first_line(),
            first_line,
            "an unrelated animated frame must not reclaim the directly scrolled viewport"
        );
    }

    session
        .sidebar
        .tree
        .move_selection(crate::tree::TreeMotion::Down(1));
    let _ = session.tick(Duration::from_millis(5));
    let first_line = session.sidebar.tree.view().first_line();
    let selected = session
        .sidebar
        .tree
        .view()
        .selected_index()
        .expect("the tree selects a row");
    assert!(selected >= usize::try_from(first_line).expect("viewport lines fit usize"));
    assert!(
        selected
            < usize::try_from(first_line.saturating_add(height)).expect("viewport lines fit usize"),
        "keyboard selection returns ownership to the scroll-margin reconciliation"
    );
}

#[test]
fn wheel_inside_picker_results_scrolls_without_changing_selection() {
    let mut session = session(80, 10);
    let root = test_root(workspace_root());
    let candidates = (0..20)
        .map(|index| {
            Candidate::file(
                &root,
                WorktreeRelativePath::new(format!("file-{index:02}.rs"))
                    .expect("the fixture path is valid"),
            )
        })
        .collect();
    session.picker.open = Some(PickerState::open(PickerKind::Buffers, root, candidates));
    let _ = session.open_prompt(PromptKind::Picker);
    session.reconcile_picker();
    let selected = session
        .picker
        .open
        .as_ref()
        .and_then(|picker| picker.picker().selected_row());
    let prompt = prompt_text(&session);
    let area = picker_areas(session.env.area).results;

    assert_eq!(
        session.handle_event(wheel(area.x, area.y, PointerWheelDirection::Down), NOW),
        Redraw::Needed
    );
    let picker = session.picker.open.as_ref().expect("the picker stays open");
    assert_eq!(picker.picker().selected_row(), selected);
    assert_eq!(prompt_text(&session), prompt);
    assert!(picker.first_row() > 0);
}

#[test]
fn wheel_inside_completion_scrolls_without_changing_candidate_or_prompt() {
    let mut session = session(80, 12);
    press(&mut session, ':');
    let candidates = (0..12)
        .map(|index| format!("candidate-{index:02}"))
        .collect();
    let completion =
        LineCompletion::open("", candidates, 64, crate::completion::CompletionCycle::Next)
            .expect("the fixture opens a completion");
    let prompt = session
        .prompt
        .line
        .as_mut()
        .expect("the command line is open");
    let _ = prompt.line.write(completion.selected().to_owned());
    prompt.completion = Some(completion);
    session.reconcile_completion();
    let selected = session
        .prompt
        .line
        .as_ref()
        .unwrap()
        .completion
        .as_ref()
        .unwrap()
        .selected_row();
    let text = prompt_text(&session);
    let layout = session
        .completion_layout()
        .expect("the completion is visible");

    assert_eq!(
        session.handle_event(
            wheel(layout.area.x, layout.area.y, PointerWheelDirection::Down),
            NOW
        ),
        Redraw::Needed
    );
    let prompt = session.prompt.line.as_ref().expect("the prompt stays open");
    assert_eq!(prompt.completion.as_ref().unwrap().selected_row(), selected);
    assert_eq!(prompt.line.text(), text);
    assert!(prompt.completion_viewport.first_line() > 0);

    press_code(&mut session, KeyCode::Tab);
    let prompt = session.prompt.line.as_ref().expect("the prompt stays open");
    let selected = prompt.completion.as_ref().unwrap().selected_row();
    let first = usize::try_from(prompt.completion_viewport.first_line()).unwrap();
    assert!(
        first <= selected
            && selected
                < first.saturating_add(usize::from(prompt.completion_viewport.height_rows())),
        "keyboard cycling reconciles the selection into the candidate viewport"
    );
}

#[test]
fn completion_overlay_intercepts_wheel_before_the_buffer() {
    let mut session = with_text(&(0..40).map(|_| "line").collect::<Vec<_>>());
    type_keys(&mut session, "gg");
    press(&mut session, ':');
    let candidates = (0..12)
        .map(|index| format!("candidate-{index:02}"))
        .collect();
    let completion =
        LineCompletion::open("", candidates, 64, crate::completion::CompletionCycle::Next)
            .expect("the fixture opens a completion");
    session.prompt.line.as_mut().unwrap().completion = Some(completion);
    session.reconcile_completion();
    let window = session.windows.focused_window();
    let before = first_line(&session, window);
    let layout = session
        .completion_layout()
        .expect("the completion is visible");

    let _ = session.handle_event(
        wheel(layout.area.x, layout.area.y, PointerWheelDirection::Down),
        NOW,
    );
    assert_eq!(first_line(&session, window), before);
}

#[test]
fn decorative_float_passes_wheel_through_to_the_buffer() {
    let mut session = with_text(&(0..40).map(|_| "line").collect::<Vec<_>>());
    type_keys(&mut session, "gg");
    session
        .language_wait
        .show_float(Float::text("note", "decorative overlay"));
    let window = session.windows.focused_window();
    let before = first_line(&session, window);

    assert_eq!(
        session.handle_event(wheel(10, 3, PointerWheelDirection::Down), NOW),
        Redraw::Needed
    );
    assert!(first_line(&session, window) > before);
    assert!(
        session.language_wait.float().is_some(),
        "pointer input does not close decoration"
    );
}

#[test]
fn the_sidebar_scrollbar_column_scrolls_on_a_wheel_and_selects_on_no_press() {
    let names: Vec<String> = (0..32).map(|index| format!("file-{index:02}.rs")).collect();
    let entry_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut session = sidebar_session(&entry_refs);
    let area = session
        .sidebar
        .region
        .and_then(|id| session.windows.layout().area(id))
        .expect("the file sidebar is visible");
    // The body reserves its last column for the scrollbar.
    let column = area.right().saturating_sub(1);
    let row = area.y.saturating_add(TREE_TITLE_ROWS);
    let selected = session.sidebar.tree.selected_entry_name();

    // A press on the track carries no entry, so it selects and focuses nothing.
    let focused = session.windows.focused_region();
    assert_eq!(
        session.handle_event(click(column, row), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.sidebar.tree.selected_entry_name(), selected);
    assert_eq!(session.windows.focused_region(), focused);

    // A wheel over the same column reaches the sidebar under it.
    let before = session.sidebar.tree.view().first_line();
    assert_eq!(
        session.handle_event(wheel(column, row, PointerWheelDirection::Down), NOW),
        Redraw::Needed
    );
    assert!(session.sidebar.tree.view().first_line() > before);
    assert_eq!(session.sidebar.tree.selected_entry_name(), selected);
}
