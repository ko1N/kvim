//! The expected places come from Neovim 0.12.7: `vim.diagnostic.set` on the
//! same text, the same edit, and then the extmark of the diagnostic. Neovim
//! leaves the end of an invalid extmark in front of its start after some
//! replacements. kvim then puts both at the start.

use kvim_core::{BufferBytesMax, CharRange, EditTransaction, TextChange, UndoStepId};
use kvim_language::DiagnosticSeverity;

use super::*;

const TEXT: &str = "zero\none two three\ntwo\nthree\n";

/// One text and the findings of one server for it.
struct Edited {
    text: TextBuffer,
    findings: MovedFindings,
    step: Option<UndoStepId>,
}

impl Edited {
    /// Marks each `(line, column, line, column)` of `text` with one finding.
    fn new(text: &str, spans: &[(u32, u32, u32, u32)]) -> Self {
        let diagnostics: Vec<Diagnostic> = spans
            .iter()
            .map(|&(line, column, end_line, end_column)| Diagnostic {
                span: SourceSpan::new(
                    DocumentPosition::new(line, column),
                    DocumentPosition::new(end_line, end_column),
                ),
                severity: DiagnosticSeverity::Error,
                message: "finding".to_owned(),
                source: "server".to_owned(),
            })
            .collect();
        Self {
            text: TextBuffer::from_text(text, BufferBytesMax::default()).expect("the text fits"),
            findings: MovedFindings::reported(&diagnostics),
            step: None,
        }
    }

    /// The finding of "two" in the second line of [`TEXT`].
    fn word() -> Self {
        Self::new(TEXT, &[(1, 4, 1, 7)])
    }

    fn follow(&mut self, before: &TextBuffer) {
        let crossed = self.text.history_move().expect("the text changed");
        self.findings.follow(
            &Replaced::by_last_change(before, &self.text).unwrap(),
            crossed,
        );
    }

    fn transaction(&self, start: usize, end: usize, new: &str) -> EditTransaction {
        let at = |position| self.text.char_position(position).expect("inside the text");
        let range = CharRange::new(at(start), at(end)).expect("the range ascends");
        EditTransaction::single(at(start), TextChange::replace(range, new))
    }

    /// Replaces the characters `start..end` as one undo step.
    fn replace(&mut self, start: usize, end: usize, new: &str) -> &mut Self {
        let before = self.text.snapshot();
        let transaction = self.transaction(start, end, new);
        self.text.apply(transaction).expect("the edit fits");
        self.step = None;
        self.follow(&before);
        self
    }

    /// Replaces the characters `start..end` inside one open undo step, as
    /// typing in Insert mode does.
    fn typed(&mut self, start: usize, end: usize, new: &str) -> &mut Self {
        let before = self.text.snapshot();
        let transaction = self.transaction(start, end, new);
        self.step = Some(
            self.text
                .apply_step(transaction, self.step)
                .expect("the edit fits"),
        );
        self.follow(&before);
        self
    }

    fn undo(&mut self) -> &mut Self {
        let before = self.text.snapshot();
        self.text.undo().expect("the history holds a step");
        self.follow(&before);
        self
    }

    fn redo(&mut self) -> &mut Self {
        let before = self.text.snapshot();
        self.text.redo().expect("the history holds a step");
        self.follow(&before);
        self
    }

    /// Returns each finding as `(line, column, line, column, text)`.
    fn places(&self) -> Vec<(u32, u32, u32, u32, MarkedText)> {
        self.findings
            .list()
            .iter()
            .map(|finding| {
                let span = finding.diagnostic.span;
                (
                    span.start.line,
                    span.start.byte_column,
                    span.end.line,
                    span.end.byte_column,
                    finding.text,
                )
            })
            .collect()
    }

    /// Checks the place after the edit, after its undo, and after its redo.
    fn expect(&mut self, name: &str, place: (u32, u32, u32, u32, MarkedText)) {
        let reported = [(1, 4, 1, 7, Held)];
        assert_eq!(self.places(), [place], "{name}");
        assert_eq!(self.undo().places(), reported, "{name}, undone");
        assert_eq!(self.redo().places(), [place], "{name}, done again");
        assert_eq!(self.undo().places(), reported, "{name}, undone twice");
    }
}

use MarkedText::{Held, Removed};

#[test]
fn a_line_above_a_finding_moves_it_and_undo_moves_it_back() {
    Edited::word()
        .replace(0, 0, "new\n")
        .expect("a line arrives above", (2, 4, 2, 7, Held));
    Edited::word()
        .replace(0, 5, "")
        .expect("the line above leaves", (0, 4, 0, 7, Held));
    // The line break in front of the line goes, as `J` on the first line does.
    Edited::word()
        .replace(4, 5, " ")
        .expect("the line above joins", (0, 9, 0, 12, Held));
    Edited::word()
        .replace(18, 18, "\n")
        .expect("a line arrives below", (1, 4, 1, 7, Held));
}

#[test]
fn an_edit_in_the_line_of_a_finding_moves_it_as_an_extmark_moves() {
    let cases = [
        ("text arrives in front", 5, 5, "ab", (1, 6, 1, 9, Held)),
        ("text arrives at the start", 9, 9, "x", (1, 5, 1, 8, Held)),
        ("text arrives inside", 10, 10, "x", (1, 4, 1, 8, Held)),
        ("text arrives at the end", 12, 12, "x", (1, 4, 1, 7, Held)),
        ("a character inside goes", 10, 11, "", (1, 4, 1, 6, Held)),
        ("text over the start goes", 8, 11, "", (1, 3, 1, 4, Held)),
        ("text in front goes", 7, 9, "", (1, 2, 1, 5, Held)),
        ("text behind goes", 12, 14, "", (1, 4, 1, 7, Held)),
        (
            "the first character changes",
            9,
            10,
            "X",
            (1, 5, 1, 7, Held),
        ),
        (
            "the last character changes",
            11,
            12,
            "X",
            (1, 4, 1, 6, Held),
        ),
        (
            "text over the start changes",
            8,
            11,
            "XY",
            (1, 5, 1, 6, Held),
        ),
        (
            "text over the end changes",
            11,
            14,
            "XY",
            (1, 4, 1, 6, Held),
        ),
        ("the line breaks in front", 7, 7, "\n", (2, 2, 2, 5, Held)),
        ("the line breaks inside", 10, 10, "\n", (1, 4, 2, 2, Held)),
    ];
    for (name, start, end, new, place) in cases {
        Edited::word().replace(start, end, new).expect(name, place);
    }
}

#[test]
fn a_finding_whose_text_goes_stays_at_that_place_and_undo_restores_it() {
    let cases = [
        ("the marked text goes", 9, 12, "", (1, 4, 1, 4, Removed)),
        ("more than the text goes", 8, 13, "", (1, 3, 1, 3, Removed)),
        ("the line goes", 5, 19, "", (1, 0, 1, 0, Removed)),
        ("two lines go", 0, 19, "", (0, 0, 0, 0, Removed)),
        (
            "the marked text changes",
            9,
            12,
            "ab",
            (1, 6, 1, 6, Removed),
        ),
        ("the line changes", 5, 18, "new", (1, 3, 1, 3, Removed)),
    ];
    for (name, start, end, new, place) in cases {
        Edited::word().replace(start, end, new).expect(name, place);
    }
}

#[test]
fn a_finding_of_several_lines_shrinks_with_its_lines() {
    let lines = || Edited::new(TEXT, &[(0, 1, 2, 3)]);
    assert_eq!(lines().replace(0, 5, "").places(), [(0, 0, 1, 3, Held)]);
    assert_eq!(lines().replace(5, 19, "").places(), [(0, 1, 1, 3, Held)]);
    assert_eq!(lines().replace(0, 23, "").places(), [(0, 0, 0, 0, Removed)]);
    assert_eq!(
        lines().replace(5, 19, "").undo().places(),
        [(0, 1, 2, 3, Held)]
    );
}

#[test]
fn each_undo_step_restores_the_places_below_it() {
    let mut edited = Edited::word();
    // `dd` on the line of the finding, and `dd` again on the line that follows.
    edited.replace(5, 19, "").replace(5, 9, "");
    assert_eq!(edited.places(), [(1, 0, 1, 0, Removed)]);
    assert_eq!(edited.undo().places(), [(1, 0, 1, 0, Removed)]);
    assert_eq!(edited.undo().places(), [(1, 4, 1, 7, Held)]);
    assert_eq!(edited.redo().places(), [(1, 0, 1, 0, Removed)]);
    assert_eq!(edited.redo().places(), [(1, 0, 1, 0, Removed)]);
    // A new edit ends the redo steps, and its own undo still works.
    edited.undo().undo().replace(0, 0, "\n");
    assert_eq!(edited.places(), [(2, 4, 2, 7, Held)]);
    assert_eq!(edited.undo().places(), [(1, 4, 1, 7, Held)]);
}

#[test]
fn one_undo_of_typed_text_restores_the_place_below_the_first_key() {
    let mut edited = Edited::word();
    // The keys are `A`, three backspaces over "ree", and then "two" removed
    // one character at a time, so no single change holds the complete text.
    for end in (10..=18).rev() {
        edited.typed(end - 1, end, "");
    }
    assert_eq!(edited.places(), [(1, 4, 1, 4, Removed)]);
    assert_eq!(edited.undo().places(), [(1, 4, 1, 7, Held)]);
    assert_eq!(edited.redo().places(), [(1, 4, 1, 4, Removed)]);
}

#[test]
fn findings_that_arrive_between_two_steps_follow_the_older_step_by_its_ranges() {
    let mut text = Edited::new(TEXT, &[]);
    text.replace(0, 0, "new\n");
    // The server describes the text with the new line.
    let mut edited = Edited::new("", &[(2, 4, 2, 7)]);
    edited.text = text.text;
    assert_eq!(edited.undo().places(), [(1, 4, 1, 7, Held)]);
    assert_eq!(edited.redo().places(), [(2, 4, 2, 7, Held)]);
}

#[test]
fn every_finding_follows_one_edit_of_several_ranges() {
    let mut edited = Edited::new(TEXT, &[(0, 0, 0, 4), (1, 4, 1, 7), (3, 0, 3, 5)]);
    let before = edited.text.snapshot();
    let at = |position| before.char_position(position).expect("inside the text");
    let changes = vec![
        TextChange::insert(at(0), "> "),
        TextChange::insert(at(5), "> "),
        TextChange::insert(at(19), "\n"),
    ];
    let transaction = EditTransaction::new(at(0), changes).expect("the changes ascend");
    edited.text.apply(transaction).expect("the edit fits");
    edited.follow(&before);

    assert_eq!(
        edited.places(),
        [(0, 2, 0, 6, Held), (1, 6, 1, 9, Held), (4, 0, 4, 5, Held)]
    );
    assert_eq!(
        edited.undo().places(),
        [(0, 0, 0, 4, Held), (1, 4, 1, 7, Held), (3, 0, 3, 5, Held)]
    );
}
