//! Overrides two defaults of `EditorSettings`, realizes the result, and shows
//! that an out-of-range value is refused.
//!
//! A host builds one `EditorSettings`, changes the public fields it needs, and
//! calls `realize` once before it creates any editor state.
//!
//! Run it with `cargo run -p kvim-settings --example realize_settings`.

use std::error::Error;

use kvim_settings::{EditorSettings, LARGE_FILE_BYTES};

fn main() -> Result<(), Box<dyn Error>> {
    let mut settings = EditorSettings::default();
    settings.files.format_on_save = false;
    settings.mouse.scroll_rows = 5;
    let realized = settings.realize()?;
    assert!(!realized.files.format_on_save);
    assert_eq!(realized.mouse.scroll_rows, 5);
    println!(
        "format on save: {}, scroll rows: {}",
        realized.files.format_on_save, realized.mouse.scroll_rows
    );

    // A bound above its maximum is refused with the name of the field.
    let mut too_large = EditorSettings::default();
    too_large.files.large_file_bytes = LARGE_FILE_BYTES + 1;
    let refusal = too_large
        .realize()
        .expect_err("a file limit above the maximum is refused");
    println!("refused: {refusal}");
    Ok(())
}
