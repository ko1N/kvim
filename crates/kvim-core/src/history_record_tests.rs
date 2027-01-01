use super::*;

fn replace(buffer: &mut TextBuffer, edits: &[(usize, usize, &str)]) {
    let changes = edits
        .iter()
        .map(|&(start, end, text)| {
            let start = buffer.char_position(start).expect("the start exists");
            let end = buffer.char_position(end).expect("the end exists");
            TextChange::replace(CharRange::new(start, end).expect("the range ascends"), text)
        })
        .collect();
    let cursor = buffer.char_position(0).expect("the cursor exists");
    let transaction = EditTransaction::new(cursor, changes).expect("the changes ascend");
    buffer.apply(transaction).expect("the changes fit");
}

fn recorded(buffer: &TextBuffer) -> Vec<RecordedStep> {
    buffer
        .applied_steps()
        .map(|step| step.to_recorded())
        .collect()
}

fn states(mut buffer: TextBuffer) -> Vec<String> {
    let mut texts = vec![buffer.to_string()];
    while buffer.undo().is_some() {
        texts.push(buffer.to_string());
    }
    texts
}

#[test]
fn a_restored_history_reaches_each_step() {
    let mut buffer = TextBuffer::from_text("alpha\nbeta\ngamma\n");
    replace(&mut buffer, &[(0, 5, "A"), (6, 10, "Béta"), (11, 11, "x")]);
    replace(&mut buffer, &[(0, 0, "zero\n")]);
    replace(&mut buffer, &[(2, 4, "")]);
    let content = buffer.file_content().expect("the buffer is resident");

    let restored = TextBuffer::with_history(&content, &recorded(&buffer)).expect("the steps match");
    assert!(!restored.is_modified());
    assert_eq!(states(restored), states(buffer));
}

#[test]
fn a_history_from_an_empty_file_restores_the_empty_state() {
    let mut buffer = TextBuffer::from_text("");
    replace(&mut buffer, &[(0, 0, "one")]);
    let content = buffer.file_content().expect("the buffer is resident");

    let mut restored =
        TextBuffer::with_history(&content, &recorded(&buffer)).expect("the steps match");
    assert!(restored.undo().is_some());
    assert_eq!(restored.file_content().as_deref(), Ok(""));
}

#[test]
fn redo_steps_are_not_applied_steps() {
    let mut buffer = TextBuffer::from_text("one\n");
    replace(&mut buffer, &[(0, 0, "a")]);
    replace(&mut buffer, &[(0, 0, "b")]);
    buffer.undo();
    assert_eq!(buffer.applied_steps().len(), 1);
    assert_eq!(
        buffer.applied_steps().next().map(|step| step.text_bytes()),
        Some(1)
    );
}

#[test]
fn a_step_that_does_not_match_the_text_is_refused() {
    let mut buffer = TextBuffer::from_text("one\n");
    replace(&mut buffer, &[(0, 3, "two")]);
    let mut steps = recorded(&buffer);
    assert!(TextBuffer::with_history("three\n", &steps).is_none());

    steps[0].changes[0].start = 40;
    assert!(TextBuffer::with_history("two\n", &steps).is_none());
}

#[test]
fn another_line_ending_of_the_oldest_text_is_refused() {
    let mut buffer = TextBuffer::from_text("one\r\n");
    replace(&mut buffer, &[(0, 5, "one\n")]);
    let content = buffer.file_content().expect("the buffer is resident");
    assert!(TextBuffer::with_history(&content, &recorded(&buffer)).is_none());
}
