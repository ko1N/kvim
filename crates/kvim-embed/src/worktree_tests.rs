use std::fs;
use std::time::Duration;

use kvim_input::KeyCode;
use kvim_keymap::{CellPosition, PointerAction, PointerButton, PointerModifiers};
use kvim_tui::{Theme, ThemeRole};

use crate::{DialogChoice, DialogChoiceId, DialogStyles};

use super::*;

const TEST_STEPS_MAX: usize = 64;

struct TestRoot(PathBuf);

impl TestRoot {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "kvim-embed-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn dialog_request(area: Rect) -> DialogRequest {
    let cancel = DialogChoiceId::new(1);
    DialogRequest::new(
        "Continue?",
        std::iter::empty::<&str>(),
        [
            DialogChoice::new(cancel, "Cancel"),
            DialogChoice::new(DialogChoiceId::new(2), "Continue"),
        ],
        cancel,
        cancel,
        area,
        DialogStyles::default(),
    )
    .unwrap()
}

#[test]
fn host_dialog_lifecycle_owns_context_render_semantics_and_event() {
    let root = TestRoot::new("host-dialog-lifecycle");
    let area = Rect::new(2, 1, 40, 10);
    let mut editor = WorktreeEditor::builder(&root.0, area)
        .binding_mode(WorktreeBindingMode::HostResolved {
            reserved_escape: Key::ctrl(KeyCode::Char(']')),
        })
        .presentation(WorktreePresentation::standalone().which_key(SurfaceOwnership::HostOwned))
        .open()
        .unwrap();
    let before = editor.input_context();
    editor.open_dialog(dialog_request(area)).unwrap();
    let opened = editor.input_context();
    assert_eq!(opened.scope, BindingScope::Confirmation);
    assert_ne!(opened.generation, before.generation);
    assert_eq!(editor.binding_context().unwrap().context(), opened);
    assert_eq!(editor.binding_context().unwrap().overlay_scope(), None);

    let mut cells = Buffer::empty(Rect::new(0, 0, 48, 14));
    editor.render(&mut cells).unwrap();
    assert!(editor.dialog_snapshot().unwrap().placement().is_some());
    assert_eq!(
        editor.literal("leak", Duration::ZERO),
        WorktreeInputOutcome::Applied
    );
    assert_eq!(
        editor.paste(&PasteText::new("leak").unwrap(), Duration::ZERO),
        WorktreeInputOutcome::Applied
    );
    assert_eq!(
        editor.command(Command::InsertBeforeCursor, None, None, Duration::ZERO,),
        Ok(WorktreeInputOutcome::Applied)
    );
    let addressed = WorktreeSemanticDispatch::new(
        editor.instance(),
        opened.generation,
        WorktreeDispatchDecision::Unbound,
    );
    assert_eq!(
        editor.semantic_dispatch(addressed, Duration::ZERO),
        Ok(WorktreeDispatchOutcome::Consumed)
    );
    let stale = WorktreeSemanticDispatch::new(
        editor.instance(),
        before.generation,
        WorktreeDispatchDecision::Unbound,
    );
    assert_eq!(
        editor.semantic_dispatch(stale, Duration::ZERO),
        Err(WorktreeDispatchError::StaleGeneration)
    );

    assert_eq!(
        editor.dialog_input(DialogInput::Key(Key::plain(KeyCode::Down))),
        DialogInputOutcome::Redraw
    );
    let focused = editor.input_context();
    assert_eq!(focused.scope, BindingScope::Confirmation);
    assert_ne!(focused.generation, opened.generation);
    editor.render(&mut cells).unwrap();
    assert_eq!(
        editor.dialog_input(DialogInput::Key(Key::plain(KeyCode::Enter))),
        DialogInputOutcome::Answered
    );
    let closed = editor.input_context();
    assert_ne!(closed.scope, BindingScope::Confirmation);
    assert_ne!(closed.generation, focused.generation);
    assert_eq!(
        editor.take_event(),
        Some(WorktreeEvent::DialogAnswered(DialogAnswer {
            choice: DialogChoiceId::new(2),
        }))
    );
    assert!(!matches!(
        editor.take_event(),
        Some(WorktreeEvent::DialogAnswered(_))
    ));
}

#[test]
fn accepted_resize_closes_dialog_when_fixed_body_no_longer_fits() {
    let root = TestRoot::new("dialog-resize-close");
    let area = Rect::new(0, 0, 40, 10);
    let mut editor = WorktreeEditor::builder(&root.0, area).open().unwrap();
    editor.open_dialog(dialog_request(area)).unwrap();
    editor.resize(Rect::new(0, 0, 20, 6)).unwrap();
    assert!(!editor.dialog_is_open());
    assert!(editor.dialog_snapshot().is_none());
    assert!(!matches!(
        editor.take_event(),
        Some(WorktreeEvent::DialogAnswered(_))
    ));
}

#[test]
fn a_resize_input_keeps_the_origin_of_an_embedded_editor() {
    let root = TestRoot::new("resize-input-origin");
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(30, 2, 60, 12))
        .open()
        .unwrap();
    let resize = WorktreeInput::Resize {
        columns: 50,
        rows: 10,
    };
    assert_eq!(
        editor.input(resize.clone(), Duration::ZERO),
        Ok(WorktreeUpdate::Redraw)
    );
    assert_eq!(editor.area(), Rect::new(30, 2, 50, 10));
    assert_eq!(
        editor.input(resize, Duration::ZERO),
        Ok(WorktreeUpdate::Unchanged)
    );

    // A size without a cell changes nothing, as `resize` refuses it.
    for (columns, rows) in [(0, 0), (0, 10), (50, 0)] {
        assert_eq!(
            editor.input(WorktreeInput::Resize { columns, rows }, Duration::ZERO),
            Ok(WorktreeUpdate::Unchanged)
        );
        assert_eq!(editor.area(), Rect::new(30, 2, 50, 10));
    }
    let mut cells = Buffer::empty(Rect::new(0, 0, 90, 14));
    editor.render(&mut cells).expect("the kept area is drawn");
}

#[test]
fn a_resize_input_closes_a_dialog_that_no_longer_fits() {
    let root = TestRoot::new("dialog-resize-input-close");
    let area = Rect::new(4, 3, 40, 10);
    let mut editor = WorktreeEditor::builder(&root.0, area).open().unwrap();
    editor.open_dialog(dialog_request(area)).unwrap();
    editor
        .input(
            WorktreeInput::Resize {
                columns: 20,
                rows: 6,
            },
            Duration::ZERO,
        )
        .unwrap();
    assert_eq!(editor.area(), Rect::new(4, 3, 20, 6));
    assert!(!editor.dialog_is_open());
}

#[test]
fn event_conversion_owns_bounded_workspace_vocabulary() {
    let operation = FileOperation::Delete {
        paths: vec![WorktreeRelativePath::new("src/lib.rs").unwrap()],
    };
    let event = convert_published(TuiPublishedEvent {
        instance: kvim_tui::__private::EditorInstanceId::allocate(),
        event: TuiEditorEvent::WorkspaceReconciliationRequired { operation },
    });
    let WorktreeEvent::WorkspaceReconciliationRequired { operation } = event else {
        panic!("conversion must retain the reconciliation event");
    };
    assert_eq!(operation.kind(), WorkspaceOperationKind::Delete);
    assert_eq!(operation.deleted_paths().unwrap().len(), 1);
}

#[test]
fn capacities_reject_zero_values() {
    assert_eq!(WorktreeCapacity::new(0, 1), Err(CapacityError::Workers));
    assert_eq!(WorktreeCapacity::new(1, 0), Err(CapacityError::Processes));
    assert!(WorktreeCapacity::new(usize::MAX, usize::MAX).is_ok());
}

#[test]
fn default_construction_disables_every_optional_service() {
    let root = TestRoot::new("disabled-services");
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();

    assert_eq!(editor.capabilities(), WorktreeCapabilities::default());
    let _ = editor.dispatch();
    assert_eq!(editor.capabilities().git, ServicePolicy::Disabled);
    assert_eq!(editor.capabilities().watcher, ServicePolicy::Disabled);
    assert_eq!(editor.capabilities().language, ServicePolicy::Disabled);
    assert_eq!(editor.capabilities().clipboard, ServicePolicy::Disabled);
    assert!(!editor.git_status_enabled());
    assert!(!editor.git_request_queued());
}

#[test]
fn service_policy_controls_construction_failure() {
    let mut disabled_calls = 0;
    let disabled = construct_service(ServicePolicy::Disabled, || {
        disabled_calls += 1;
        Err::<(), _>(std::io::Error::other("must not run"))
    })
    .unwrap();
    assert!(disabled.is_none());
    assert_eq!(disabled_calls, 0);

    let required = construct_service(ServicePolicy::BuiltIn, || {
        Err::<(), _>(std::io::Error::other("startup refused"))
    });
    assert!(required.is_err());

    let best_effort = construct_service(ServicePolicy::BestEffortBuiltIn, || {
        Err::<(), _>(std::io::Error::other("startup refused"))
    })
    .unwrap();
    assert!(best_effort.is_none());
}

#[test]
fn successful_best_effort_service_is_retained() {
    let service = construct_service(ServicePolicy::BestEffortBuiltIn, || {
        Ok::<_, std::io::Error>(17)
    })
    .unwrap();

    assert_eq!(service, Some(17));
}

#[test]
fn watcher_open_error_keeps_the_facade_kind_and_source() {
    let source = std::io::Error::other("watcher start refused");
    let error = WorktreeOpenError::new(WorktreeOpenErrorKind::Watcher, None, source);

    assert_eq!(error.kind(), WorktreeOpenErrorKind::Watcher);
    assert!(StdError::source(&error).is_some());
}

#[test]
fn every_presentation_combination_opens_and_writes_only_the_accepted_rectangle() {
    let root = TestRoot::new("presentation-combinations");
    let area = Rect::new(3, 2, 9, 4);
    let buffer_area = Rect::new(0, 0, 16, 9);

    for command_line in [SurfaceOwnership::Embedded, SurfaceOwnership::HostOwned] {
        for statusline in [SurfaceOwnership::Embedded, SurfaceOwnership::HostOwned] {
            for which_key in [SurfaceOwnership::Embedded, SurfaceOwnership::HostOwned] {
                for file_sidebar in [SurfaceOwnership::Embedded, SurfaceOwnership::HostOwned] {
                    let presentation = WorktreePresentation::standalone()
                        .command_line(command_line)
                        .statusline(statusline)
                        .which_key(which_key)
                        .file_sidebar(file_sidebar);
                    let mut builder =
                        WorktreeEditor::builder(&root.0, area).presentation(presentation);
                    if command_line == SurfaceOwnership::HostOwned {
                        builder = builder.command_surface(WorktreeCommandSurface::new());
                    }
                    if which_key == SurfaceOwnership::HostOwned {
                        builder = builder.binding_mode(WorktreeBindingMode::HostResolved {
                            reserved_escape: Key::ctrl(KeyCode::Char(']')),
                        });
                    }
                    let editor = builder.open().unwrap();
                    let mut cells = Buffer::filled(buffer_area, ratatui::buffer::Cell::new("#"));
                    let cursor = editor.render(&mut cells).unwrap();
                    assert!(
                        cursor
                            .position
                            .is_none_or(|position| area.contains(position))
                    );
                    for y in buffer_area.y..buffer_area.bottom() {
                        for x in buffer_area.x..buffer_area.right() {
                            if !area.contains(Position::new(x, y)) {
                                assert_eq!(cells[(x, y)].symbol(), "#");
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn host_owned_sidebar_publishes_stable_bounded_rows_and_semantic_commands() {
    let root = TestRoot::new("host-sidebar-state");
    fs::create_dir_all(root.0.join("src")).unwrap();
    fs::create_dir_all(root.0.join("target")).unwrap();
    fs::write(root.0.join(".hidden"), "hidden\n").unwrap();
    fs::write(root.0.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(root.0.join("README.md"), "read me\n").unwrap();
    let presentation = WorktreePresentation::standalone().file_sidebar(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 80, 8))
        .presentation(presentation)
        .open()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        for _ in 0..TEST_STEPS_MAX {
            editor.dispatch();
            if editor
                .file_sidebar_snapshot()
                .is_some_and(|snapshot| !snapshot.rows().is_empty())
            {
                break;
            }
            let completion = editor.ready().await;
            editor.apply(completion, Duration::ZERO).unwrap();
        }
    });

    let first = editor.file_sidebar_snapshot().unwrap();
    assert_eq!(first.instance(), editor.instance());
    assert!(first.rows().len() <= FILE_SIDEBAR_ROWS_MAX);
    let readme = first
        .rows()
        .iter()
        .find(|row| row.label() == "README.md")
        .unwrap();
    assert_eq!(readme.path().unwrap().as_path(), Path::new("README.md"));
    assert_eq!(readme.kind(), FileSidebarRowKind::File);
    assert_eq!(readme.icon(), Some(FileSidebarIconRole::Document));
    assert_eq!(readme.icon_glyph(), Some("\u{f48a}"));
    assert_eq!(readme.dimming(), None);
    assert_eq!(readme.notice_kind(), None);
    assert_eq!(readme.matched_characters(), None);
    let generated = first
        .rows()
        .iter()
        .find(|row| row.label() == "target")
        .unwrap();
    assert_eq!(generated.dimming(), Some(FileSidebarDimming::Generated));
    assert_ne!(generated.git(), Some(FileSidebarGitState::Ignored));
    let hidden_notice = first
        .rows()
        .iter()
        .find(|row| matches!(row.kind(), FileSidebarRowKind::Notice(_)))
        .unwrap();
    assert_eq!(
        hidden_notice.notice_kind(),
        Some(FileSidebarNoticeKind::Hidden)
    );
    assert_eq!(hidden_notice.icon(), None);
    assert_eq!(hidden_notice.icon_glyph(), None);
    let ids = first
        .rows()
        .iter()
        .map(|row| row.id())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(ids.len(), first.rows().len());
    let readme_id = readme.id().clone();
    assert!(matches!(
        editor.file_sidebar_command(FileSidebarCommand::Select(readme_id.clone())),
        FileSidebarOutcome::Applied(_)
    ));
    assert!(
        editor
            .file_sidebar_snapshot()
            .unwrap()
            .rows()
            .iter()
            .any(|row| row.id() == &readme_id && row.is_selected())
    );

    let selected_before_notice = editor
        .file_sidebar_snapshot()
        .unwrap()
        .rows()
        .iter()
        .find(|row| row.is_selected())
        .map(|row| row.id().clone());
    let hidden_notice_id = hidden_notice.id().clone();
    assert_eq!(
        editor.file_sidebar_command(FileSidebarCommand::Select(hidden_notice_id.clone())),
        FileSidebarOutcome::NotSelected(hidden_notice_id)
    );
    assert_eq!(
        editor
            .file_sidebar_snapshot()
            .unwrap()
            .rows()
            .iter()
            .find(|row| row.is_selected())
            .map(|row| row.id().clone()),
        selected_before_notice
    );

    let _ = editor.file_sidebar_command(FileSidebarCommand::MoveFirst);
    let selected_before_motion = editor
        .file_sidebar_snapshot()
        .unwrap()
        .rows()
        .iter()
        .find(|row| row.is_selected())
        .map(|row| row.id().clone());
    let _ = editor.file_sidebar_command(FileSidebarCommand::MoveDown);
    let selected_after_motion = editor
        .file_sidebar_snapshot()
        .unwrap()
        .rows()
        .iter()
        .find(|row| row.is_selected())
        .map(|row| row.id().clone());
    assert_ne!(selected_after_motion, selected_before_motion);

    fs::remove_file(root.0.join("README.md")).unwrap();
    fs::write(
        root.0.join("0-new-sibling.rs"),
        "pub const NEW: bool = true;\n",
    )
    .unwrap();

    assert_eq!(
        editor.file_sidebar_command(FileSidebarCommand::Refresh),
        FileSidebarOutcome::Applied(WorktreeUpdate::Unchanged)
    );
    runtime.block_on(async {
        for _ in 0..TEST_STEPS_MAX {
            editor.dispatch();
            let completion = editor.ready().await;
            editor.apply(completion, Duration::ZERO).unwrap();
            if editor
                .file_sidebar_snapshot()
                .unwrap()
                .rows()
                .iter()
                .any(|row| row.label() == "0-new-sibling.rs")
            {
                break;
            }
        }
    });
    let refreshed = editor.file_sidebar_snapshot().unwrap();
    assert!(!refreshed.rows().iter().any(|row| row.id() == &readme_id));
    let selection_before_stale = refreshed
        .rows()
        .iter()
        .find(|row| row.is_selected())
        .map(|row| row.id().clone());
    assert_eq!(
        editor.file_sidebar_command(FileSidebarCommand::Select(readme_id.clone())),
        FileSidebarOutcome::NotSelected(readme_id)
    );
    assert_eq!(
        editor
            .file_sidebar_snapshot()
            .unwrap()
            .rows()
            .iter()
            .find(|row| row.is_selected())
            .map(|row| row.id().clone()),
        selection_before_stale
    );

    assert_eq!(
        editor.file_sidebar_command(FileSidebarCommand::FocusBoundary(Direction::Left)),
        FileSidebarOutcome::HostFocusBoundary(Direction::Left)
    );
    let embedded_root = TestRoot::new("embedded-sidebar-input");
    let mut embedded = WorktreeEditor::builder(&embedded_root.0, Rect::new(0, 0, 20, 4))
        .open()
        .unwrap();
    assert!(embedded.file_sidebar_snapshot().is_none());
    assert_eq!(
        embedded.file_sidebar_command(FileSidebarCommand::MoveDown),
        FileSidebarOutcome::Embedded
    );
}

#[test]
fn host_sidebar_search_lifecycle_rejects_stale_wrong_instance_and_oversized_queries() {
    let root = TestRoot::new("host-sidebar-search-lifecycle");
    let presentation = WorktreePresentation::standalone().file_sidebar(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 40, 6))
        .presentation(presentation)
        .open()
        .unwrap();
    let other_root = TestRoot::new("other-host-sidebar-search");
    let other_presentation =
        WorktreePresentation::standalone().file_sidebar(SurfaceOwnership::HostOwned);
    let mut other = WorktreeEditor::builder(&other_root.0, Rect::new(0, 0, 40, 6))
        .presentation(other_presentation)
        .open()
        .unwrap();

    let stale_prompt = editor.begin_file_sidebar_search().unwrap();
    let prompt = editor.begin_file_sidebar_search().unwrap();
    assert_eq!(
        editor.accept_file_sidebar_search(stale_prompt, "src"),
        Err(FileSidebarOperationError::StaleSearch)
    );
    assert_eq!(
        other.accept_file_sidebar_search(prompt, "src"),
        Err(FileSidebarOperationError::WrongInstance)
    );
    editor.accept_file_sidebar_search(prompt, "src").unwrap();
    editor.update_file_sidebar_search(prompt, "main").unwrap();

    let replacement_prompt = editor.begin_file_sidebar_search().unwrap();
    editor
        .cancel_file_sidebar_search_prompt(replacement_prompt)
        .unwrap();
    assert_eq!(
        editor.next_file_sidebar_match(prompt),
        Ok(FileSidebarSearchOutcome::SearchMissed)
    );
    editor.end_file_sidebar_search(prompt).unwrap();
    assert_eq!(
        editor.previous_file_sidebar_match(prompt),
        Err(FileSidebarOperationError::StaleSearch)
    );

    let updated_empty = editor.begin_file_sidebar_search().unwrap();
    editor
        .accept_file_sidebar_search(updated_empty, "src")
        .unwrap();
    editor
        .update_file_sidebar_search(updated_empty, "")
        .unwrap();
    assert_eq!(
        editor.next_file_sidebar_match(updated_empty),
        Err(FileSidebarOperationError::StaleSearch)
    );

    let empty = editor.begin_file_sidebar_search().unwrap();
    editor.accept_file_sidebar_search(empty, "").unwrap();
    assert_eq!(
        editor.end_file_sidebar_search(empty),
        Err(FileSidebarOperationError::StaleSearch)
    );

    let embedded_root = TestRoot::new("embedded-sidebar-search-operation");
    let mut embedded = WorktreeEditor::builder(&embedded_root.0, Rect::new(0, 0, 20, 4))
        .open()
        .unwrap();
    assert_eq!(
        embedded.begin_file_sidebar_search(),
        Err(FileSidebarOperationError::Embedded)
    );
}

#[test]
fn host_sidebar_releases_its_file_hold_without_changing_search() {
    let root = TestRoot::new("host-sidebar-release-hold");
    fs::write(root.0.join("held.rs"), "").unwrap();
    let presentation = WorktreePresentation::standalone().file_sidebar(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 40, 6))
        .presentation(presentation)
        .open()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        for _ in 0..TEST_STEPS_MAX {
            editor.dispatch();
            if editor
                .file_sidebar_snapshot()
                .is_some_and(|snapshot| !snapshot.rows().is_empty())
            {
                break;
            }
            let completion = editor.ready().await;
            editor.apply(completion, Duration::ZERO).unwrap();
        }
    });

    let selected = editor
        .file_sidebar_snapshot()
        .unwrap()
        .rows()
        .iter()
        .find(|row| row.path().is_some())
        .unwrap()
        .id()
        .clone();
    assert!(matches!(
        editor.file_sidebar_command(FileSidebarCommand::Select(selected)),
        FileSidebarOutcome::Applied(_)
    ));
    assert_eq!(
        editor.file_sidebar_clipboard(FileSidebarClipboardOperation::Copy),
        Ok(FileSidebarClipboardOutcome::Applied)
    );

    let search = editor.begin_file_sidebar_search().unwrap();
    editor.accept_file_sidebar_search(search, "held").unwrap();

    assert_eq!(
        editor.release_file_sidebar_hold(),
        Ok(WorktreeUpdate::Redraw)
    );
    let released = editor.file_sidebar_snapshot().unwrap();
    assert!(released.rows().iter().all(|row| row.dimming().is_none()));
    assert!(
        released
            .rows()
            .iter()
            .any(|row| row.matched_characters().is_some())
    );
    assert!(matches!(
        editor.next_file_sidebar_match(search),
        Ok(FileSidebarSearchOutcome::Applied(_))
    ));
    assert_eq!(
        editor.release_file_sidebar_hold(),
        Ok(WorktreeUpdate::Unchanged),
        "releasing an empty clipboard is idempotent"
    );

    assert_eq!(
        editor.file_sidebar_clipboard(FileSidebarClipboardOperation::Paste),
        Ok(FileSidebarClipboardOutcome::Refused(
            FileSidebarClipboardRefusal::ClipboardEmpty
        )),
        "an empty clipboard returns a typed refusal"
    );

    let embedded_root = TestRoot::new("embedded-sidebar-release-hold");
    let mut embedded = WorktreeEditor::builder(&embedded_root.0, Rect::new(0, 0, 20, 4))
        .open()
        .unwrap();
    assert_eq!(
        embedded.release_file_sidebar_hold(),
        Err(FileSidebarOperationError::Embedded)
    );
    assert_eq!(
        embedded.file_sidebar_clipboard(FileSidebarClipboardOperation::Copy),
        Err(FileSidebarOperationError::Embedded),
        "the typed clipboard facade rejects embedded sidebar ownership"
    );
}

#[test]
fn host_sidebar_search_publishes_matches_wraps_and_restores_expansion_through_workers() {
    let root = TestRoot::new("host-sidebar-search-contract");
    fs::create_dir_all(root.0.join("open")).unwrap();
    fs::create_dir_all(root.0.join("closed")).unwrap();
    fs::write(root.0.join("open/target_one.rs"), "").unwrap();
    fs::write(root.0.join("closed/target_two.rs"), "").unwrap();
    fs::write(root.0.join("plain.txt"), "").unwrap();
    let presentation = WorktreePresentation::standalone().file_sidebar(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 40, 6))
        .presentation(presentation)
        .open()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        for _ in 0..TEST_STEPS_MAX {
            editor.dispatch();
            if editor
                .file_sidebar_snapshot()
                .is_some_and(|snapshot| !snapshot.rows().is_empty())
            {
                break;
            }
            let completion = editor.ready().await;
            editor.apply(completion, Duration::ZERO).unwrap();
        }
    });
    let open_id = editor
        .file_sidebar_snapshot()
        .unwrap()
        .rows()
        .iter()
        .find(|row| row.label() == "open")
        .unwrap()
        .id()
        .clone();
    assert!(matches!(
        editor.file_sidebar_command(FileSidebarCommand::Select(open_id)),
        FileSidebarOutcome::Applied(_)
    ));
    assert!(matches!(
        editor.file_sidebar_command(FileSidebarCommand::Expand),
        FileSidebarOutcome::Applied(_)
    ));
    runtime.block_on(async {
        for _ in 0..TEST_STEPS_MAX {
            editor.dispatch();
            if editor
                .file_sidebar_snapshot()
                .unwrap()
                .rows()
                .iter()
                .any(|row| row.label() == "target_one.rs")
            {
                break;
            }
            let completion = editor.ready().await;
            editor.apply(completion, Duration::ZERO).unwrap();
        }
    });

    let search = editor.begin_file_sidebar_search().unwrap();
    editor.accept_file_sidebar_search(search, "TARGET").unwrap();
    assert!(
        editor
            .file_sidebar_snapshot()
            .unwrap()
            .rows()
            .iter()
            .any(|row| row.label() == "plain.txt"),
        "search retains nonmatching rows"
    );
    runtime.block_on(async {
        for _ in 0..TEST_STEPS_MAX {
            editor.dispatch();
            if editor
                .file_sidebar_snapshot()
                .unwrap()
                .rows()
                .iter()
                .any(|row| row.label() == "target_two.rs")
            {
                break;
            }
            let completion = editor.ready().await;
            editor.apply(completion, Duration::ZERO).unwrap();
        }
    });
    let snapshot = editor.file_sidebar_snapshot().unwrap();
    for label in ["target_one.rs", "target_two.rs"] {
        let row = snapshot
            .rows()
            .iter()
            .find(|row| row.label() == label)
            .unwrap();
        let span = row
            .matched_characters()
            .expect("matching labels publish their character span");
        assert_eq!(span.start(), 0);
        assert_eq!(span.len(), 6);
    }

    editor.next_file_sidebar_match(search).unwrap();
    assert!(
        editor
            .file_sidebar_snapshot()
            .unwrap()
            .rows()
            .iter()
            .any(|row| row.label() == "target_one.rs" && row.is_selected())
    );
    editor.next_file_sidebar_match(search).unwrap();
    assert!(
        editor
            .file_sidebar_snapshot()
            .unwrap()
            .rows()
            .iter()
            .any(|row| row.label() == "target_two.rs" && row.is_selected())
    );
    editor.next_file_sidebar_match(search).unwrap();
    assert!(
        editor
            .file_sidebar_snapshot()
            .unwrap()
            .rows()
            .iter()
            .any(|row| row.label() == "target_one.rs" && row.is_selected())
    );
    editor.previous_file_sidebar_match(search).unwrap();
    assert!(
        editor
            .file_sidebar_snapshot()
            .unwrap()
            .rows()
            .iter()
            .any(|row| row.label() == "target_two.rs" && row.is_selected())
    );

    let cancelled_prompt = editor.begin_file_sidebar_search().unwrap();
    editor
        .cancel_file_sidebar_search_prompt(cancelled_prompt)
        .unwrap();
    assert!(matches!(
        editor.next_file_sidebar_match(search),
        Ok(FileSidebarSearchOutcome::Applied(_))
    ));
    editor.end_file_sidebar_search(search).unwrap();
    let finished = editor.file_sidebar_snapshot().unwrap();
    assert!(finished.rows().iter().any(|row| {
        row.label() == "open" && row.kind() == FileSidebarRowKind::DirectoryExpanded
    }));
    assert!(finished.rows().iter().any(|row| {
        row.label() == "closed" && row.kind() == FileSidebarRowKind::DirectoryCollapsed
    }));
}

#[test]
fn host_sidebar_page_motion_uses_latest_viewport_and_preserves_search() {
    let root = TestRoot::new("host-sidebar-page-motion");
    for index in 0..12 {
        fs::write(root.0.join(format!("entry-{index:02}.rs")), "").unwrap();
    }
    fs::write(root.0.join(".hidden"), "").unwrap();
    let presentation = WorktreePresentation::standalone().file_sidebar(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 40, 6))
        .presentation(presentation)
        .open()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        editor.dispatch();
        let completion = editor.ready().await;
        editor.apply(completion, Duration::ZERO).unwrap();
    });

    let selected_label = |editor: &WorktreeEditor| {
        editor
            .file_sidebar_snapshot()
            .unwrap()
            .rows()
            .iter()
            .find(|row| row.is_selected())
            .map(|row| row.label().to_owned())
    };
    let snapshot = editor.file_sidebar_snapshot().unwrap();
    assert_eq!(selected_label(&editor).as_deref(), Some("entry-00.rs"));
    assert!(snapshot.rows().iter().any(|row| {
        row.kind() == FileSidebarRowKind::Notice(FileSidebarNoticeKind::Hidden)
            && !row.is_selected()
    }));
    assert!(!snapshot.rows().iter().any(|row| row.label() == ".hidden"));

    editor
        .record_file_sidebar_viewport(NonZeroU16::new(6).unwrap(), NonZeroU16::new(30).unwrap())
        .unwrap();
    editor.move_file_sidebar_half_page_down().unwrap();
    assert_eq!(selected_label(&editor).as_deref(), Some("entry-03.rs"));
    editor.move_file_sidebar_full_page_down().unwrap();
    assert_eq!(selected_label(&editor).as_deref(), Some("entry-07.rs"));

    let search = editor.begin_file_sidebar_search().unwrap();
    editor.accept_file_sidebar_search(search, "entry").unwrap();
    editor
        .record_file_sidebar_viewport(NonZeroU16::new(4).unwrap(), NonZeroU16::new(20).unwrap())
        .unwrap();
    editor.move_file_sidebar_full_page_up().unwrap();
    assert_eq!(selected_label(&editor).as_deref(), Some("entry-05.rs"));
    editor.move_file_sidebar_half_page_up().unwrap();
    assert_eq!(selected_label(&editor).as_deref(), Some("entry-03.rs"));
    assert!(matches!(
        editor.next_file_sidebar_match(search),
        Ok(FileSidebarSearchOutcome::Applied(_))
    ));

    for _ in 0..8 {
        editor.move_file_sidebar_full_page_down().unwrap();
    }
    assert_eq!(selected_label(&editor).as_deref(), Some("entry-11.rs"));
    for _ in 0..8 {
        editor.move_file_sidebar_full_page_up().unwrap();
    }
    assert_eq!(selected_label(&editor).as_deref(), Some("entry-00.rs"));
    editor.end_file_sidebar_search(search).unwrap();
}

#[test]
fn host_sidebar_page_motion_is_safe_for_empty_trees_and_rejects_embedded_ownership() {
    let root = TestRoot::new("host-sidebar-page-empty");
    let presentation = WorktreePresentation::standalone().file_sidebar(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 20, 4))
        .presentation(presentation)
        .open()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        editor.dispatch();
        let completion = editor.ready().await;
        editor.apply(completion, Duration::ZERO).unwrap();
    });
    assert!(editor.file_sidebar_snapshot().unwrap().rows().is_empty());
    for motion in [
        WorktreeEditor::move_file_sidebar_half_page_down,
        WorktreeEditor::move_file_sidebar_half_page_up,
        WorktreeEditor::move_file_sidebar_full_page_down,
        WorktreeEditor::move_file_sidebar_full_page_up,
    ] {
        assert_eq!(motion(&mut editor), Ok(WorktreeUpdate::Unchanged));
    }

    let embedded_root = TestRoot::new("embedded-sidebar-page-operation");
    let mut embedded = WorktreeEditor::builder(&embedded_root.0, Rect::new(0, 0, 20, 4))
        .open()
        .unwrap();
    assert_eq!(
        embedded.record_file_sidebar_viewport(
            NonZeroU16::new(4).unwrap(),
            NonZeroU16::new(20).unwrap()
        ),
        Err(FileSidebarOperationError::Embedded)
    );
    for motion in [
        WorktreeEditor::move_file_sidebar_half_page_down,
        WorktreeEditor::move_file_sidebar_half_page_up,
        WorktreeEditor::move_file_sidebar_full_page_down,
        WorktreeEditor::move_file_sidebar_full_page_up,
    ] {
        assert_eq!(
            motion(&mut embedded),
            Err(FileSidebarOperationError::Embedded)
        );
    }
}

#[test]
fn host_resolved_sidebar_bindings_route_to_the_host_sidebar_lifecycle() {
    let root = TestRoot::new("host-sidebar-binding-parity");
    for index in 0..8 {
        fs::write(root.0.join(format!("match-{index:02}.rs")), "").unwrap();
    }
    let presentation = WorktreePresentation::standalone()
        .which_key(SurfaceOwnership::HostOwned)
        .file_sidebar(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 40, 6))
        .binding_mode(WorktreeBindingMode::HostResolved {
            reserved_escape: Key::ctrl(KeyCode::Char(']')),
        })
        .presentation(presentation)
        .open()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        editor.dispatch();
        let completion = editor.ready().await;
        editor.apply(completion, Duration::ZERO).unwrap();
    });
    editor
        .record_file_sidebar_viewport(NonZeroU16::new(4).unwrap(), NonZeroU16::new(30).unwrap())
        .unwrap();

    let bound_command = |key| {
        editor
            .binding_manifest()
            .unwrap()
            .entries()
            .iter()
            .find(|entry| {
                entry.scope() == BindingScope::Sidebar && entry.sequence().keys() == [key]
            })
            .map(|entry| entry.command())
            .expect("the published host profile retains the sidebar binding")
    };
    let commands = [
        bound_command(Key::plain(KeyCode::Char('/'))),
        bound_command(Key::plain(KeyCode::Char('n'))),
        bound_command(Key::plain(KeyCode::Char('N'))),
        bound_command(Key::ctrl(KeyCode::Char('d'))),
        bound_command(Key::ctrl(KeyCode::Char('u'))),
    ];
    assert_eq!(
        commands,
        [
            Command::TreeSearch,
            Command::SearchNext,
            Command::SearchPrevious,
            Command::MoveHalfPageDown,
            Command::MoveHalfPageUp,
        ]
    );
    assert_ne!(
        editor.input_context().scope,
        BindingScope::Sidebar,
        "the host owns sidebar focus and routes its resolved commands"
    );

    let search = match commands[0] {
        Command::TreeSearch => editor.begin_file_sidebar_search().unwrap(),
        _ => unreachable!("the asserted slash binding opens sidebar search"),
    };
    editor.accept_file_sidebar_search(search, "match").unwrap();
    for command in &commands[1..] {
        match command {
            Command::SearchNext => {
                editor.next_file_sidebar_match(search).unwrap();
            }
            Command::SearchPrevious => {
                editor.previous_file_sidebar_match(search).unwrap();
            }
            Command::MoveHalfPageDown => {
                editor.move_file_sidebar_half_page_down().unwrap();
            }
            Command::MoveHalfPageUp => {
                editor.move_file_sidebar_half_page_up().unwrap();
            }
            _ => unreachable!("the asserted host bindings name supported sidebar commands"),
        }
    }
    editor.end_file_sidebar_search(search).unwrap();
}

#[test]
fn host_owned_command_line_stays_independent_of_host_sidebar_search() {
    let root = TestRoot::new("host-command-host-sidebar-search");
    let presentation = WorktreePresentation::standalone()
        .command_line(SurfaceOwnership::HostOwned)
        .file_sidebar(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 20, 4))
        .presentation(presentation)
        .command_surface(WorktreeCommandSurface::new())
        .open()
        .unwrap();
    let WorktreeInputOutcome::Request(WorktreeInputRequest::OpenCommandLine(command_session)) =
        editor
            .command(Command::OpenCommandLine, None, None, Duration::ZERO)
            .unwrap()
    else {
        panic!("host command line must open independently");
    };
    let search = editor.begin_file_sidebar_search().unwrap();
    editor.cancel_file_sidebar_search_prompt(search).unwrap();
    editor.close_command_session(command_session).unwrap();
}

#[test]
fn host_owned_sidebar_activation_opens_the_selected_file() {
    let root = TestRoot::new("host-sidebar-activation");
    fs::write(root.0.join("only.rs"), "pub fn only() {}\n").unwrap();
    let presentation = WorktreePresentation::standalone().file_sidebar(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 40, 6))
        .presentation(presentation)
        .open()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        for _ in 0..TEST_STEPS_MAX {
            editor.dispatch();
            if editor
                .file_sidebar_snapshot()
                .is_some_and(|snapshot| !snapshot.rows().is_empty())
            {
                break;
            }
            let completion = editor.ready().await;
            editor.apply(completion, Duration::ZERO).unwrap();
        }
    });
    assert_eq!(
        editor.file_sidebar_command(FileSidebarCommand::Activate),
        FileSidebarOutcome::Activated {
            path: WorktreeRelativePath::new("only.rs").unwrap(),
            update: WorktreeUpdate::Redraw,
        }
    );
}

#[test]
fn host_owned_sidebar_allocates_no_columns_and_embedded_sidebar_keeps_its_geometry() {
    let root = TestRoot::new("presentation-sidebar");
    let area = Rect::new(0, 0, 80, 8);
    let host_presentation =
        WorktreePresentation::standalone().file_sidebar(SurfaceOwnership::HostOwned);
    let mut host = WorktreeEditor::builder(&root.0, area)
        .presentation(host_presentation)
        .open()
        .unwrap();
    let _ = host.command(Command::RevealInFileTree, None, None, Duration::ZERO);
    let _ = host.command(Command::FocusWindowRight, None, None, Duration::ZERO);
    let _ = host.command(Command::RevealInFileTree, None, None, Duration::ZERO);
    let host_regions = host.region_areas();

    assert_ne!(host.input_context().scope, BindingScope::Sidebar);
    let mut embedded = WorktreeEditor::builder(&root.0, area).open().unwrap();
    let _ = embedded.command(Command::RevealInFileTree, None, None, Duration::ZERO);
    let embedded_regions = embedded.region_areas();

    assert_eq!(host_regions.len(), 1);
    assert_eq!(host_regions[0].0, kvim_ui::RegionKind::Surface);
    assert_eq!(host_regions[0].1.width, area.width);
    assert!(embedded_regions.iter().any(|(kind, region)| {
        matches!(kind, kvim_ui::RegionKind::Sidebar(_)) && region.width == 40
    }));
}

#[test]
fn a_pointer_border_drag_moves_the_published_split_edge_of_the_facade() {
    let root = TestRoot::new("pointer-border-drag");
    let area = Rect::new(0, 0, 80, 8);
    let mut editor = WorktreeEditor::builder(&root.0, area).open().unwrap();
    let _ = editor.command(Command::SplitAdaptive, None, None, Duration::ZERO);
    let surfaces = |editor: &WorktreeEditor| -> Vec<Rect> {
        let mut areas: Vec<Rect> = editor
            .region_areas()
            .into_iter()
            .filter(|(kind, _)| *kind == kvim_ui::RegionKind::Surface)
            .map(|(_, region)| region)
            .collect();
        areas.sort_by_key(|region| region.x);
        areas
    };
    let before = surfaces(&editor);
    assert_eq!(before.len(), 2, "the adaptive rule splits the one window");
    // A vertical border is the last column of the pane left of it.
    let column = before[0].right() - 1;
    let row = before[0].y + 2;

    let press = PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        PointerAction::Press(PointerButton::Left),
    );
    let drag = PointerEvent::new(
        CellPosition::new(column + 7, row),
        PointerModifiers::default(),
        PointerAction::Drag(PointerButton::Left),
    );
    let _ = editor.pointer(press, Duration::ZERO);
    assert_eq!(
        editor.pointer(drag, Duration::ZERO),
        WorktreeUpdate::Redraw,
        "the facade forwards the drag to the border under it"
    );

    let after = surfaces(&editor);
    assert_eq!(after[0].width, before[0].width + 7);
    assert_eq!(after[1].width, before[1].width - 7);
    assert_eq!(
        after[0].width + after[1].width,
        area.width,
        "the panes still cover the host area"
    );
}

#[test]
fn host_owned_command_line_requires_its_surface_before_root_or_live_state() {
    let missing_root = std::env::temp_dir().join("kvim-missing-presentation-root");
    let error = WorktreeEditor::builder(&missing_root, Rect::new(0, 0, 20, 3))
        .presentation(WorktreePresentation::standalone().command_line(SurfaceOwnership::HostOwned))
        .open()
        .unwrap_err();
    assert_eq!(error.kind(), WorktreeOpenErrorKind::CommandSurface);
}

#[test]
fn integrated_host_opens_with_its_required_input_and_command_capabilities() {
    let root = TestRoot::new("integrated-host-presentation");
    let escape = Key::ctrl(KeyCode::Char(']'));
    let editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .binding_mode(WorktreeBindingMode::HostResolved {
            reserved_escape: escape,
        })
        .presentation(WorktreePresentation::integrated_host())
        .command_surface(WorktreeCommandSurface::new())
        .open()
        .unwrap();

    let context = editor
        .binding_context()
        .expect("the integrated host owns physical resolution");
    assert_eq!(context.reserved_escape(), escape);
    assert_eq!(editor.region_areas().len(), 1);
}

#[test]
fn presentation_ownership_must_match_the_effective_resolver() {
    let root = TestRoot::new("presentation-ownership");
    let area = Rect::new(0, 0, 30, 6);

    let default_editor = WorktreeEditor::builder(&root.0, area).open().unwrap();
    drop(default_editor);

    let host_editor = WorktreeEditor::builder(&root.0, area)
        .binding_mode(WorktreeBindingMode::HostResolved {
            reserved_escape: Key::ctrl(KeyCode::Char(']')),
        })
        .presentation(WorktreePresentation::standalone().which_key(SurfaceOwnership::HostOwned))
        .open()
        .unwrap();
    drop(host_editor);

    let host_with_embedded = WorktreeEditor::builder(&root.0, area)
        .binding_mode(WorktreeBindingMode::HostResolved {
            reserved_escape: Key::ctrl(KeyCode::Char(']')),
        })
        .open()
        .unwrap_err();
    assert_eq!(
        host_with_embedded.kind(),
        WorktreeOpenErrorKind::Presentation
    );

    let facade_with_host = WorktreeEditor::builder(&root.0, area)
        .presentation(WorktreePresentation::standalone().which_key(SurfaceOwnership::HostOwned))
        .open()
        .unwrap_err();
    assert_eq!(facade_with_host.kind(), WorktreeOpenErrorKind::Presentation);
}

#[test]
fn host_resolved_dispatch_and_cancellation_are_addressed_and_atomic() {
    let root = TestRoot::new("host-resolved-cancel");
    let escape = Key::ctrl(KeyCode::Char(']'));
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .binding_mode(WorktreeBindingMode::HostResolved {
            reserved_escape: escape,
        })
        .presentation(WorktreePresentation::standalone().which_key(SurfaceOwnership::HostOwned))
        .open()
        .unwrap();

    let metadata = editor
        .binding_context()
        .expect("host resolution publishes metadata");
    assert_eq!(metadata.instance(), editor.instance());
    assert_eq!(metadata.reserved_escape(), escape);
    assert!(!editor.binding_manifest().unwrap().entries().is_empty());

    let generation = metadata.context().generation;
    let pending = WorktreeSemanticDispatch::new(
        editor.instance(),
        generation,
        WorktreeDispatchDecision::Complete {
            command: Command::CountDigitThree,
        },
    );
    assert!(matches!(
        editor.semantic_dispatch(pending, Duration::ZERO),
        Ok(WorktreeDispatchOutcome::Complete(
            WorktreeInputOutcome::Applied
        ))
    ));
    assert!(!editor.input_context().phases.is_idle());

    let stale_dispatch = WorktreeSemanticDispatch::new(
        editor.instance(),
        generation,
        WorktreeDispatchDecision::Unbound,
    );
    let before = editor.input_context();
    assert_eq!(
        editor.semantic_dispatch(stale_dispatch, Duration::ZERO),
        Err(WorktreeDispatchError::StaleGeneration)
    );
    assert_eq!(editor.input_context(), before);

    let wrong_dispatch = WorktreeSemanticDispatch::new(
        WorktreeInstanceId(editor.instance().0 + 1),
        before.generation,
        WorktreeDispatchDecision::Unbound,
    );
    assert_eq!(
        editor.semantic_dispatch(wrong_dispatch, Duration::ZERO),
        Err(WorktreeDispatchError::WrongInstance)
    );
    assert_eq!(editor.input_context(), before);

    let current = editor.input_context();
    let interruption = WorktreeSemanticDispatch::new(
        editor.instance(),
        current.generation,
        WorktreeDispatchDecision::Interrupted,
    );
    let WorktreeDispatchOutcome::Interrupted(proposal) = editor
        .semantic_dispatch(interruption, Duration::ZERO)
        .unwrap()
    else {
        panic!("an interruption must propose cancellation");
    };
    assert!(
        !editor.input_context().phases.is_idle(),
        "proposal changes no state"
    );

    let wrong = CancelPendingProposal {
        instance: WorktreeInstanceId(editor.instance().0 + 1),
        generation: proposal.generation,
    };
    let before = editor.input_context();
    assert_eq!(
        editor.cancel_pending(wrong, Duration::ZERO),
        Err(WorktreeDispatchError::WrongInstance)
    );
    assert_eq!(editor.input_context(), before);

    let resume = editor.cancel_pending(proposal, Duration::ZERO).unwrap();
    assert_eq!(resume.instance(), editor.instance());
    assert!(resume.context().phases.is_idle());
    assert_ne!(resume.context().generation, proposal.generation);
    assert_eq!(
        editor.cancel_pending(proposal, Duration::ZERO),
        Err(WorktreeDispatchError::StaleGeneration)
    );
}

#[test]
fn host_resolved_raw_input_and_idle_interruption_are_atomic_refusals() {
    let root = TestRoot::new("host-raw-refusal");
    let mut editor = host_resolved_editor(&root);
    let before = editor.input_context();

    assert_eq!(
        editor.input(
            WorktreeInput::Key(Key::plain(KeyCode::Char('3'))),
            Duration::ZERO,
        ),
        Err(WorktreeInputError::HostResolved)
    );
    assert_eq!(editor.input_context(), before);

    let paste = PasteText::new("text").unwrap();
    assert_eq!(
        editor.input(WorktreeInput::Paste(paste), Duration::ZERO),
        Err(WorktreeInputError::HostResolved)
    );
    assert_eq!(editor.input_context(), before);

    let pointer = PointerEvent::new(
        CellPosition::new(10, 2),
        PointerModifiers::default(),
        PointerAction::Press(PointerButton::Left),
    );
    assert!(
        editor
            .input(WorktreeInput::Pointer(pointer), Duration::ZERO)
            .is_ok()
    );
    assert_eq!(
        editor.pointer(pointer, Duration::ZERO),
        WorktreeUpdate::Redraw
    );

    assert_eq!(
        editor.semantic_dispatch(
            WorktreeSemanticDispatch::new(
                editor.instance(),
                before.generation,
                WorktreeDispatchDecision::Interrupted,
            ),
            Duration::ZERO,
        ),
        Err(WorktreeDispatchError::NoPending)
    );
    assert_eq!(editor.input_context(), before);
}

#[test]
fn fabricated_complete_command_is_rejected_in_each_current_scope() {
    let root = TestRoot::new("invalid-resolved-command");
    let mut editor = host_resolved_editor(&root);
    let before = editor.input_context();
    assert_eq!(
        dispatch_result(
            &mut editor,
            WorktreeDispatchDecision::Complete {
                command: Command::PromptAccept,
            },
        ),
        Err(WorktreeDispatchError::InvalidResolvedCommand)
    );
    assert_eq!(editor.input_context(), before);

    assert_eq!(
        dispatch_result(
            &mut editor,
            WorktreeDispatchDecision::TextFallback(TypedText::Typed('x')),
        ),
        Err(WorktreeDispatchError::InvalidResolvedCommand)
    );
    assert_eq!(editor.input_context(), before);

    dispatch_complete(&mut editor, Command::OpenCommandLine);
    let prompt = editor.input_context();
    assert_eq!(prompt.scope, BindingScope::Prompt);
    assert_eq!(
        dispatch_result(
            &mut editor,
            WorktreeDispatchDecision::Complete {
                command: Command::MoveDown,
            },
        ),
        Err(WorktreeDispatchError::InvalidResolvedCommand)
    );
    assert_eq!(editor.input_context(), prompt);

    dispatch_complete(&mut editor, Command::PromptCancel);
    assert_eq!(
        dispatch_result(
            &mut editor,
            WorktreeDispatchDecision::Complete {
                command: Command::PickerSelectNext,
            },
        ),
        Err(WorktreeDispatchError::InvalidResolvedCommand)
    );
}

#[test]
fn complete_validation_accepts_only_active_focus_or_overlay_scopes() {
    let manifest = BindingProfile::Embedded.manifest().unwrap();

    for scope in BindingScope::ALL {
        let active = manifest
            .entries()
            .iter()
            .find(|entry| entry.scope() == scope)
            .map(|entry| entry.command());
        if let Some(command) = active {
            assert!(
                resolved_command_is_valid(&manifest, scope, None, command),
                "{scope:?} must accept its own bound command"
            );
        }

        let inactive = manifest
            .entries()
            .iter()
            .find(|candidate| {
                !manifest
                    .entries()
                    .iter()
                    .any(|entry| entry.scope() == scope && entry.command() == candidate.command())
            })
            .expect("every scope excludes at least one command")
            .command();
        assert!(
            !resolved_command_is_valid(&manifest, scope, None, inactive),
            "{scope:?} must reject a command bound only in an inactive scope"
        );
    }

    assert!(resolved_command_is_valid(
        &manifest,
        BindingScope::Prompt,
        Some(BindingScope::Picker),
        Command::PickerSelectNext,
    ));
    assert!(!resolved_command_is_valid(
        &manifest,
        BindingScope::Prompt,
        Some(BindingScope::Picker),
        Command::Undo,
    ));
}

#[test]
fn every_stale_dispatch_decision_is_rejected_before_mutation() {
    let root = TestRoot::new("stale-decisions");
    let mut editor = host_resolved_editor(&root);
    let stale = editor.input_context().generation;
    dispatch_complete(&mut editor, Command::CountDigitThree);
    let before = editor.input_context();
    let decisions = [
        WorktreeDispatchDecision::Complete {
            command: Command::MoveDown,
        },
        WorktreeDispatchDecision::Pending,
        WorktreeDispatchDecision::TextObjectPending,
        WorktreeDispatchDecision::TextFallback(TypedText::Typed('x')),
        WorktreeDispatchDecision::Unbound,
        WorktreeDispatchDecision::Interrupted,
    ];

    for decision in decisions {
        let dispatch = WorktreeSemanticDispatch::new(editor.instance(), stale, decision);
        assert_eq!(
            editor.semantic_dispatch(dispatch, Duration::ZERO),
            Err(WorktreeDispatchError::StaleGeneration)
        );
        assert_eq!(editor.input_context(), before);
    }
}

#[test]
fn static_host_prefix_does_not_invent_semantic_pending_state() {
    let root = TestRoot::new("static-prefix");
    let mut editor = host_resolved_editor(&root);
    let before = editor.input_context();

    assert_eq!(
        dispatch_result(&mut editor, WorktreeDispatchDecision::Pending),
        Ok(WorktreeDispatchOutcome::Pending)
    );
    assert_eq!(editor.input_context(), before);
}

#[test]
fn cancellation_clears_each_semantic_prefix_but_preserves_insert_mode() {
    let scenarios: &[(&str, &[Command])] = &[
        ("count", &[Command::CountDigitThree]),
        ("operator", &[Command::DeleteOverMotion]),
        ("register", &[Command::SelectRegister]),
        ("text-object-selection", &[Command::DeleteOverMotion]),
        ("command-prompt", &[Command::OpenCommandLine]),
    ];
    for (name, commands) in scenarios {
        let root = TestRoot::new(&format!("semantic-cancel-{name}"));
        let mut editor = host_resolved_editor(&root);
        for command in *commands {
            dispatch_complete(&mut editor, *command);
        }
        assert!(!editor.input_context().phases.is_idle());
        interrupt_and_cancel(&mut editor);
        assert!(editor.input_context().phases.is_idle());
    }

    let root = TestRoot::new("partial-static-prefix-cancel");
    let mut editor = host_resolved_editor(&root);
    let before = editor.input_context();
    dispatch_decision(&mut editor, WorktreeDispatchDecision::Pending);
    assert_eq!(editor.input_context(), before);
    assert_eq!(
        dispatch_result(&mut editor, WorktreeDispatchDecision::Interrupted),
        Err(WorktreeDispatchError::NoPending)
    );

    let root = TestRoot::new("text-object-selection-cancel");
    let mut editor = host_resolved_editor(&root);
    dispatch_complete(&mut editor, Command::DeleteOverMotion);
    dispatch_decision(&mut editor, WorktreeDispatchDecision::TextObjectPending);
    assert!(editor.input_context().phases.text_object.is_pending());
    interrupt_and_cancel(&mut editor);
    assert!(editor.input_context().phases.is_idle());

    let root = TestRoot::new("insert-cancel");
    let mut editor = host_resolved_editor(&root);
    dispatch_complete(&mut editor, Command::InsertBeforeCursor);
    assert_eq!(editor.mode(), Mode::Insert);
    dispatch_decision(
        &mut editor,
        WorktreeDispatchDecision::TextFallback(TypedText::Typed('x')),
    );
    let before = editor.input_context();
    assert!(before.phases.is_idle());
    assert_eq!(
        dispatch_result(&mut editor, WorktreeDispatchDecision::Interrupted),
        Err(WorktreeDispatchError::NoPending)
    );
    assert_eq!(editor.mode(), Mode::Insert);
    assert_eq!(editor.input_context(), before);
}

fn host_resolved_editor(root: &TestRoot) -> WorktreeEditor {
    WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .binding_mode(WorktreeBindingMode::HostResolved {
            reserved_escape: Key::ctrl(KeyCode::Char(']')),
        })
        .presentation(WorktreePresentation::standalone().which_key(SurfaceOwnership::HostOwned))
        .open()
        .unwrap()
}

fn dispatch_complete(editor: &mut WorktreeEditor, command: Command) {
    dispatch_decision(editor, WorktreeDispatchDecision::Complete { command });
}

fn dispatch_decision(editor: &mut WorktreeEditor, decision: WorktreeDispatchDecision) {
    dispatch_result(editor, decision).unwrap();
}

fn dispatch_result(
    editor: &mut WorktreeEditor,
    decision: WorktreeDispatchDecision,
) -> Result<WorktreeDispatchOutcome, WorktreeDispatchError> {
    let context = editor.input_context();
    editor.semantic_dispatch(
        WorktreeSemanticDispatch::new(editor.instance(), context.generation, decision),
        Duration::ZERO,
    )
}

fn interrupt_and_cancel(editor: &mut WorktreeEditor) {
    let context = editor.input_context();
    let outcome = editor
        .semantic_dispatch(
            WorktreeSemanticDispatch::new(
                editor.instance(),
                context.generation,
                WorktreeDispatchDecision::Interrupted,
            ),
            Duration::ZERO,
        )
        .unwrap();
    let WorktreeDispatchOutcome::Interrupted(proposal) = outcome else {
        panic!("interruption must return a proposal");
    };
    editor.cancel_pending(proposal, Duration::ZERO).unwrap();
}

#[test]
fn host_owned_command_line_opens_without_internal_prompt_and_completes_names() {
    let root = TestRoot::new("host-command-open");
    let presentation = WorktreePresentation::standalone().command_line(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .presentation(presentation)
        .command_surface(WorktreeCommandSurface::new())
        .open()
        .unwrap();
    let before = editor.input_context();
    let outcome = editor
        .command(Command::OpenCommandLine, None, None, Duration::ZERO)
        .unwrap();
    let WorktreeInputOutcome::Request(WorktreeInputRequest::OpenCommandLine(session)) = outcome
    else {
        panic!("host-owned command line must publish its session");
    };
    assert_eq!(editor.input_context(), before, "no hidden prompt opens");
    assert_ne!(session.get(), 0);

    let completion = editor.command_catalog().complete_names("wr");
    assert_eq!(completion.candidates(), &["write", "write!"]);
}

#[test]
fn host_command_execution_failure_keeps_session_open_and_close_returns_context() {
    let root = TestRoot::new("host-command-failure-atomicity");
    let presentation = WorktreePresentation::standalone().command_line(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .presentation(presentation)
        .command_surface(WorktreeCommandSurface::new())
        .open()
        .unwrap();
    let WorktreeInputOutcome::Request(WorktreeInputRequest::OpenCommandLine(session)) = editor
        .command(Command::OpenCommandLine, None, None, Duration::ZERO)
        .unwrap()
    else {
        panic!("host-owned command line must open");
    };
    let addressed = editor.command_catalog().address(EditorCommandId::Write);

    assert!(
        editor
            .execute_session_command(session, addressed, "write!")
            .is_err()
    );
    editor
        .request_command_completion(
            session,
            EditorCommandRequestId::new(1).unwrap(),
            "edit src/m",
        )
        .expect("failed execution keeps the command session open");

    let context = editor.close_command_session(session).unwrap();
    assert!(context.phases.is_idle());
    assert_eq!(
        editor.close_command_session(session),
        Err(EditorCommandSessionError::StaleSession)
    );
}

#[test]
fn host_completion_errors_distinguish_session_identity_from_invalid_lines() {
    let root = TestRoot::new("host-command-errors");
    let presentation = WorktreePresentation::standalone().command_line(SurfaceOwnership::HostOwned);
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .presentation(presentation)
        .command_surface(WorktreeCommandSurface::new())
        .open()
        .unwrap();
    let WorktreeInputOutcome::Request(WorktreeInputRequest::OpenCommandLine(session)) = editor
        .command(Command::OpenCommandLine, None, None, Duration::ZERO)
        .unwrap()
    else {
        panic!("host-owned command line must open");
    };
    let request = EditorCommandRequestId::new(1).unwrap();

    assert_eq!(
        editor.request_command_completion(session, request, "write"),
        Err(EditorCommandSessionError::InvalidCompletion)
    );
    // A command line has no length bound, so a long line queues as each other.
    let long = format!("edit {}", "x".repeat(1_024));
    assert_eq!(
        editor.request_command_completion(session, request, &long),
        Ok(())
    );
    editor.close_command_session(session).unwrap();
    assert_eq!(
        editor.request_command_completion(session, request, "write"),
        Err(EditorCommandSessionError::StaleSession)
    );
}

#[tokio::test]
async fn host_path_completion_routes_and_rejects_obsolete_or_closed_sessions() {
    let root = TestRoot::new("host-command-path-completion");
    fs::create_dir_all(root.0.join("src")).unwrap();
    fs::write(root.0.join("src/main.rs"), "fn main() {}\n").unwrap();
    let presentation = WorktreePresentation::standalone().command_line(SurfaceOwnership::HostOwned);
    // The startup scans of the editor hold the workers, so the request waits
    // for a free worker and the host never waits with nothing queued.
    let capacity = WorktreeCapacity::new(2, 1).unwrap();
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .capacity(capacity)
        .presentation(presentation)
        .command_surface(WorktreeCommandSurface::new())
        .open()
        .unwrap();
    let WorktreeInputOutcome::Request(WorktreeInputRequest::OpenCommandLine(session)) = editor
        .command(Command::OpenCommandLine, None, None, Duration::ZERO)
        .unwrap()
    else {
        panic!("host-owned command line must open");
    };
    let first = EditorCommandRequestId::new(1).unwrap();
    let newest = EditorCommandRequestId::new(2).unwrap();
    editor
        .request_command_completion(session, first, "edit src/m")
        .unwrap();
    editor.dispatch();
    editor
        .request_command_completion(session, newest, "edit src/m")
        .unwrap();
    editor.dispatch();
    let mut completion = None;
    for _ in 0..TEST_STEPS_MAX {
        eprintln!("step: wait for the path completion worker result");
        let ready = editor.ready().await;
        editor.apply(ready, Duration::ZERO).unwrap();
        // The host dispatches after every applied result, and that dispatch
        // submits the request that waited for a free worker.
        editor.dispatch();
        completion = editor.take_command_completion();
        if completion.is_some() {
            break;
        }
    }
    let completion = completion.expect("the newest path completion must publish");
    assert_eq!(completion.session(), session);
    assert_eq!(completion.request(), newest);
    assert_eq!(completion.candidates(), &["edit src/main.rs"]);
    assert!(editor.take_command_completion().is_none());

    editor.close_command_session(session).unwrap();
    assert_eq!(
        editor.request_command_completion(session, first, "edit src/m"),
        Err(EditorCommandSessionError::StaleSession)
    );
}

#[tokio::test]
async fn an_open_with_one_worker_waits_for_the_startup_scans_and_completes() {
    let root = TestRoot::new("open-with-one-worker");
    fs::write(root.0.join("main.rs"), "fn main() {}\n").unwrap();
    let capacity = WorktreeCapacity::new(1, 1).unwrap();
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .capacity(capacity)
        .open()
        .unwrap();
    editor.open_file(WorktreeRelativePath::new("main.rs").unwrap());
    // One worker serves every request in turn. The open stays queued while a
    // scan holds the worker, so the host never waits with nothing queued.
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::ActiveFileChanged { .. })
    })
    .await;
}

#[test]
fn addressed_command_catalog_tracks_state_and_rejects_wrong_or_stale_routes() {
    let root = TestRoot::new("addressed-command-catalog");
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();
    let generated = editor.command_catalog();
    let write = generated
        .descriptors()
        .iter()
        .find(|entry| entry.id() == EditorCommandId::Write)
        .copied()
        .unwrap();
    // A buffer without a file takes `write <path>`.
    assert_eq!(write.availability(), EditorCommandAvailability::Available);
    assert_eq!(write.qualified_name(), "editor.write");

    let quit = generated.address(EditorCommandId::Quit);
    let wrong = AddressedEditorCommand {
        instance: WorktreeInstanceId(editor.instance().0 + 1),
        generation: quit.generation(),
        id: quit.id(),
    };
    let before = editor.input_context();
    assert_eq!(
        editor.execute_addressed_command(wrong, "quit"),
        Err(EditorCommandExecutionError::WrongInstance),
    );
    assert_eq!(editor.input_context(), before);

    editor
        .command(Command::OpenCommandLine, None, None, Duration::ZERO)
        .unwrap();
    assert_eq!(
        editor.execute_addressed_command(quit, "quit"),
        Err(EditorCommandExecutionError::StaleGeneration),
    );
    assert_eq!(
        editor.execute_addressed_command(
            editor
                .command_catalog()
                .address(EditorCommandId::Diagnostics),
            "quit",
        ),
        Err(EditorCommandExecutionError::IdentityMismatch),
    );
}

#[test]
fn the_command_catalog_holds_one_descriptor_for_each_command() {
    let root = TestRoot::new("command-catalog-complete");
    let editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();
    let catalog = editor.command_catalog();
    let identities: Vec<EditorCommandId> = catalog
        .descriptors()
        .iter()
        .map(|entry| entry.id())
        .collect();
    assert_eq!(identities, EditorCommandId::ALL);
    assert_eq!(identities.len(), EDITOR_COMMAND_DESCRIPTORS_MAX);

    // Each line of the four commands that had no identity reaches its descriptor.
    for (line, id) in [
        ("wq!", EditorCommandId::WriteQuitForce),
        ("x", EditorCommandId::Exit),
        ("wa", EditorCommandId::WriteAll),
        ("wqa", EditorCommandId::WriteQuitAll),
        ("wq! a.txt", EditorCommandId::WriteQuitForce),
        ("x!", EditorCommandId::Exit),
        ("wa!", EditorCommandId::WriteAll),
        ("xa", EditorCommandId::WriteQuitAll),
    ] {
        let parsed = CommandLineCommand::parse(line).unwrap();
        assert_eq!(command_line_id(&parsed), id);
        let entry = catalog
            .descriptors()
            .iter()
            .find(|entry| entry.id() == id)
            .unwrap();
        let name = line.split(' ').next().unwrap();
        assert!(entry.name() == name || entry.aliases().contains(&name));
    }
}

#[test]
fn a_quit_through_an_addressed_command_sends_the_close_request() {
    let root = TestRoot::new("addressed-quit-close");
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();
    let quit = editor.command_catalog().address(EditorCommandId::Quit);
    editor.execute_addressed_command(quit, "quit").unwrap();
    assert_eq!(editor.run_state(), WorktreeRunState::ExitRequested);
    let events: Vec<WorktreeEvent> = std::iter::from_fn(|| editor.take_event()).collect();
    assert_eq!(events.last(), Some(&WorktreeEvent::CloseRequested));
}

#[tokio::test]
async fn a_write_and_quit_sends_the_close_request_after_the_write() {
    let root = TestRoot::new("addressed-wq-close");
    fs::write(root.0.join("note.txt"), "hello\n").unwrap();
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();
    editor.open_file(WorktreeRelativePath::new("note.txt").unwrap());
    let mut events = Vec::new();
    let mut asked = false;
    for _ in 0..TEST_STEPS_MAX {
        editor.dispatch();
        events.extend(std::iter::from_fn(|| editor.take_event()));
        if events.contains(&WorktreeEvent::CloseRequested) {
            break;
        }
        let opened = events
            .iter()
            .any(|event| matches!(event, WorktreeEvent::ActiveFileChanged { path: Some(_) }));
        if opened && !asked {
            asked = true;
            let _ = editor
                .command(Command::DeleteLine, None, None, Duration::ZERO)
                .unwrap();
            let exit = editor.command_catalog().address(EditorCommandId::Exit);
            editor.execute_addressed_command(exit, "x").unwrap();
            continue;
        }
        let ready = editor.ready().await;
        editor.apply(ready, Duration::ZERO).unwrap();
    }
    assert_eq!(events.last(), Some(&WorktreeEvent::CloseRequested));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, WorktreeEvent::FileWritten { .. }))
    );
    assert_eq!(fs::read_to_string(root.0.join("note.txt")).unwrap(), "");
}

#[test]
fn command_catalog_reflects_file_and_access_availability() {
    let root = TestRoot::new("command-catalog-availability");
    fs::write(root.0.join("note.txt"), "hello\n").unwrap();
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();
    editor.open_file(WorktreeRelativePath::new("note.txt").unwrap());
    // File completion is asynchronous; availability changes after apply in the
    // lifecycle test. The generated-buffer state above owns the negative case.
    let edit = editor
        .command_catalog()
        .descriptors()
        .iter()
        .find(|entry| entry.id() == EditorCommandId::Edit)
        .copied()
        .unwrap();
    assert_eq!(edit.completion(), EditorCommandCompletion::ContainedPath);
    assert_eq!(edit.arguments(), EditorCommandArguments::ContainedPath);

    let view_only = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .access(WorktreeAccess::ViewOnly)
        .open()
        .unwrap();
    let write = view_only
        .command_catalog()
        .descriptors()
        .iter()
        .find(|entry| entry.id() == EditorCommandId::Write)
        .copied()
        .unwrap();
    assert_eq!(
        write.availability(),
        EditorCommandAvailability::RequiresWriteAccess,
    );
}

#[test]
fn invalid_register_is_rejected_before_state_changes() {
    let root = TestRoot::new("invalid-register");
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();
    let before = editor.input_context();

    assert_eq!(
        editor.command(Command::DeleteOverMotion, None, Some('!'), Duration::ZERO),
        Err(WorktreeCommandError::InvalidRegisterName { name: '!' })
    );
    assert_eq!(editor.input_context(), before);
}

#[test]
fn has_modified_buffer_reports_active_modified_buffer() {
    let root = TestRoot::new("has-modified-buffer-active");
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();

    assert!(!editor.has_modified_buffer());
    editor
        .command(Command::InsertBeforeCursor, None, None, Duration::ZERO)
        .unwrap();
    assert_eq!(
        editor.literal("changed", Duration::ZERO),
        WorktreeInputOutcome::Applied
    );

    assert!(editor.has_modified_buffer());
}

#[tokio::test]
async fn has_modified_buffer_includes_inactive_modified_buffer() {
    let root = TestRoot::new("has-modified-buffer-inactive");
    fs::write(root.0.join("first.txt"), "first\n").unwrap();
    fs::write(root.0.join("second.txt"), "second\n").unwrap();
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();

    editor.open_file(WorktreeRelativePath::new("first.txt").unwrap());
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::ActiveFileChanged { path: Some(path) } if path.as_path() == Path::new("first.txt"))
    })
    .await;
    editor
        .command(Command::InsertBeforeCursor, None, None, Duration::ZERO)
        .unwrap();
    assert_eq!(
        editor.literal("changed ", Duration::ZERO),
        WorktreeInputOutcome::Applied
    );
    editor
        .command(Command::ReturnToNormal, None, None, Duration::ZERO)
        .unwrap();

    editor.open_file(WorktreeRelativePath::new("second.txt").unwrap());
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::ActiveFileChanged { path: Some(path) } if path.as_path() == Path::new("second.txt"))
    })
    .await;

    assert!(!editor.status().is_modified());
    assert!(editor.has_modified_buffer());
}

#[tokio::test]
async fn worktree_lifecycle_opens_edits_renders_saves_and_shuts_down() {
    let root = TestRoot::new("lifecycle");
    fs::write(root.0.join("note.txt"), "hello\n").unwrap();
    let area = Rect::new(0, 0, 40, 8);
    let mut editor = WorktreeEditor::builder(&root.0, area).open().unwrap();
    let opened_status = editor.status();
    assert_eq!(opened_status.instance(), editor.instance());
    assert_eq!(opened_status.mode(), Mode::Normal);
    assert_eq!(opened_status.path(), None);
    assert!(!opened_status.is_modified());
    assert_eq!(opened_status.cursor().line(), 1);
    assert_eq!(opened_status.cursor().column(), 1);
    assert_eq!(opened_status.access(), WorktreeAccess::ReadWrite);
    assert_eq!(opened_status.diagnostics().total(), 0);
    assert_eq!(opened_status.formatter(), EditorFormatterState::Unavailable);

    let mut cells = Buffer::empty(area);
    let cursor = editor.render(&mut cells).unwrap();
    assert!(cursor.position.is_some());

    editor.open_file(WorktreeRelativePath::new("note.txt").unwrap());
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::ActiveFileChanged { path: Some(path) } if path.as_path() == Path::new("note.txt"))
    })
    .await;
    assert_eq!(
        editor.status().path().map(WorktreeRelativePath::as_path),
        Some(Path::new("note.txt"))
    );
    assert_eq!(
        editor.status().formatter(),
        EditorFormatterState::Unavailable
    );

    assert_eq!(
        editor
            .command(Command::InsertBeforeCursor, None, None, Duration::ZERO)
            .unwrap(),
        WorktreeInputOutcome::Applied
    );
    assert_eq!(
        editor.literal("saved ", Duration::ZERO),
        WorktreeInputOutcome::Applied
    );
    assert_eq!(editor.status().mode(), Mode::Insert);
    assert_eq!(editor.status().cursor().column(), 7);
    assert!(editor.status().is_modified());
    editor
        .command(Command::ReturnToNormal, None, None, Duration::ZERO)
        .unwrap();
    assert_eq!(editor.status().mode(), Mode::Normal);
    // A save interrupts a waiting operator and runs.
    editor
        .command(Command::DeleteOverMotion, None, None, Duration::ZERO)
        .unwrap();
    editor
        .command(Command::SaveBuffer, None, None, Duration::ZERO)
        .unwrap();
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::FileWritten { path } if path.as_path() == Path::new("note.txt"))
    })
    .await;
    assert!(!editor.status().is_modified());
    assert_eq!(editor.status().cursor().column(), 6);
    assert!(
        !editor.git_request_queued(),
        "disabled Git status must not queue a process after a save"
    );
    assert!(
        !editor.git_status_enabled(),
        "disabled Git status must remain disabled for the editor lifetime"
    );
    assert_eq!(
        fs::read_to_string(root.0.join("note.txt")).unwrap(),
        "saved hello\n"
    );

    match editor.shutdown(Duration::from_secs(2)).await {
        WorktreeShutdown::Finished { .. } => {}
        WorktreeShutdown::Draining(drain) => {
            let _events = drain.complete().await;
        }
    }
}

#[test]
fn status_reports_view_only_access_without_reserving_a_host_status_row() {
    let root = TestRoot::new("status-view-only");
    let area = Rect::new(0, 0, 30, 4);
    let editor = WorktreeEditor::builder(&root.0, area)
        .access(WorktreeAccess::ViewOnly)
        .presentation(WorktreePresentation::standalone().statusline(SurfaceOwnership::HostOwned))
        .open()
        .unwrap();

    assert_eq!(editor.status().access(), WorktreeAccess::ViewOnly);
    assert_eq!(editor.region_areas()[0].1.height, 3);
}

async fn take_until(
    editor: &mut WorktreeEditor,
    wanted: impl Fn(&WorktreeEvent) -> bool,
) -> WorktreeEvent {
    for _ in 0..TEST_STEPS_MAX {
        let _ = editor.dispatch();
        while let Some(event) = editor.take_event() {
            if wanted(&event) {
                return event;
            }
        }
        eprintln!("step: wait for the next worktree completion");
        let completion = editor.ready().await;
        let _ = editor
            .apply(completion, Duration::ZERO)
            .expect("ready returns this editor's completion");
    }
    panic!("bounded lifecycle did not produce the expected event");
}

async fn drive_until(editor: &mut WorktreeEditor, wanted: impl Fn(&WorktreeEvent) -> bool) {
    drop(take_until(editor, wanted).await);
}

/// The border is the default, and the host alone opens it.
#[tokio::test]
async fn a_link_out_of_the_worktree_opens_only_with_the_wider_reach() {
    // `None` is the builder as a host gets it.
    for reach in [None, Some(WorktreeFileReach::AnyPath)] {
        let root = TestRoot::new("file-reach");
        fs::create_dir_all(root.0.join("ws")).unwrap();
        fs::write(root.0.join("far.txt"), "far\n").unwrap();
        std::os::unix::fs::symlink("../far.txt", root.0.join("ws/link")).unwrap();
        let mut builder = WorktreeEditor::builder(root.0.join("ws"), Rect::new(0, 0, 80, 8));
        if let Some(reach) = reach {
            builder = builder.file_reach(reach);
        }
        let mut editor = builder.open().unwrap();

        editor.open_file(WorktreeRelativePath::new("link").unwrap());
        let far = root.0.join("far.txt").canonicalize().unwrap();
        let (expected, outside) = match reach {
            None | Some(WorktreeFileReach::Workspace) => {
                // The second open waits for the refused one, so its
                // announcement proves that the link opened nothing.
                editor.open_file(WorktreeRelativePath::new("in.txt").unwrap());
                let inside = WorktreeRelativePath::new("in.txt").unwrap();
                (FileLocation::Contained(inside), None)
            }
            Some(WorktreeFileReach::AnyPath) => {
                (FileLocation::Outside(far.clone()), Some(far.as_path()))
            }
        };

        let announced = take_until(&mut editor, |event| {
            matches!(event, WorktreeEvent::ActiveFileChanged { path: Some(_) })
        })
        .await;

        assert_eq!(
            announced,
            WorktreeEvent::ActiveFileChanged {
                path: Some(expected)
            },
            "{reach:?}"
        );
        assert_eq!(editor.status().outside_path(), outside, "{reach:?}");
    }
}

#[tokio::test]
async fn a_save_keeps_its_undo_file_under_the_host_state_directory() {
    let root = TestRoot::new("host-state");
    let state = root.0.join("state");
    fs::write(root.0.join("note.txt"), "hello\n").unwrap();
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 40, 8))
        .state_directory(&state)
        .open()
        .unwrap();
    editor.open_file(WorktreeRelativePath::new("note.txt").unwrap());
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::ActiveFileChanged { path: Some(_) })
    })
    .await;
    editor
        .command(Command::InsertBeforeCursor, None, None, Duration::ZERO)
        .unwrap();
    editor.literal("saved ", Duration::ZERO);
    editor
        .command(Command::ReturnToNormal, None, None, Duration::ZERO)
        .unwrap();
    editor
        .command(Command::SaveBuffer, None, None, Duration::ZERO)
        .unwrap();
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::FileWritten { .. })
    })
    .await;

    let undo_files = fs::read_dir(state.join("kvim/undo")).unwrap().count();
    assert_eq!(undo_files, 1);
    match editor.shutdown(Duration::from_secs(5)).await {
        WorktreeShutdown::Finished { .. } => {}
        WorktreeShutdown::Draining(drain) => drop(drain.complete().await),
    }
}

#[tokio::test]
async fn the_sidebar_header_shortens_the_home_directory_of_the_host() {
    let home = TestRoot::new("host-home");
    let root = home.0.join("w");
    fs::create_dir(&root).unwrap();
    let area = Rect::new(0, 0, 80, 12);
    let mut editor = WorktreeEditor::builder(&root, area)
        .home_directory(&home.0)
        .open()
        .unwrap();
    editor
        .command(Command::RevealInFileTree, None, None, Duration::ZERO)
        .unwrap();

    let mut cells = Buffer::empty(area);
    editor.render(&mut cells).unwrap();
    let screen: String = cells.content().iter().map(|cell| cell.symbol()).collect();
    assert!(screen.contains("~/w"), "{screen}");

    match editor.shutdown(Duration::from_secs(5)).await {
        WorktreeShutdown::Finished { .. } => {}
        WorktreeShutdown::Draining(drain) => drop(drain.complete().await),
    }
}

#[test]
fn source_change_constructors_enforce_published_bounds() {
    assert_eq!(
        SourceChangeEmphasis::new(WorktreeRelativePath::new("a.rs").unwrap(), vec![]),
        Err(SourceChangeEmphasisBuildError::Empty)
    );
    let ranges = vec![SourceLineRange::new(1, 1).unwrap(); SOURCE_CHANGE_RANGES_MAX + 1];
    assert_eq!(
        SourceChangeEmphasis::new(WorktreeRelativePath::new("a.rs").unwrap(), ranges),
        Err(SourceChangeEmphasisBuildError::TooMany)
    );
}

fn source_change_request(path: &str, ranges: &[(u32, u32)]) -> SourceChangeEmphasis {
    SourceChangeEmphasis::new(
        WorktreeRelativePath::new(path).unwrap(),
        ranges
            .iter()
            .map(|(first, last)| SourceLineRange::new(*first, *last).unwrap())
            .collect(),
    )
    .unwrap()
}

async fn finish_source_change(
    editor: &mut WorktreeEditor,
) -> Result<(), SourceChangeEmphasisError> {
    for _ in 0..TEST_STEPS_MAX {
        let _ = editor.dispatch();
        if let Some(result) = editor.take_source_change_emphasis_result() {
            return result;
        }
        eprintln!("step: wait for the source-change emphasis completion");
        let completion = editor.ready().await;
        editor.apply(completion, Duration::ZERO).unwrap();
    }
    panic!("bounded lifecycle did not finish source-change emphasis");
}

#[tokio::test]
async fn source_change_reloads_current_text_and_preserves_independent_presentation() {
    let root = TestRoot::new("source-change-reload");
    fs::write(root.0.join("first.rs"), "one\n").unwrap();
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();
    editor
        .present_source(source_request("first.rs", &[(1, 1, "note")]))
        .unwrap();
    finish_source_presentation(&mut editor).await.unwrap();
    fs::write(root.0.join("first.rs"), "one\ntwo\nthree\n").unwrap();

    assert_eq!(
        editor
            .emphasize_source_change(source_change_request("first.rs", &[(2, 2), (3, 3)]))
            .unwrap(),
        SourceChangeEmphasisOutcome::Queued
    );
    finish_source_change(&mut editor).await.unwrap();
    let emphasis = editor.source_change_emphasis().unwrap();
    assert_eq!(emphasis.count(), 2);
    assert_eq!(
        emphasis.range(0).unwrap(),
        SourceLineRange::new(2, 2).unwrap()
    );
    assert_eq!(editor.status().cursor().line(), 2);
    assert_eq!(editor.source_presentation().unwrap().message(), "note");
    let mut cells = Buffer::empty(Rect::new(0, 0, 30, 6));
    editor.render(&mut cells).unwrap();
    assert_eq!(
        cells[(5, 1)].style().bg,
        Theme::new().style(ThemeRole::SourcePresentation).bg,
        "same-file presentation paints above settled-change emphasis"
    );
    editor.clear_source_presentation();
    assert!(editor.source_change_emphasis().is_some());
    editor.clear_source_change_emphasis();
    assert!(editor.source_change_emphasis().is_none());
}

#[tokio::test]
async fn source_change_refuses_dirty_current_and_different_buffers() {
    let root = TestRoot::new("source-change-dirty");
    fs::write(root.0.join("first.rs"), "one\n").unwrap();
    fs::write(root.0.join("second.rs"), "two\n").unwrap();
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();
    editor.open_file(WorktreeRelativePath::new("first.rs").unwrap());
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::ActiveFileChanged { .. })
    })
    .await;
    editor
        .command(Command::InsertBeforeCursor, None, None, Duration::ZERO)
        .unwrap();
    editor.literal("dirty ", Duration::ZERO);
    assert_eq!(
        editor.emphasize_source_change(source_change_request("first.rs", &[(1, 1)])),
        Err(SourceChangeEmphasisError::DirtyBuffer)
    );
    assert_eq!(
        editor.emphasize_source_change(source_change_request("second.rs", &[(1, 1)])),
        Err(SourceChangeEmphasisError::DifferentDirtyBuffer)
    );
    assert!(editor.status().is_modified());
}

#[tokio::test]
async fn source_change_to_another_file_makes_retained_presentation_dormant() {
    let root = TestRoot::new("source-presentation-dormant");
    fs::write(root.0.join("first.rs"), "one\ntwo\nthree\n").unwrap();
    fs::write(root.0.join("second.rs"), "other\nmore\nlast\n").unwrap();
    let area = Rect::new(0, 0, 30, 6);
    let mut editor = WorktreeEditor::builder(&root.0, area).open().unwrap();
    editor
        .present_source(source_request(
            "first.rs",
            &[(1, 1, "first note"), (3, 3, "last note")],
        ))
        .unwrap();
    finish_source_presentation(&mut editor).await.unwrap();

    editor
        .emphasize_source_change(source_change_request("second.rs", &[(1, 1)]))
        .unwrap();
    finish_source_change(&mut editor).await.unwrap();
    // The open report names the temporary path, so it continues over the rows
    // of the body (D-016). The next command removes it.
    let _ = editor.command(Command::MoveDown, None, None, Duration::ZERO);
    let retained = editor.source_presentation().unwrap();
    assert_eq!(retained.path().as_path(), Path::new("first.rs"));
    assert_eq!(retained.message(), "first note");
    let cursor_before = editor.status().cursor();
    assert_eq!(
        editor.next_source_annotation(),
        Err(SourcePresentationError::WrongFile)
    );
    assert_eq!(editor.status().cursor(), cursor_before);

    let mut dormant = Buffer::empty(area);
    editor.render(&mut dormant).unwrap();
    let dormant_text = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| dormant[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<String>();
    assert!(!dormant_text.contains("first note"));
    assert_eq!(
        dormant[(5, 1)].style().bg,
        Theme::new().style(ThemeRole::SourceChangeEmphasis).bg
    );
    assert_ne!(
        dormant[(5, 1)].style().bg,
        Theme::new().style(ThemeRole::SourcePresentation).bg
    );
    assert!(
        dormant_text.contains("last"),
        "dormant presentation reserves no panel row"
    );

    editor.open_file(WorktreeRelativePath::new("first.rs").unwrap());
    assert_eq!(
        editor.status().path().unwrap().as_path(),
        Path::new("first.rs")
    );
    let mut restored = Buffer::empty(area);
    editor.render(&mut restored).unwrap();
    let restored_text = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| restored[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<String>();
    assert!(restored_text.contains("first note"));
    editor.next_source_annotation().unwrap();
    assert_eq!(editor.status().cursor().line(), 3);
    assert_eq!(editor.source_presentation().unwrap().message(), "last note");
}

#[test]
fn source_presentation_constructors_enforce_published_bounds() {
    assert_eq!(
        SourceLineRange::new(0, 1),
        Err(SourcePresentationBuildError::Range)
    );
    assert_eq!(
        SourceLineRange::new(2, 1),
        Err(SourcePresentationBuildError::Range)
    );
    assert_eq!(
        SourceLineRange::new(1, SOURCE_LINE_MAX + 1),
        Err(SourcePresentationBuildError::Range)
    );
    assert_eq!(
        SourcePresentation::new(WorktreeRelativePath::new("a.rs").unwrap(), vec![]),
        Err(SourcePresentationBuildError::Empty)
    );
    let long = "x".repeat(SOURCE_ANNOTATION_MESSAGE_CHARS_MAX + 1);
    assert_eq!(
        SourceAnnotation::new(SourceLineRange::new(1, 1).unwrap(), long),
        Err(SourcePresentationBuildError::Message)
    );
}

fn source_request(path: &str, ranges: &[(u32, u32, &str)]) -> SourcePresentation {
    SourcePresentation::new(
        WorktreeRelativePath::new(path).unwrap(),
        ranges
            .iter()
            .map(|(first, last, message)| {
                SourceAnnotation::new(SourceLineRange::new(*first, *last).unwrap(), *message)
                    .unwrap()
            })
            .collect(),
    )
    .unwrap()
}

async fn finish_source_presentation(
    editor: &mut WorktreeEditor,
) -> Result<(), SourcePresentationError> {
    for _ in 0..TEST_STEPS_MAX {
        let _ = editor.dispatch();
        if let Some(result) = editor.take_source_presentation_result() {
            return result;
        }
        eprintln!("step: wait for the source presentation completion");
        let completion = editor.ready().await;
        editor.apply(completion, Duration::ZERO).unwrap();
    }
    panic!("bounded lifecycle did not finish the source presentation");
}

#[tokio::test]
async fn source_presentation_validates_replaces_navigates_and_opens_atomically() {
    let root = TestRoot::new("source-presentation");
    fs::write(root.0.join("first.rs"), "one\ntwo\nthree\n").unwrap();
    fs::write(root.0.join("second.rs"), "alpha\nbeta\n").unwrap();
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 30, 6))
        .open()
        .unwrap();

    assert_eq!(
        editor
            .present_source(source_request("first.rs", &[(2, 3, "wide"), (1, 1, "top")]))
            .unwrap(),
        SourcePresentationOutcome::Queued
    );
    finish_source_presentation(&mut editor).await.unwrap();
    let first = editor.source_presentation().unwrap();
    assert_eq!(
        (first.selected_index(), first.count(), first.message()),
        (0, 2, "wide")
    );
    assert_eq!(editor.status().cursor().line(), 2);
    assert_eq!(
        editor.previous_source_annotation(),
        Err(SourcePresentationError::AtFirst)
    );
    editor.next_source_annotation().unwrap();
    assert_eq!(editor.source_presentation().unwrap().message(), "top");
    assert_eq!(
        editor.next_source_annotation(),
        Err(SourcePresentationError::AtLast)
    );

    assert_eq!(
        editor.present_source(source_request("first.rs", &[(4, 4, "bad")])),
        Err(SourcePresentationError::RangeOutsideBuffer)
    );
    assert_eq!(editor.source_presentation().unwrap().message(), "top");

    assert_eq!(
        editor.present_source(source_request("missing.rs", &[(2, 2, "missing")])),
        Ok(SourcePresentationOutcome::Queued)
    );
    assert_eq!(
        finish_source_presentation(&mut editor).await,
        Err(SourcePresentationError::RangeOutsideBuffer)
    );
    assert_eq!(editor.source_presentation().unwrap().message(), "top");

    assert_eq!(
        editor.present_source(source_request("second.rs", &[(1, 2, "other")])),
        Ok(SourcePresentationOutcome::Queued)
    );
    finish_source_presentation(&mut editor).await.unwrap();
    assert_eq!(
        editor.source_presentation().unwrap().path().as_path(),
        Path::new("second.rs")
    );

    assert_eq!(editor.clear_source_presentation(), WorktreeUpdate::Redraw);
    assert!(editor.source_presentation().is_none());
    assert_eq!(
        editor.status().path().unwrap().as_path(),
        Path::new("second.rs")
    );
}

#[tokio::test]
async fn dirty_different_file_refuses_without_losing_text_or_presentation() {
    let root = TestRoot::new("source-presentation-dirty");
    fs::write(root.0.join("first.rs"), "one\n").unwrap();
    fs::write(root.0.join("second.rs"), "two\n").unwrap();
    let area = Rect::new(0, 0, 30, 6);
    let mut editor = WorktreeEditor::builder(&root.0, area).open().unwrap();
    editor
        .present_source(source_request("first.rs", &[(1, 1, "first")]))
        .unwrap();
    finish_source_presentation(&mut editor).await.unwrap();
    editor.open_file(WorktreeRelativePath::new("second.rs").unwrap());
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::ActiveFileChanged { path: Some(path) } if path.as_path() == Path::new("second.rs"))
    })
    .await;
    editor
        .command(Command::InsertBeforeCursor, None, None, Duration::ZERO)
        .unwrap();
    editor.literal("dirty ", Duration::ZERO);

    assert_eq!(
        editor.present_source(source_request("first.rs", &[(1, 1, "replacement")])),
        Err(SourcePresentationError::DifferentDirtyBuffer)
    );
    assert!(editor.status().is_modified());
    assert_eq!(
        editor.status().path().unwrap().as_path(),
        Path::new("second.rs")
    );
    let mut cells = Buffer::empty(area);
    editor.render(&mut cells).unwrap();
    let dirty_text = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| cells[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<String>();
    assert!(dirty_text.contains("dirty two"));
    assert_eq!(editor.source_presentation().unwrap().message(), "first");
    assert_eq!(
        editor.source_presentation().unwrap().path().as_path(),
        Path::new("first.rs")
    );
    assert_eq!(
        editor.present_source(source_request("second.rs", &[(1, 1, "replacement")])),
        Ok(SourcePresentationOutcome::Presented)
    );
    assert!(editor.status().is_modified());
    assert_eq!(
        editor.source_presentation().unwrap().message(),
        "replacement"
    );
    assert_eq!(
        editor.status().path().unwrap().as_path(),
        Path::new("second.rs")
    );
}

#[tokio::test]
async fn recovery_event_is_bounded_addressed_and_rejects_wrong_or_stale_decisions() {
    let root = TestRoot::new("recovery-facade");
    let state = root.0.join("state");
    fs::write(root.0.join("note.txt"), "disk\n").unwrap();
    let path = WorktreeRelativePath::new("note.txt").unwrap();
    let area = Rect::new(0, 0, 30, 6);

    let mut writer = WorktreeEditor::builder(&root.0, area)
        .state_directory(&state)
        .open()
        .unwrap();
    writer.open_file(path.clone());
    drive_until(&mut writer, |event| {
        matches!(event, WorktreeEvent::ActiveFileChanged { path: Some(_) })
    })
    .await;
    writer
        .command(Command::InsertBeforeCursor, None, None, Duration::ZERO)
        .unwrap();
    writer.literal("recovered ", Duration::ZERO);
    match writer.shutdown(Duration::from_secs(5)).await {
        WorktreeShutdown::Finished { .. } => {}
        WorktreeShutdown::Draining(drain) => drop(drain.complete().await),
    }

    let mut owner = WorktreeEditor::builder(&root.0, area)
        .state_directory(&state)
        .presentation(
            WorktreePresentation::standalone().recovery_question(SurfaceOwnership::HostOwned),
        )
        .open()
        .unwrap();
    owner.open_file(path.clone());
    let event = take_until(&mut owner, |event| {
        matches!(event, WorktreeEvent::RecoveryCandidate { .. })
    })
    .await;
    assert!(
        size_of_val(&event) <= 256,
        "the event carries no recovered text"
    );
    let WorktreeEvent::RecoveryCandidate {
        id,
        path: event_path,
        status,
    } = event
    else {
        unreachable!("the predicate selected a recovery event")
    };
    assert_eq!(event_path, FileLocation::Contained(path));
    assert_eq!(status, WorktreeRecoveryStatus::Current);
    assert_eq!(id.instance(), owner.instance());

    let other_root = TestRoot::new("recovery-facade-other");
    let mut other = WorktreeEditor::builder(&other_root.0, area).open().unwrap();
    assert_eq!(
        other.decide_recovery(&id, WorktreeRecoveryDecision::Discard),
        Err(WorktreeRecoveryError::WrongInstance)
    );
    // Later keeps the candidate listed, so the host can still restore it.
    assert_eq!(
        owner.decide_recovery(&id, WorktreeRecoveryDecision::Defer),
        Ok(())
    );
    assert_eq!(owner.recovery_candidates().len(), 1);
    owner
        .decide_recovery(&id, WorktreeRecoveryDecision::Restore)
        .expect("a listed candidate accepts a decision");
    let decided = drive_until(&mut owner, |event| {
        matches!(
            event,
            WorktreeEvent::RecoveryDecided {
                outcome: Ok(WorktreeRecoveryOutcome::Restored),
                ..
            }
        )
    });
    decided.await;
    assert!(owner.recovery_candidates().is_empty());
    assert_eq!(
        owner.decide_recovery(&id, WorktreeRecoveryDecision::Restore),
        Err(WorktreeRecoveryError::Stale)
    );
}

#[tokio::test]
async fn wrong_instance_completion_is_rejected_without_mutating_the_receiver() {
    let first_root = TestRoot::new("completion-owner-first");
    let second_root = TestRoot::new("completion-owner-second");
    let area = Rect::new(0, 0, 30, 6);
    let mut first = WorktreeEditor::builder(&first_root.0, area).open().unwrap();
    let mut second = WorktreeEditor::builder(&second_root.0, area)
        .open()
        .unwrap();

    assert_ne!(first.instance(), second.instance());
    let _ = first.dispatch();
    let _ = second.dispatch();
    eprintln!("step: wait for the first editor's local request");
    let completion = first.ready().await;
    eprintln!("step: wait for the second editor's matching local request");
    let second_completion = second.ready().await;
    while second.take_event().is_some() {}
    let mode_before = second.mode();
    let context_before = second.input_context();

    let error = second
        .apply(completion, Duration::from_secs(60))
        .expect_err("another editor must reject the completion in release builds");
    assert_eq!(
        error.kind(),
        WorktreeApplyErrorKind::WrongInstance {
            editor: second.instance(),
            completion: first.instance(),
        }
    );
    assert_eq!(second.mode(), mode_before);
    assert_eq!(second.input_context(), context_before);
    assert!(second.take_event().is_none());
    second
        .apply(second_completion, Duration::ZERO)
        .expect("rejection does not consume the receiver's matching request state");

    first
        .apply(error.into_completion(), Duration::ZERO)
        .expect("the producing editor accepts its recovered completion");
}

#[cfg(feature = "grammar-rust")]
#[test]
fn rust_feature_populates_the_registry_used_by_the_facade() {
    let request = WorktreeHostReportRequest::built_in(WorktreeHostWorkspace::Unresolved {
        reason: "test root unavailable".to_owned(),
    });

    assert!(request.run().contains("rust-analyzer"));
}

/// Opens `note.txt` with one unsaved change.
async fn modified_editor(root: &TestRoot) -> WorktreeEditor {
    fs::write(root.0.join("note.txt"), "hello\n").unwrap();
    let area = Rect::new(0, 0, 40, 8);
    let mut editor = WorktreeEditor::builder(&root.0, area).open().unwrap();
    editor.open_file(WorktreeRelativePath::new("note.txt").unwrap());
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::ActiveFileChanged { path: Some(_) })
    })
    .await;
    editor
        .command(Command::InsertBeforeCursor, None, None, Duration::ZERO)
        .unwrap();
    editor.literal("new ", Duration::ZERO);
    editor
        .command(Command::ReturnToNormal, None, None, Duration::ZERO)
        .unwrap();
    editor
}

#[tokio::test]
async fn stop_waiting_ends_a_save_and_close_that_does_not_end() {
    let root = TestRoot::new("stop-waiting");
    let mut editor = modified_editor(&root).await;
    assert_eq!(
        editor.stop_waiting(Duration::ZERO),
        WorktreeInputOutcome::Applied
    );
    assert!(editor.take_unconfirmed_writes().is_empty());

    // Without a dispatch, the write never starts, so it never ends.
    editor
        .command(Command::SaveBufferAndClose, None, None, Duration::ZERO)
        .unwrap();
    assert!(matches!(
        editor.stop_waiting(Duration::ZERO),
        WorktreeInputOutcome::Request(_)
    ));

    assert_eq!(editor.run_state(), WorktreeRunState::ExitRequested);
    let notes: Vec<String> = editor
        .take_unconfirmed_writes()
        .iter()
        .filter_map(WorktreeUnconfirmedWrite::report)
        .collect();
    assert_eq!(notes.len(), 1);
    // No driver took the request, so the write is known not to have started.
    assert!(notes[0].ends_with("/note.txt is not saved"), "{notes:?}");
    let events = editor.close().await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, WorktreeEvent::SaveReconciliationRequired { .. }))
    );
}

#[tokio::test]
async fn close_waits_for_an_accepted_write() {
    let root = TestRoot::new("close-waits");
    let mut editor = modified_editor(&root).await;
    editor
        .command(Command::SaveBuffer, None, None, Duration::ZERO)
        .unwrap();
    let _ = editor.dispatch();
    let events = editor.close().await;

    assert!(
        events
            .iter()
            .any(|event| matches!(event, WorktreeEvent::FileWritten { .. })),
        "{events:?}"
    );
}

/// Runs one test body in a host with one thread and in one with several.
macro_rules! in_both_hosts {
    ($one:ident, $several:ident, $body:ident) => {
        #[tokio::test]
        async fn $one() {
            $body().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $several() {
            $body().await;
        }
    };
}

/// Polls one future once, and reports whether it still waits.
async fn waits_after_one_poll<F: Future>(future: std::pin::Pin<&mut F>) -> bool {
    let mut future = future;
    std::future::poll_fn(|context| {
        std::task::Poll::Ready(future.as_mut().poll(context).is_pending())
    })
    .await
}

fn host_executor() -> tokio::runtime::Id {
    tokio::runtime::Handle::current().id()
}

/// Applies results until the editor waits for nothing more.
async fn settle(editor: &mut WorktreeEditor) {
    let _ = editor.dispatch();
    while let Ok(completion) =
        tokio::time::timeout(Duration::from_millis(300), editor.ready()).await
    {
        let _ = editor.apply(completion, Duration::ZERO).unwrap();
        let _ = editor.dispatch();
    }
}

async fn a_refused_open_inside_a_host_returns_its_typed_error() {
    let missing = std::env::temp_dir().join("kvim-embed-no-such-root");
    let error = WorktreeEditor::builder(&missing, Rect::new(0, 0, 60, 12))
        .open()
        .unwrap_err();
    assert_eq!(error.kind(), WorktreeOpenErrorKind::Root);

    let root = TestRoot::new("open-empty-area");
    let error = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 0, 0))
        .open()
        .unwrap_err();
    assert_eq!(error.kind(), WorktreeOpenErrorKind::Geometry);
}

in_both_hosts!(
    a_refused_open_inside_a_host_with_one_thread_returns_its_typed_error,
    a_refused_open_inside_a_host_with_several_threads_returns_its_typed_error,
    a_refused_open_inside_a_host_returns_its_typed_error
);

async fn a_host_can_give_up_each_wait_of_an_editor() {
    let root = TestRoot::new("give-up-waits");
    fs::write(root.0.join("a.txt"), "one\n").unwrap();
    let open = || {
        let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 60, 12))
            .open()
            .unwrap();
        let _ = editor.open_file(WorktreeRelativePath::new("a.txt").unwrap());
        let _ = editor.dispatch();
        editor
    };
    // An editor that no shutdown consumed.
    drop(open());
    // A shutdown and a close that the host gives up after one poll, as
    // `select!` and `timeout` do.
    {
        let mut shutdown = Box::pin(open().shutdown(Duration::from_secs(5)));
        let _ = waits_after_one_poll(shutdown.as_mut()).await;
    }
    {
        let mut close = Box::pin(open().close());
        let _ = waits_after_one_poll(close.as_mut()).await;
    }
    // A drain that the host drops, and one that it gives up after one poll.
    for complete in [false, true] {
        let mut editor = open();
        settle(&mut editor).await;
        editor
            .input(
                WorktreeInput::Key(Key::plain(KeyCode::Char('x'))),
                Duration::ZERO,
            )
            .unwrap();
        editor
            .command(Command::SaveBuffer, None, None, Duration::ZERO)
            .unwrap();
        let _ = editor.dispatch();
        match editor.shutdown(Duration::ZERO).await {
            WorktreeShutdown::Draining(drain) if complete => {
                let mut complete = Box::pin(drain.complete());
                let _ = waits_after_one_poll(complete.as_mut()).await;
            }
            ended => drop(ended),
        }
    }
}

in_both_hosts!(
    a_host_with_one_thread_can_give_up_each_wait_of_an_editor,
    a_host_with_several_threads_can_give_up_each_wait_of_an_editor,
    a_host_can_give_up_each_wait_of_an_editor
);

async fn two_editors_wait_in_one_host_that_keeps_its_executor() {
    let (first_root, second_root) = (TestRoot::new("wait-first"), TestRoot::new("wait-second"));
    let area = Rect::new(0, 0, 60, 12);
    let mut first = WorktreeEditor::builder(&first_root.0, area).open().unwrap();
    let mut second = WorktreeEditor::builder(&second_root.0, area)
        .open()
        .unwrap();
    settle(&mut first).await;
    settle(&mut second).await;
    let host = host_executor();

    {
        let mut first_wait = Box::pin(first.ready());
        let mut second_wait = Box::pin(second.ready());
        assert!(waits_after_one_poll(first_wait.as_mut()).await);
        assert_eq!(
            host_executor(),
            host,
            "a wait must not replace the host executor"
        );
        assert!(waits_after_one_poll(second_wait.as_mut()).await);
        // The first wait ends before the second one.
        drop(first_wait);
        drop(second_wait);
    }
    tokio::select! {
        _ = first.ready() => panic!("the first editor waits for nothing"),
        _ = second.ready() => panic!("the second editor waits for nothing"),
        () = tokio::task::yield_now() => {}
    }
    assert_eq!(host_executor(), host);

    // A synchronous call restores the host executor as well.
    let _ = first.open_file(WorktreeRelativePath::new("a.txt").unwrap());
    let _ = first.dispatch();
    assert_eq!(host_executor(), host);
    drop(first.close().await);
    drop(second.close().await);
    assert_eq!(host_executor(), host);
}

in_both_hosts!(
    two_editors_wait_in_one_host_with_one_thread,
    two_editors_wait_in_one_host_with_several_threads,
    two_editors_wait_in_one_host_that_keeps_its_executor
);

#[test]
fn every_call_works_without_a_host_executor() {
    let root = TestRoot::new("no-host-executor");
    fs::write(root.0.join("a.txt"), "one\n").unwrap();
    let mut editor = WorktreeEditor::builder(&root.0, Rect::new(0, 0, 60, 12))
        .open()
        .unwrap();
    assert!(tokio::runtime::Handle::try_current().is_err());
    // An open, a save, and a command each queue or start work.
    let _ = editor.open_file(WorktreeRelativePath::new("a.txt").unwrap());
    let _ = editor.dispatch();
    editor
        .input(
            WorktreeInput::Key(Key::plain(KeyCode::Char('x'))),
            Duration::ZERO,
        )
        .unwrap();
    let _ = editor.command(Command::SaveBuffer, None, None, Duration::ZERO);
    let _ = editor.dispatch();
    let _ = editor.stop_waiting(Duration::ZERO);
    drop(editor);
}
