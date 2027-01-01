//! Session tests for the text state and the text reads of a host.

use kvim_input::Command;

use super::*;
use crate::session::glue::large_file::tests::{LONG_LINES, numbered, open_large, run_large_work};
use crate::session::test_support::*;

#[test]
fn a_large_buffer_reports_its_load_and_reads_a_far_range_on_a_worker() {
    let (_directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());

    let state = session.host_text_state();
    assert!(matches!(
        state.storage,
        HostStorage::Large {
            load: HostLoad::Running { .. },
            read_only: false
        }
    ));
    assert_eq!(state.services, HostServices::Loading);
    // The complete text and a line behind the loaded part are refused.
    assert_eq!(
        session.request_host_text(HostTextRange::Whole),
        Err(HostTextRefusal::Loading)
    );
    assert!(matches!(
        session.request_host_text(HostTextRange::Lines(LONG_LINES - 1..LONG_LINES)),
        Err(HostTextRefusal::Lines { .. })
    ));

    run_large_work(&mut session, usize::MAX);
    let state = session.host_text_state();
    assert_eq!(
        state.storage,
        HostStorage::Large {
            load: HostLoad::Complete,
            read_only: false
        }
    );
    assert_eq!(state.bytes, LONG_LINES as u64 * 10);
    assert_eq!(state.services, HostServices::Above { threshold: 1024 });
    assert_eq!(
        session.request_host_text(HostTextRange::Whole),
        Err(HostTextRefusal::Large {
            bytes: LONG_LINES as u64 * 10,
            threshold: 1024
        })
    );

    // The last lines are not resident, so a worker reads them.
    let id = session
        .request_host_text(HostTextRange::Lines(LONG_LINES - 2..LONG_LINES))
        .expect("the lines exist");
    assert_eq!(session.take_host_text(), None);
    run_large_work(&mut session, 0);
    assert_eq!(
        session.take_host_text(),
        Some(HostTextResult {
            id,
            outcome: HostTextOutcome::Text(format!(
                "{:09}\n{:09}\n",
                LONG_LINES - 2,
                LONG_LINES - 1
            )),
        })
    );
    assert_eq!(session.take_host_text(), None);

    // A range above the threshold names its size.
    let _id = session
        .request_host_text(HostTextRange::Lines(0..200))
        .expect("the lines exist");
    run_large_work(&mut session, 0);
    assert_eq!(
        session.take_host_text().map(|result| result.outcome),
        Some(HostTextOutcome::TooLong {
            bytes: 2000,
            threshold: 1024
        })
    );
}

#[test]
fn a_newer_read_replaces_an_older_one_and_a_closed_buffer_is_unreadable() {
    let (_directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());
    run_large_work(&mut session, usize::MAX);

    let _older = session
        .request_host_text(HostTextRange::Lines(0..1))
        .expect("the line exists");
    let newer = session
        .request_host_text(HostTextRange::Lines(1..2))
        .expect("the line exists");
    run_large_work(&mut session, 0);
    assert_eq!(
        session.take_host_text(),
        Some(HostTextResult {
            id: newer,
            outcome: HostTextOutcome::Text("000000001\n".to_owned()),
        })
    );

    let closed = session
        .request_host_text(HostTextRange::Lines(0..1))
        .expect("the line exists");
    let _ = session.apply_command(Command::UnloadBuffer, None, None, NOW);
    run_large_work(&mut session, 0);
    assert_eq!(
        session.take_host_text(),
        Some(HostTextResult {
            id: closed,
            outcome: HostTextOutcome::Unreadable,
        })
    );
}

#[test]
fn a_whole_buffer_answers_at_once() {
    let mut session = source_presentation_session(&["one", "two"]);

    let state = session.host_text_state();
    assert_eq!(state.storage, HostStorage::Whole);
    assert_eq!(state.services, HostServices::Available);
    assert_eq!(state.bytes, 8);

    let id = session
        .request_host_text(HostTextRange::Lines(1..2))
        .expect("the line exists");
    assert_eq!(
        session.take_host_text(),
        Some(HostTextResult {
            id,
            outcome: HostTextOutcome::Text("two\n".to_owned()),
        })
    );
    let _id = session
        .request_host_text(HostTextRange::Whole)
        .expect("the text is below the threshold");
    assert_eq!(
        session.take_host_text().map(|result| result.outcome),
        Some(HostTextOutcome::Text("one\ntwo\n".to_owned()))
    );
    assert_eq!(
        session.request_host_text(HostTextRange::Lines(2..2)),
        Err(HostTextRefusal::Lines {
            line_count: session.buffer().line_count()
        })
    );
}
