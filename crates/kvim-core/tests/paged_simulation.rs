//! The seeded simulation of the paged storage against the rope.
//!
//! One seed drives one run: a file of a few pages, a load that reaches it page
//! by page, and edits, undo, and redo between the pages. The world is the page
//! source, which the simulator owns. Its fault is a page that is not resident.
//!
//! The reference model is a plain string for each undo state, with the rule of
//! `docs/large-files.md`: the text is the edited part and then the rest of the
//! loaded file. After the load, a rope takes the same edits, and each position
//! conversion of both storages is compared. After every step the simulator
//! checks the invariants:
//!
//! - the paged text is the text of the model, with the same byte, character,
//!   and line counts;
//! - after the load, each conversion and each line agrees with the rope;
//! - an edit is accepted or rejected as the model says;
//! - a read or an edit that fails with `NotResident` changes nothing;
//! - a snapshot keeps the text of its state.
//!
//! A failing run prints its seed. `KVIM_SIM_SEED=<seed>` replays one seed, and
//! `KVIM_SIM_SEEDS=<count>` explores the seeds 0 to `count - 1`. See
//! `docs/architecture.md`.
#![allow(clippy::absolute_paths, missing_docs)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::{RngCore, SeedableRng};

use kvim_core::{
    BufferBytesMax, CharPosition, CharRange, EditError, EditTransaction, LineEnding, MemoryPages,
    NotResident, PAGE_BYTES, PageIndex, PageNumber, PageSource, PagedEditError, PagedText,
    TextBuffer, TextChange, TextRead,
};

/// The seeds of one run of the suite. A seed that once failed stays here. The
/// seeds are fixed, so a failure replays (D-021).
const SEEDS: [u64; 16] = [
    1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233, 377, 610, 987, 1597,
];

/// The steps of one run. The seeds reach the states that the coverage checks
/// name, so the count rests on those states (D-021).
const STEPS_MAX: usize = 60;

/// The pages of the file of one run, at most. Structure: a first page, an
/// inner page, and a short last page are the three kinds of a page.
const FILE_PAGES_MAX: usize = 3;

/// The positions that one step compares with the rope. Structure: one sample
/// for each conversion; the steps of all seeds spread them over the text.
const SAMPLES: usize = 3;

/// The facts that a set of runs must reach.
#[derive(Debug, Default)]
struct Coverage {
    page_splits_a_character: usize,
    page_splits_a_line_ending: usize,
    not_resident_edit: usize,
    not_resident_read: usize,
    missing_final_terminator: usize,
    loading_end: usize,
    edit_during_the_load: usize,
    tail_taken_during_the_load: usize,
    undo_across_growth: usize,
    several_changes: usize,
    insert_above_one_page: usize,
    undo: usize,
    redo: usize,
    added_final_ending: usize,
}

/// The page source of the simulated world. While `absent` is set, no page is
/// resident.
#[derive(Debug)]
struct World {
    pages: MemoryPages,
    absent: AtomicBool,
}

impl PageSource for World {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        if self.absent.load(Ordering::Relaxed) {
            return Err(NotResident);
        }
        self.pages.page(page)
    }
}

/// One undo state of the model.
#[derive(Clone, Debug)]
struct ModelState {
    body: String,
    /// The file offset behind which the rest of the file follows the body.
    tail_start: usize,
    open: bool,
    /// The loaded pages when the state was made.
    made_at_pages: usize,
}

struct Simulation {
    seed: u64,
    rng: ChaCha8Rng,
    /// The random numbers of the comparisons, so a change of the checks moves
    /// no step of the run.
    check_rng: ChaCha8Rng,
    file: String,
    ending: &'static str,
    world: Arc<World>,
    paged: PagedText,
    loaded_pages: usize,
    loading: bool,
    states: Vec<ModelState>,
    at: usize,
    /// The rope of the present text, after the load, with the undo and redo
    /// steps that it shares with the paged text.
    rope: Option<(TextBuffer, usize, usize)>,
    trace: Vec<String>,
    coverage: Coverage,
}

fn pick(rng: &mut ChaCha8Rng, bound: usize) -> usize {
    usize::try_from(rng.next_u64() % bound as u64).unwrap()
}

/// Random text with each kind of line end and each character width.
fn random_text(rng: &mut ChaCha8Rng, bytes: usize) -> String {
    const PARTS: [&str; 12] = [
        "a",
        "b",
        " ",
        "word",
        "\n",
        "\n",
        "\r\n",
        "\r",
        "\u{e9}",
        "\u{20ac}",
        "\u{1f600}",
        "\t",
    ];
    let mut text = String::with_capacity(bytes + 8);
    // Some runs hold long lines, which cross a page.
    let long_lines = pick(rng, 3) == 0;
    while text.len() < bytes {
        let part = PARTS[pick(rng, PARTS.len())];
        if long_lines && part.ends_with('\n') && pick(rng, 400) != 0 {
            continue;
        }
        text.push_str(part);
    }
    text
}

impl Simulation {
    fn new(seed: u64) -> Self {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let check_rng = ChaCha8Rng::seed_from_u64(rng.next_u64());
        let pages = 1 + pick(&mut rng, FILE_PAGES_MAX);
        let bytes = (pages - 1) * PAGE_BYTES + 1 + pick(&mut rng, PAGE_BYTES);
        let mut file = random_text(&mut rng, bytes);
        if pick(&mut rng, 2) == 0 {
            file.push('\n');
        }
        // Half of the runs end a line exactly across each page edge.
        if pick(&mut rng, 2) == 0 {
            let mut bytes = file.into_bytes();
            for edge in (PAGE_BYTES..bytes.len()).step_by(PAGE_BYTES) {
                if bytes[edge - 1].is_ascii() && bytes[edge].is_ascii() {
                    bytes[edge - 1..=edge].copy_from_slice(b"\r\n");
                }
            }
            file = String::from_utf8(bytes).expect("ASCII replaced ASCII");
        }
        let ending = LineEnding::detect(&file);
        let memory = MemoryPages::new(file.as_bytes());
        let summaries = memory.summaries();
        let mut index = PageIndex::new();
        index
            .extend(PageNumber::new(0), [summaries[0]])
            .expect("the first page starts the index");
        let world = Arc::new(World {
            pages: memory,
            absent: AtomicBool::new(false),
        });
        let paged = PagedText::new(index, Arc::clone(&world) as _, ending);
        let mut coverage = Coverage::default();
        for edge in (PAGE_BYTES..file.len()).step_by(PAGE_BYTES) {
            coverage.page_splits_a_character += usize::from(!file.is_char_boundary(edge));
            coverage.page_splits_a_line_ending +=
                usize::from(&file.as_bytes()[edge - 1..=edge] == b"\r\n");
        }
        Self {
            seed,
            rng,
            check_rng,
            file,
            ending: ending.as_str(),
            world,
            paged,
            loaded_pages: 1,
            loading: true,
            states: vec![ModelState {
                body: String::new(),
                tail_start: 0,
                open: true,
                made_at_pages: 1,
            }],
            at: 0,
            rope: None,
            trace: Vec::new(),
            coverage,
        }
    }

    fn fail(&self, message: &str) -> ! {
        let tail: Vec<&String> = self.trace.iter().rev().take(12).rev().collect();
        panic!(
            "simulation seed {} failed: {message}\nlast steps: {tail:#?}",
            self.seed
        );
    }

    fn check(&self, holds: bool, message: &str) {
        if !holds {
            self.fail(message);
        }
    }

    /// The end of the loaded text: the loaded pages without a cut character.
    fn visible_end(&self) -> usize {
        let mut end = (self.loaded_pages * PAGE_BYTES).min(self.file.len());
        while !self.file.is_char_boundary(end) {
            end -= 1;
        }
        end
    }

    /// The part of the file that follows the body of one state.
    fn tail_of(&self, state: &ModelState) -> String {
        if !state.open {
            return String::new();
        }
        let mut tail = self.file[state.tail_start..self.visible_end()].to_owned();
        if !self.loading && !self.file.ends_with('\n') {
            tail.push_str(self.ending);
        }
        tail
    }

    fn model_text(&self) -> String {
        let state = &self.states[self.at];
        format!("{}{}", state.body, self.tail_of(state))
    }

    fn position(&self, chars: usize) -> CharPosition {
        match self.paged.char_position(chars) {
            Ok(position) => position,
            Err(error) => self.fail(&format!("position {chars} is rejected: {error}")),
        }
    }

    /// Builds a random transaction over a text of `len` characters.
    fn random_edit(&mut self, len: usize) -> (EditTransaction, Vec<(usize, usize, String)>) {
        let count = if pick(&mut self.rng, 4) == 0 {
            2 + pick(&mut self.rng, 2)
        } else {
            1
        };
        // Sorted cut points give ascending ranges that do not overlap.
        let mut cuts: Vec<usize> = (0..2 * count)
            .map(|_| match pick(&mut self.rng, 8) {
                0 => len,
                1 => len.saturating_sub(pick(&mut self.rng, 4)),
                2 => pick(&mut self.rng, 4).min(len),
                _ => pick(&mut self.rng, len + 1),
            })
            .collect();
        cuts.sort_unstable();
        let mut parts = Vec::new();
        for pair in cuts.chunks(2) {
            // A range covers 300 characters at most, so the text keeps its size.
            let start = pair[0].max(pair[1].saturating_sub(300));
            if parts.last().is_some_and(|(_, end, _)| *end > start) {
                continue;
            }
            let text = match pick(&mut self.rng, 40) {
                0 => {
                    self.coverage.insert_above_one_page += 1;
                    random_text(&mut self.rng, PAGE_BYTES + 100)
                }
                1..=8 => String::new(),
                9..=16 => "\n".to_owned(),
                _ => {
                    let bytes = pick(&mut self.rng, 40);
                    random_text(&mut self.rng, bytes)
                }
            };
            if start == pair[1] && text.is_empty() {
                continue;
            }
            parts.push((start, pair[1], text));
        }
        if parts.is_empty() {
            parts.push((0, 0, "x".to_owned()));
        }
        let changes = parts
            .iter()
            .map(|(start, end, text)| {
                let range = CharRange::new(self.position(*start), self.position(*end))
                    .expect("the cut points ascend");
                TextChange::replace(range, text.clone())
            })
            .collect();
        let cursor = pick(&mut self.rng, len + 1);
        let cursor = self.position(cursor);
        let transaction =
            EditTransaction::new(cursor, changes).expect("the ranges ascend and do not overlap");
        (transaction, parts)
    }

    fn edit(&mut self, with_fault: bool) {
        let before = self.model_text();
        let len = before.chars().count();
        let (transaction, parts) = self.random_edit(len);
        let shape: Vec<(usize, usize, usize)> = parts
            .iter()
            .map(|(start, end, text)| (*start, *end, text.len()))
            .collect();
        self.trace
            .push(format!("edit {shape:?} fault={with_fault}"));
        let last_end = parts.last().map_or(0, |(_, end, _)| *end);

        // The model applies the changes to a plain string.
        let mut state = self.states[self.at].clone();
        let mut took_tail = false;
        if last_end > state.body.chars().count() {
            state.body.push_str(&self.tail_of(&state));
            took_tail = true;
            if self.loading {
                state.tail_start = self.visible_end();
            } else {
                state.open = false;
            }
        }
        let byte_of = |text: &str, chars: usize| {
            text.char_indices()
                .nth(chars)
                .map_or(text.len(), |(byte, _)| byte)
        };
        for (start, end, text) in parts.iter().rev() {
            let range = byte_of(&state.body, *start)..byte_of(&state.body, *end);
            state.body.replace_range(range, text);
        }
        state.made_at_pages = self.loaded_pages;
        let after = format!("{}{}", state.body, self.tail_of(&state));
        let expected = if self.loading {
            (last_end == len).then_some(PagedEditError::LoadingEnd)
        } else {
            (!after.ends_with('\n'))
                .then_some(PagedEditError::Edit(EditError::MissingFinalLineTerminator))
        };

        let snapshot = self.paged.snapshot(Arc::clone(&self.world) as _);
        let revision = self.paged.revision();
        if with_fault {
            self.world.absent.store(true, Ordering::Relaxed);
            let result = self.paged.apply(&transaction);
            self.world.absent.store(false, Ordering::Relaxed);
            if result == Err(NotResident) {
                self.coverage.not_resident_edit += 1;
                self.check(
                    self.paged.revision() == revision,
                    "a failed edit moved the revision",
                );
                self.check(
                    self.paged.text().as_deref() == Ok(&before),
                    "a failed edit changed the text",
                );
                return;
            }
            self.finish_edit(
                result,
                expected,
                &transaction,
                state,
                took_tail,
                parts.len(),
            );
        } else {
            let result = self.paged.apply(&transaction);
            self.finish_edit(
                result,
                expected,
                &transaction,
                state,
                took_tail,
                parts.len(),
            );
        }
        self.check(
            snapshot.text().as_deref() == Ok(&before),
            "a snapshot lost the text of its state",
        );
    }

    fn finish_edit(
        &mut self,
        result: TextRead<Result<kvim_core::BufferVersion, PagedEditError>>,
        expected: Option<PagedEditError>,
        transaction: &EditTransaction,
        state: ModelState,
        took_tail: bool,
        changes: usize,
    ) {
        let rejected = match result {
            Ok(result) => result.err(),
            Err(NotResident) => self.fail("an edit over resident pages was not resident"),
        };
        if rejected != expected {
            self.fail(&format!(
                "the edit gave {rejected:?}; the model says {expected:?}"
            ));
        }
        match rejected {
            Some(PagedEditError::LoadingEnd) => self.coverage.loading_end += 1,
            Some(_) => self.coverage.missing_final_terminator += 1,
            None => {
                self.states.truncate(self.at + 1);
                self.states.push(state);
                self.at += 1;
                self.coverage.edit_during_the_load += usize::from(self.loading);
                self.coverage.tail_taken_during_the_load += usize::from(self.loading && took_tail);
                self.coverage.several_changes += usize::from(changes > 1);
                if let Some((rope, undo, redo)) = &mut self.rope {
                    if rope.apply(transaction.clone()).is_err() {
                        self.fail("the rope rejected an edit that the paged text took");
                    }
                    *undo += 1;
                    *redo = 0;
                }
            }
        }
        if let (Some(_), Some((rope, ..))) = (rejected, &self.rope) {
            let rope_result = rope.clone().apply(transaction.clone());
            self.check(rope_result.is_err(), "the rope took a rejected edit");
        }
    }

    fn undo(&mut self) {
        self.trace.push("undo".to_owned());
        let cursor = self.paged.undo();
        self.check(
            cursor.is_some() == (self.at > 0),
            "undo and the model differ",
        );
        if cursor.is_none() {
            return;
        }
        self.at -= 1;
        self.coverage.undo += 1;
        self.coverage.undo_across_growth +=
            usize::from(self.states[self.at].made_at_pages < self.loaded_pages);
        match &mut self.rope {
            Some((rope, undo, redo)) if *undo > 0 => {
                let rope_cursor = rope.undo();
                *undo -= 1;
                *redo += 1;
                self.check(rope_cursor == cursor, "the undo cursors differ");
            }
            // The step is older than the rope, so the rope starts again.
            Some(_) => self.rope = Some((self.fresh_rope(), 0, 0)),
            None => {}
        }
    }

    fn redo(&mut self) {
        self.trace.push("redo".to_owned());
        let cursor = self.paged.redo();
        let possible = self.at + 1 < self.states.len();
        self.check(cursor.is_some() == possible, "redo and the model differ");
        if cursor.is_none() {
            return;
        }
        self.at += 1;
        self.coverage.redo += 1;
        match &mut self.rope {
            Some((rope, undo, redo)) if *redo > 0 => {
                let rope_cursor = rope.redo();
                *undo += 1;
                *redo -= 1;
                self.check(rope_cursor == cursor, "the redo cursors differ");
            }
            Some(_) => self.rope = Some((self.fresh_rope(), 0, 0)),
            None => {}
        }
    }

    fn fresh_rope(&self) -> TextBuffer {
        TextBuffer::from_text(&self.model_text(), BufferBytesMax::default())
            .expect("the simulated text is small")
    }

    /// Loads the next page, or ends the load behind the last page.
    fn grow(&mut self) {
        let summaries = self.world.pages.summaries();
        if self.loaded_pages < summaries.len() {
            self.trace.push(format!("load page {}", self.loaded_pages));
            let first = PageNumber::new(self.loaded_pages as u64);
            if let Err(error) = self
                .paged
                .extend_index(first, [summaries[self.loaded_pages]])
            {
                self.fail(&format!("the index refused the next page: {error}"));
            }
            self.loaded_pages += 1;
        } else {
            self.trace.push("finish the load".to_owned());
            self.paged.finish_load();
            self.loading = false;
            self.coverage.added_final_ending += usize::from(!self.file.ends_with('\n'));
            self.rope = Some((self.fresh_rope(), 0, 0));
        }
    }

    fn step(&mut self) {
        match pick(&mut self.rng, 20) {
            0..=8 => self.edit(false),
            9..=10 => self.edit(true),
            11..=13 => self.undo(),
            14..=15 => self.redo(),
            _ if self.loading => self.grow(),
            _ => self.edit(false),
        }
        self.check_invariants();
    }

    fn check_invariants(&mut self) {
        let text = self.model_text();
        self.check(
            self.paged.text().as_deref() == Ok(&text),
            "the texts differ",
        );
        self.check(
            self.paged.len_bytes() == text.len(),
            "the byte counts differ",
        );
        self.check(
            self.paged.len_chars() == text.chars().count(),
            "the character counts differ",
        );
        let lines = text.matches('\n').count() + usize::from(!text.ends_with('\n'));
        self.check(self.paged.line_count() == lines, "the line counts differ");

        // A read without its pages fails or gives the same value, and changes nothing.
        let middle = self.position(text.chars().count() / 2);
        self.world.absent.store(true, Ordering::Relaxed);
        let absent = self.paged.char_to_byte(middle);
        self.world.absent.store(false, Ordering::Relaxed);
        let present = self.paged.char_to_byte(middle);
        match absent {
            Err(NotResident) => self.coverage.not_resident_read += 1,
            Ok(_) => self.check(absent == present, "a read changed without its pages"),
        }

        let Some((rope, ..)) = &self.rope else {
            return;
        };
        let rope = rope.clone();
        self.check(rope.to_string() == text, "the rope and the model differ");
        for _ in 0..SAMPLES {
            let chars = pick(&mut self.check_rng, rope.len_chars() + 1);
            let position = self.position(chars);
            let byte = rope.char_to_byte(position).expect("a rope converts");
            self.check(
                self.paged.char_to_byte(position) == Ok(byte),
                "char_to_byte differs",
            );
            self.check(
                self.paged.byte_to_char(byte) == Ok(position),
                "byte_to_char differs",
            );
            let line = rope.char_to_line(position).expect("a rope converts");
            self.check(
                self.paged.char_to_line(position) == Ok(line),
                "char_to_line differs",
            );

            let offset = pick(&mut self.check_rng, rope.len_bytes() + 2);
            self.check(
                self.paged.byte_offset(offset) == rope.byte_offset(offset),
                "byte_offset differs",
            );

            let line = pick(&mut self.check_rng, rope.line_count());
            let line = rope.line_index(line).expect("the line exists");
            self.check(
                self.paged.line_index(line.get()) == Ok(line),
                "line_index differs",
            );
            self.check(
                self.paged.line_start(line) == rope.line_start(line),
                "line_start differs",
            );
            self.check(
                self.paged.line_text(line) == rope.line_text(line),
                "line_text differs",
            );
            self.check(
                self.paged.line_len_chars(line) == rope.line_len_chars(line),
                "line_len_chars differs",
            );
            let start = rope.line_start(line).expect("a rope converts");
            self.check(
                self.paged.char_to_column(start) == rope.char_to_column(start),
                "char_to_column differs",
            );

            let end = (chars + pick(&mut self.check_rng, 200)).min(rope.len_chars());
            let range = CharRange::new(position, self.position(end)).expect("the range ascends");
            self.check(
                self.paged.range_text(range) == rope.range_text(range),
                "range_text differs",
            );
        }
    }
}

/// Runs one seed and returns its step trace.
fn run(seed: u64, coverage: &mut Coverage) -> Vec<String> {
    let mut simulation = Simulation::new(seed);
    simulation.check_invariants();
    for _ in 0..STEPS_MAX {
        simulation.step();
    }
    // Every run ends its load, so each seed compares with the rope.
    while simulation.loading {
        simulation.grow();
        simulation.check_invariants();
    }
    for _ in 0..STEPS_MAX {
        simulation.step();
    }
    let found = &simulation.coverage;
    for (total, count) in [
        (
            &mut coverage.page_splits_a_character,
            found.page_splits_a_character,
        ),
        (
            &mut coverage.page_splits_a_line_ending,
            found.page_splits_a_line_ending,
        ),
        (&mut coverage.not_resident_edit, found.not_resident_edit),
        (&mut coverage.not_resident_read, found.not_resident_read),
        (
            &mut coverage.missing_final_terminator,
            found.missing_final_terminator,
        ),
        (&mut coverage.loading_end, found.loading_end),
        (
            &mut coverage.edit_during_the_load,
            found.edit_during_the_load,
        ),
        (
            &mut coverage.tail_taken_during_the_load,
            found.tail_taken_during_the_load,
        ),
        (&mut coverage.undo_across_growth, found.undo_across_growth),
        (&mut coverage.several_changes, found.several_changes),
        (
            &mut coverage.insert_above_one_page,
            found.insert_above_one_page,
        ),
        (&mut coverage.undo, found.undo),
        (&mut coverage.redo, found.redo),
        (&mut coverage.added_final_ending, found.added_final_ending),
    ] {
        *total += count;
    }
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
fn the_paged_storage_agrees_with_the_rope_under_every_seed() {
    let mut coverage = Coverage::default();
    for seed in seeds() {
        let _ = run(seed, &mut coverage);
    }
    for (count, state) in [
        (
            coverage.page_splits_a_character,
            "no page split a character",
        ),
        (
            coverage.page_splits_a_line_ending,
            "no page split a line ending",
        ),
        (
            coverage.not_resident_edit,
            "no edit met a page that is not resident",
        ),
        (
            coverage.not_resident_read,
            "no read met a page that is not resident",
        ),
        (
            coverage.missing_final_terminator,
            "no edit removed the final terminator",
        ),
        (
            coverage.loading_end,
            "no edit touched the end of a running load",
        ),
        (coverage.edit_during_the_load, "no edit ran during the load"),
        (
            coverage.tail_taken_during_the_load,
            "no edit reached into the tail of a load",
        ),
        (
            coverage.undo_across_growth,
            "no undo reached a state older than a page",
        ),
        (
            coverage.several_changes,
            "no transaction held several changes",
        ),
        (
            coverage.insert_above_one_page,
            "no insert was larger than one page",
        ),
        (coverage.undo, "no undo ran"),
        (coverage.redo, "no redo ran"),
        (
            coverage.added_final_ending,
            "no file lacked its final line ending",
        ),
    ] {
        assert!(count > 0, "{state}: {coverage:?}");
    }
}

#[test]
fn one_seed_replays_the_same_run() {
    let mut first = Coverage::default();
    let mut second = Coverage::default();
    let trace = run(SEEDS[0], &mut first);
    let replay = run(SEEDS[0], &mut second);
    assert_eq!(trace, replay, "the seed {} replays differently", SEEDS[0]);
    assert!(trace.len() >= 2 * STEPS_MAX, "the run took its steps");
}
