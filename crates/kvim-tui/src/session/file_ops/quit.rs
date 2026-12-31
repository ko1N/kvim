//! What a quit during a running save needs to know: the buffers that the
//! running and the waiting writes mean to save, and the files that they name.
//!
//! The functions read the buffers and the facts of the editor and change
//! nothing. The coordinator asks them before it ends the editor.

use std::collections::BTreeSet;
use std::path::PathBuf;

use kvim_workspace::{BufferId, Buffers, FileTarget};

use crate::session::env::Env;
use crate::session::file_ops::save::{SaveGoal, SaveStep};
use crate::session::file_ops::{BlockingFile, FileOps, PendingFile, WaitingWrite};

/// Returns the name of the file that one save writes.
pub(in crate::session) fn saved_name(
    buffers: &Buffers,
    buffer: BufferId,
    goal: &SaveGoal,
) -> String {
    match goal {
        SaveGoal::Path { typed, .. } => typed.display().to_string(),
        SaveGoal::Own(_) | SaveGoal::Approved(_) => buffers
            .get(buffer)
            .map_or_else(String::new, |file| file.name().to_owned()),
    }
}

/// Reports whether one save of a buffer writes its current file.
pub(in crate::session) fn writes_own_file(
    buffers: &Buffers,
    env: &Env,
    buffer: BufferId,
    goal: &SaveGoal,
) -> bool {
    match goal {
        SaveGoal::Own(_) | SaveGoal::Approved(_) => true,
        SaveGoal::Path { path, .. } => buffers
            .get(buffer)
            .and_then(|file| file.target())
            .is_none_or(|own| own.as_path() == path.absolute(&env.root)),
    }
}

/// Returns the path of one save that does not write the file of its buffer.
pub(in crate::session) fn other_path(
    buffers: &Buffers,
    env: &Env,
    buffer: BufferId,
    goal: &SaveGoal,
) -> Option<PathBuf> {
    let SaveGoal::Path { path, .. } = goal else {
        return None;
    };
    let own = buffers.get(buffer).and_then(|file| file.target());
    let path = path.absolute(&env.root);
    (own.map(FileTarget::as_path) != Some(path.as_path())).then_some(path)
}

/// Returns the path that one waiting step writes outside its buffer's file.
pub(in crate::session) fn step_path(
    buffers: &Buffers,
    env: &Env,
    buffer: BufferId,
    step: &SaveStep,
) -> Option<PathBuf> {
    match step {
        SaveStep::Format(_) => None,
        SaveStep::Write(_, goal) => other_path(buffers, env, buffer, goal),
    }
}

impl FileOps {
    /// Returns the buffers that a quit during the running save means to save,
    /// and that it cannot confirm.
    pub(in crate::session) fn buffers_of_the_quit(
        &self,
        buffers: &Buffers,
        env: &Env,
    ) -> BTreeSet<BufferId> {
        let mut saves = BTreeSet::new();
        if let Some(PendingFile::Save {
            buffer,
            run,
            goal,
            revision,
            ..
        }) = self.activity.pending()
        {
            // An edit after the write started is not part of the write.
            let holds_the_text = buffers
                .get(*buffer)
                .is_some_and(|file| file.text().revision() == *revision);
            if holds_the_text && writes_own_file(buffers, env, *buffer, goal) {
                saves.insert(*buffer);
            }
            saves.extend(run.iter().flat_map(|run| run.remaining.iter().copied()));
        }
        for write in &self.waiting.writes {
            match write {
                WaitingWrite::Buffer { buffer, step, .. } => {
                    let own = match step {
                        SaveStep::Format(_) => true,
                        SaveStep::Write(_, goal) => writes_own_file(buffers, env, *buffer, goal),
                    };
                    if own {
                        saves.insert(*buffer);
                    }
                }
                WaitingWrite::All { .. } => {
                    saves.extend(buffers.ids().into_iter().filter(|&id| {
                        buffers
                            .get(id)
                            .is_some_and(|file| file.is_modified() && file.target().is_some())
                    }));
                }
            }
        }
        if let Some(BlockingFile::CloseSave { buffer, .. }) = &self.waiting.blocking {
            saves.insert(*buffer);
        }
        saves
    }
}

#[cfg(test)]
#[path = "quit_tests.rs"]
mod tests;
