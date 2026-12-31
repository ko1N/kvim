//! Colors a Rust fragment line by line with the `syntect` engine.
//!
//! The example keeps the state after each line, as a consumer keeps one for
//! each page of a large file, and resumes from a kept state.
//!
//! ```text
//! cargo run -p kvim-syntax --example line_colors --features engine-syntect
//! ```

use kvim_syntax::{LineSyntaxes, NeverCancelled};

/// The fragment that the example colors.
const FRAGMENT: &str = "\
/* A comment
   over two lines. */
fn main() {
    let count = 2;
}
";

fn main() {
    // A consumer loads the set once on a worker and shares it.
    let syntaxes = LineSyntaxes::load();
    let Some(rust) = syntaxes.syntax("Rust") else {
        eprintln!("the bundled set holds no Rust syntax");
        return;
    };

    let mut state = rust.fresh_state();
    let lines: Vec<&str> = FRAGMENT.lines().collect();
    let spans = match rust.color_lines(&mut state, 0, lines.iter().copied(), &NeverCancelled) {
        Ok(spans) => spans,
        Err(failure) => {
            eprintln!("the fragment stays plain text: {failure}");
            return;
        }
    };
    for span in &spans {
        let Some(line) = lines.get(span.line as usize) else {
            continue;
        };
        let text = line
            .get(span.start_byte as usize..span.end_byte as usize)
            .unwrap_or_default();
        println!("{}:{} {:?} {text:?}", span.line, span.start_byte, span.role);
    }

    // The state after the first line resumes inside the comment.
    let mut kept = rust.fresh_state();
    let _ = rust.color_line(&mut kept, 0, lines[0]);
    let resumed = rust.color_line(&mut kept, 1, lines[1]);
    println!("resumed line 1 with {} span(s)", resumed.len());
}
