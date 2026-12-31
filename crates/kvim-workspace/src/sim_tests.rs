//! The seeded simulation of the save path against a real directory.
//!
//! One seed drives one run of edits, external writes, saves, and reloads of
//! one file, with a failure injected into some saves. The reference model is a
//! text, a recorded file identity, and the rule of the editor: a buffer counts
//! as saved only after a committed save of its current text. After every step
//! the simulator reads the disk and checks the invariants:
//!
//! - a committed save leaves exactly the saved text on disk, and the identity
//!   that it returns is the identity of that file;
//! - an unchanged outcome leaves the disk as it was before the save;
//! - an indeterminate outcome leaves the old text, the new text, or the first
//!   bytes of the new text of a write in place, never another content;
//! - a checked save of a file that changed on disk is a conflict and changes
//!   nothing, and a forced save writes;
//! - a buffer that counts as saved holds the text of the disk, unless the file
//!   changed on disk since.
//!
//! A failing run prints its seed. `KVIM_SIM_SEED=<seed>` replays one seed, and
//! `KVIM_SIM_SEEDS=<count>` explores the seeds 0 to `count - 1`. See
//! `docs/architecture.md`.

use std::fs;
use std::sync::Arc;

use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::{RngCore, SeedableRng};

use kvim_path::{WorktreeRelativePath, WorktreeRoot};
use kvim_settings::FileSettings;

use super::durable::{DurableOutcome, FailurePoint, clear_failure, inject_failure};
use super::file::{self, FileIdentity, FileTarget, SaveError, SaveIntent};
use super::temp::TempDir;

/// The seeds of one run of the suite. A seed that once failed stays here. The seeds
/// are fixed, so a failure replays (D-021).
const SEEDS: [u64; 16] = [
    1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233, 377, 610, 987, 1597,
];

/// The steps of one run. The seeds reach the states that the coverage checks
/// name, so the count rests on those states (D-021).
const STEPS_MAX: usize = 80;

/// The facts that a set of runs must reach.
#[derive(Debug, Default)]
struct Coverage {
    committed_atomic: usize,
    committed_in_place: usize,
    conflict: usize,
    forced_over_a_change: usize,
    indeterminate_after_rename: usize,
    indeterminate_partial: usize,
    indeterminate_sync: usize,
    directory_sync_unsupported: usize,
}

struct Simulation {
    seed: u64,
    rng: ChaCha8Rng,
    directory: TempDir,
    root: Arc<WorktreeRoot>,
    target: FileTarget,
    settings: FileSettings,
    /// The identity that the editor recorded at its last load or save.
    expected: Option<FileIdentity>,
    /// What the disk holds, as the model knows it.
    disk: String,
    /// The text of the buffer.
    text: String,
    /// Whether the buffer counts as saved.
    clean: bool,
    /// Whether another program wrote the file since the editor recorded it.
    external_since: bool,
    counter: usize,
    trace: Vec<String>,
    coverage: Coverage,
}

impl Simulation {
    fn new(seed: u64) -> Self {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let directory = TempDir::new("save-simulation");
        directory.write("main.rs", "v0\n");
        let root = Arc::new(WorktreeRoot::open(&directory.path).expect("the worktree exists"));
        let settings = FileSettings {
            atomic_save: rng.next_u64() % 3 != 0,
            ..FileSettings::default()
        };
        let relative = WorktreeRelativePath::new("main.rs").expect("the path is valid");
        let loaded = file::load(&root, &relative, &settings).expect("the file loads");
        Self {
            seed,
            rng,
            directory,
            root,
            target: loaded.target,
            settings,
            expected: loaded.identity,
            disk: "v0\n".to_owned(),
            text: "v0\n".to_owned(),
            clean: true,
            external_since: false,
            counter: 0,
            trace: Vec::new(),
            coverage: Coverage::default(),
        }
    }

    fn fail(&self, message: &str) -> ! {
        let tail: Vec<&String> = self.trace.iter().rev().take(12).rev().collect();
        panic!(
            "simulation seed {} failed: {message}\nlast steps: {tail:#?}",
            self.seed
        );
    }

    fn pick(&mut self, bound: usize) -> usize {
        usize::try_from(self.rng.next_u64() % bound as u64).unwrap()
    }

    fn read_disk(&self) -> String {
        fs::read_to_string(self.directory.join("main.rs")).expect("the file exists")
    }

    /// A content of a length that no earlier content had, so every write
    /// changes the size and no identity compares equal by accident.
    fn next_content(&mut self, label: &str) -> String {
        self.counter += 1;
        format!("{label}{}\n", "x".repeat(self.counter))
    }

    fn step(&mut self) {
        match self.pick(10) {
            0..=1 => self.edit(),
            2 => self.external_write(),
            3 => self.reload(),
            _ => self.save(),
        }
        self.check();
    }

    fn edit(&mut self) {
        self.text = self.next_content("edit");
        self.clean = false;
        self.trace
            .push(format!("edit -> {} bytes", self.text.len()));
    }

    fn external_write(&mut self) {
        let content = self.next_content("external");
        fs::write(self.directory.join("main.rs"), &content).expect("the file is writable");
        self.disk = content;
        self.external_since = true;
        self.trace.push("external write".to_owned());
    }

    fn reload(&mut self) {
        let relative = WorktreeRelativePath::new("main.rs").expect("the path is valid");
        let loaded = file::load(&self.root, &relative, &self.settings).expect("the file loads");
        self.text = loaded.text;
        self.expected = loaded.identity;
        self.disk.clone_from(&self.text);
        self.clean = true;
        self.external_since = false;
        self.trace.push("reload".to_owned());
    }

    fn save(&mut self) {
        let intent = if self.pick(4) == 0 {
            SaveIntent::Force
        } else {
            SaveIntent::Checked
        };
        let fault = match self.pick(5) {
            0 if self.settings.atomic_save => Some(FailurePoint::SaveAfterRename),
            0 => Some(FailurePoint::SaveDirectPartial),
            1 if !self.settings.atomic_save => Some(FailurePoint::SaveDirectSync),
            2 => Some(FailurePoint::SaveDirectorySyncUnsupported),
            _ => None,
        };
        let before = self.disk.clone();
        let content = self.text.clone();
        self.trace.push(format!(
            "save {intent:?} fault {fault:?} atomic {}",
            self.settings.atomic_save
        ));
        if let Some(point) = fault {
            inject_failure(point);
        }
        let outcome = file::save(
            &self.target,
            &content,
            self.expected,
            intent,
            &self.settings,
            Some(self.directory.path.as_path()),
        );
        // A failure that no step of the save reached must not fire later.
        clear_failure();
        let on_disk = self.read_disk();
        let changed = self.external_since;
        match outcome {
            DurableOutcome::Committed(saved) => {
                if changed && intent == SaveIntent::Checked {
                    self.fail("a checked save replaced a file that changed on disk");
                }
                if on_disk != content {
                    self.fail("a committed save left another content on disk");
                }
                let observed = file::identity(&self.target).expect("the file is readable");
                if observed != Some(saved.identity) {
                    self.fail("a committed save returned an identity that is not the file's");
                }
                if self.settings.atomic_save {
                    self.coverage.committed_atomic += 1;
                } else {
                    self.coverage.committed_in_place += 1;
                }
                if changed {
                    self.coverage.forced_over_a_change += 1;
                }
                if fault == Some(FailurePoint::SaveDirectorySyncUnsupported) {
                    self.coverage.directory_sync_unsupported += 1;
                }
                self.expected = Some(saved.identity);
                self.disk = content;
                self.clean = true;
                self.external_since = false;
            }
            DurableOutcome::Unchanged(error) => {
                if on_disk != before {
                    self.fail("an unchanged outcome changed the file");
                }
                match error {
                    SaveError::Conflict { .. } => {
                        if !(changed && intent == SaveIntent::Checked) {
                            self.fail("a save reported a conflict for a file that did not change");
                        }
                        self.coverage.conflict += 1;
                    }
                    other => self.fail(&format!("an unexpected refusal: {other:?}")),
                }
            }
            DurableOutcome::Indeterminate(_) => {
                let partial = content.get(..1).unwrap_or_default();
                if on_disk != before && on_disk != content && on_disk != partial {
                    self.fail("an indeterminate save left a content that is none of its three");
                }
                match fault {
                    Some(FailurePoint::SaveAfterRename) => {
                        self.coverage.indeterminate_after_rename += 1;
                    }
                    Some(FailurePoint::SaveDirectPartial) => {
                        self.coverage.indeterminate_partial += 1;
                    }
                    Some(FailurePoint::SaveDirectSync) => {
                        self.coverage.indeterminate_sync += 1;
                    }
                    _ => self.fail("a save was indeterminate without an injected failure"),
                }
                // The editor does not count the buffer as saved, and it reads
                // the file again before the next save.
                self.clean = false;
                self.disk = on_disk;
                self.expected = file::identity(&self.target).expect("the file is readable");
                self.external_since = false;
            }
        }
    }

    /// The invariants that hold after every step.
    fn check(&self) {
        let on_disk = self.read_disk();
        if on_disk != self.disk {
            self.fail("the disk differs from the model");
        }
        if self.clean && !self.external_since && on_disk != self.text {
            self.fail("a buffer counts as saved but differs from its file");
        }
    }
}

fn run(seed: u64, coverage: &mut Coverage) -> Vec<String> {
    let mut simulation = Simulation::new(seed);
    for _ in 0..STEPS_MAX {
        simulation.step();
    }
    let found = &simulation.coverage;
    coverage.committed_atomic += found.committed_atomic;
    coverage.committed_in_place += found.committed_in_place;
    coverage.conflict += found.conflict;
    coverage.forced_over_a_change += found.forced_over_a_change;
    coverage.indeterminate_after_rename += found.indeterminate_after_rename;
    coverage.indeterminate_partial += found.indeterminate_partial;
    coverage.indeterminate_sync += found.indeterminate_sync;
    coverage.directory_sync_unsupported += found.directory_sync_unsupported;
    simulation.trace
}

fn seeds() -> Vec<u64> {
    if let Some(seed) = std::env::var("KVIM_SIM_SEED")
        .ok()
        .and_then(|text| text.parse().ok())
    {
        return vec![seed];
    }
    if let Some(count) = std::env::var("KVIM_SIM_SEEDS")
        .ok()
        .and_then(|text| text.parse::<u64>().ok())
    {
        return (0..count).collect();
    }
    SEEDS.to_vec()
}

#[test]
fn the_save_path_keeps_its_invariants_under_every_seed() {
    let mut coverage = Coverage::default();
    for seed in seeds() {
        let _ = run(seed, &mut coverage);
    }
    assert!(
        coverage.committed_atomic > 0,
        "no atomic save committed: {coverage:?}"
    );
    assert!(
        coverage.committed_in_place > 0,
        "no save in place committed: {coverage:?}"
    );
    assert!(
        coverage.conflict > 0,
        "no save met a conflict: {coverage:?}"
    );
    assert!(
        coverage.forced_over_a_change > 0,
        "no forced save replaced a change: {coverage:?}"
    );
    assert!(
        coverage.indeterminate_after_rename > 0,
        "no save failed after the rename: {coverage:?}"
    );
    assert!(
        coverage.indeterminate_partial > 0,
        "no save in place stopped part way: {coverage:?}"
    );
    assert!(
        coverage.indeterminate_sync > 0,
        "no save in place failed to sync: {coverage:?}"
    );
    assert!(
        coverage.directory_sync_unsupported > 0,
        "no save met a file system without a directory sync: {coverage:?}"
    );
}

#[test]
fn one_seed_replays_the_same_run() {
    let mut first = Coverage::default();
    let mut second = Coverage::default();
    let trace = run(SEEDS[0], &mut first);
    let replay = run(SEEDS[0], &mut second);
    assert_eq!(trace, replay, "the seed {} replays differently", SEEDS[0]);
    assert!(trace.len() >= STEPS_MAX, "the run took its steps");
}
