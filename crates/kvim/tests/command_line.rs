//! The options of the executable and their exit statuses, from the real binary.
#![cfg_attr(test, allow(clippy::absolute_paths))]

use std::process::Command;

#[test]
fn each_option_ends_with_its_status_and_its_output() {
    // The status, the start of the standard output, and a text of the
    // standard error.
    let cases: [(&[&str], i32, &str, &str); 8] = [
        (
            &["-h"],
            0,
            "Edit text files in a modal terminal editor.",
            "",
        ),
        (
            &["--help"],
            0,
            "Edit text files in a modal terminal editor.",
            "",
        ),
        (&["-V"], 0, "kvim ", ""),
        (&["--version"], 0, "kvim ", ""),
        (&["--diagnostics"], 0, "kvim ", ""),
        (&["--split"], 1, "", "unexpected argument '--split'"),
        (&["a", "b"], 1, "", "unexpected argument 'b'"),
        (&[""], 1, "", "a value is required for '[PATH]'"),
    ];
    for (arguments, status, output, error) in cases {
        let run = Command::new(env!("CARGO_BIN_EXE_kvim"))
            .args(arguments)
            .output()
            .expect("the test binary runs");
        let stdout = String::from_utf8_lossy(&run.stdout);
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(status), "{arguments:?}: {stderr}");
        assert!(stdout.starts_with(output), "{arguments:?}: {stdout}");
        assert!(stderr.contains(error), "{arguments:?}: {stderr}");
        assert_eq!(stderr.is_empty(), error.is_empty(), "{arguments:?}");
    }
}
