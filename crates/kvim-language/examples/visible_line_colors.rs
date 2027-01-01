//! Decides the color engine of a buffer and colors its visible lines with the
//! line engine, as the editor does for a large file.
//!
//! Each job keeps a state at each page start that it passes. A later job for a
//! view further down resumes from the nearest kept state.
//!
//! ```text
//! cargo run -p kvim-language --example visible_line_colors --features engine-syntect,grammar-rust
//! ```

use std::path::Path;

use kvim_core::TextBuffer;
use kvim_language::{
    ColorEngine, ColorFacts, LanguageRegistry, LineColorRequest, LineStates, NeverCancelled,
    line_syntax,
};

fn main() {
    let registry = LanguageRegistry::first_release();
    let Ok(adapter) = registry.adapter(Path::new("main.rs")) else {
        eprintln!("the build bundles no Rust adapter");
        return;
    };
    let Some(syntax) = line_syntax(adapter) else {
        eprintln!("the build has no line engine");
        return;
    };

    let source: String = (0..4_000)
        .map(|line| format!("fn item_{line:04}() -> u32 {{ {line} }} // a note\n"))
        .collect();
    let text = TextBuffer::from_text(&source);
    let facts = ColorFacts {
        large: true,
        bytes: u64::try_from(text.len_bytes()).unwrap_or(u64::MAX),
        threshold: 64 * 1024,
        analysis: false,
        late: false,
        line_syntax: true,
        large_file_colors: true,
    };
    assert_eq!(facts.engine(), ColorEngine::Lines);

    let mut states = LineStates::default();
    for view in [1_300..1_340, 2_600..2_640, 3_900..3_940] {
        let request = LineColorRequest::new(syntax, &states, [view.clone()]);
        let Ok(mut colors) = request.run(&text, &NeverCancelled) else {
            eprintln!("nothing cancels the job");
            return;
        };
        states.merge(colors.take_states());
        println!(
            "view {view:?}: {} spans over {:?}, {} kept states",
            colors.spans().len(),
            colors.covered(),
            states.len()
        );
    }
}
