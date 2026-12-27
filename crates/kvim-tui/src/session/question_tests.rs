use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use super::*;

const ANSWERS: Answers<char> = Answers {
    keys: &[('y', 'y'), ('n', 'n')],
    safe: 'n',
};

fn face(text: &str) -> QuestionFace<char> {
    QuestionFace::new(None, text.to_owned(), ANSWERS)
}

/// Draws the rows form into an editor of one size, and returns its rows.
fn drawn(face: &QuestionFace<char>, width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let mut target = CellBuffer::empty(area);
    face.render(
        &mut target,
        area,
        area,
        DialogStyles::default(),
        Style::default(),
    );
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| target[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .filter(|row| !row.is_empty())
        .collect()
}

#[test]
fn a_question_shows_its_complete_text_or_reports_the_small_editor() {
    let text = "Delete docs? (y/n)";
    // The editor size, the drawn rows, and whether the question is visible.
    let rows: [(u16, u16, &[&str], bool); 5] = [
        (20, 6, &["Delete docs? (y/n)"], true),
        (12, 2, &["Delete", "docs? (y/n)"], true),
        // Words do not fit two rows, so each row fills completely.
        (9, 2, &["Delete do", "cs? (y/n)"], true),
        (6, 2, &["window", " too"], false),
        (1, 1, &["w"], false),
    ];
    for (width, height, expected, visible) in rows {
        let face = face(text);
        assert_eq!(drawn(&face, width, height), expected, "{width}x{height}");
        assert_eq!(face.is_visible(), visible, "{width}x{height}");
        assert!(!face.awaits_frame(), "{width}x{height}");
    }
}

#[test]
fn only_a_visible_question_takes_a_key() {
    let keys = [
        (DialogKey::Char('y'), Some('y')),
        (DialogKey::Char('Y'), Some('y')),
        (DialogKey::Char('n'), Some('n')),
        (DialogKey::Enter, Some('n')),
        (DialogKey::Esc, Some('n')),
        (DialogKey::CtrlC, Some('n')),
        (DialogKey::Char('j'), None),
        (DialogKey::Right, None),
    ];
    for (key, answer) in keys {
        let mut face = face("Quit? (y/n)");
        assert_eq!(face.key(key), QuestionInput::Ignored, "no frame: {key:?}");
        let _ = drawn(&face, 4, 1);
        assert_eq!(face.key(key), QuestionInput::Ignored, "too small: {key:?}");
        let _ = drawn(&face, 20, 1);
        face.invalidate();
        assert_eq!(face.key(key), QuestionInput::Ignored, "resized: {key:?}");

        let _ = drawn(&face, 20, 1);
        assert_eq!(
            face.key(key),
            answer.map_or(QuestionInput::Ignored, QuestionInput::Answered),
            "{key:?}"
        );
    }
}
