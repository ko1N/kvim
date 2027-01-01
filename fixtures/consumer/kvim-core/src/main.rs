use kvim_core::TextBuffer;

fn main() {
    let buffer = TextBuffer::from_text("outside workspace\n");
    assert_eq!(buffer.to_string(), "outside workspace\n");
}
