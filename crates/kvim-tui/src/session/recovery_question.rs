//! The question that kvim asks about one undecided recovery record (D-005).
//!
//! [`super::question`] owns how the question shows and which keys answer it.
//! See `docs/files.md` and "Crash Recovery" in `docs/neovim-parity.md`.

use kvim_ui::{Dialog, DialogChoice};

use super::question::{Answers, QuestionFace};
use super::{RecoveryDecision, RecoveryIdentity, RecoveryStatus};

const ANSWERS: Answers<RecoveryDecision> = Answers {
    keys: &[
        ('r', RecoveryDecision::Restore),
        ('d', RecoveryDecision::Discard),
        ('l', RecoveryDecision::Defer),
    ],
    safe: RecoveryDecision::Defer,
};

/// The open question about the newest undecided record of one buffer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveryQuestion {
    identity: RecoveryIdentity,
    pub(super) face: QuestionFace<RecoveryDecision>,
}

impl RecoveryQuestion {
    /// Creates the question about one record of the file `name`, which is number
    /// `position` of the `total` records of this round.
    pub(super) fn new(
        identity: RecoveryIdentity,
        name: &str,
        status: RecoveryStatus,
        position: usize,
        total: usize,
    ) -> Self {
        let question = format!("Unsaved changes from an earlier session were found for {name}");
        let mut body = Vec::new();
        if total > 1 {
            body.push(format!("Record {position} of {total}, newest first"));
        }
        let note = match status {
            RecoveryStatus::Current => "",
            RecoveryStatus::FileChanged => {
                body.push(format!(
                    "{name} changed on disk after these changes were made."
                ));
                body.push("Restore replaces the buffer text; u brings the disk text back.".into());
                ", which changed on disk since"
            }
            RecoveryStatus::FileGone => {
                body.push(format!("{name} no longer exists on disk."));
                body.push(
                    "Restore keeps the text in the buffer; :w creates the file again.".into(),
                );
                ", which no longer exists"
            }
        };
        let line = format!("{question}{note}: (r)estore, (d)iscard, (l)ater?");
        let dialog = Dialog::new(
            question,
            body,
            [
                DialogChoice::new(RecoveryDecision::Restore, "Restore").with_direct_key('r'),
                DialogChoice::new(RecoveryDecision::Discard, "Discard").with_direct_key('d'),
                DialogChoice::new(RecoveryDecision::Defer, "Later").with_direct_key('l'),
            ],
            RecoveryDecision::Defer,
            RecoveryDecision::Defer,
        )
        .and_then(|dialog| dialog.with_icon('⚠'))
        .ok();
        Self {
            identity,
            face: QuestionFace::new(dialog, line, ANSWERS),
        }
    }

    pub(super) const fn identity(&self) -> &RecoveryIdentity {
        &self.identity
    }
}
