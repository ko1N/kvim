use std::num::NonZeroU32;
use std::path::PathBuf;

use super::{CommandLineCommand, CommandLineError, NAMES};

fn line(value: u32) -> CommandLineCommand {
    CommandLineCommand::GoToLine(NonZeroU32::new(value).expect("the test line is not zero"))
}

#[test]
fn the_fixed_command_set_parses() {
    let cases = [
        ("w", CommandLineCommand::Write),
        ("write", CommandLineCommand::Write),
        ("q", CommandLineCommand::Quit),
        ("quit", CommandLineCommand::Quit),
        ("q!", CommandLineCommand::QuitDiscard),
        ("qa", CommandLineCommand::QuitAll),
        ("qa!", CommandLineCommand::QuitAllDiscard),
        ("quit!", CommandLineCommand::QuitDiscard),
        ("wq", CommandLineCommand::WriteQuit),
        ("  w  ", CommandLineCommand::Write),
        ("w!", CommandLineCommand::WriteForce),
        ("write!", CommandLineCommand::WriteForce),
        ("w out.txt", CommandLineCommand::WriteTo("out.txt".into())),
        // A blank inside the path belongs to the name, and no character is an
        // escape.
        (
            "write  a b\\ c ",
            CommandLineCommand::WriteTo("a b\\ c".into()),
        ),
        (
            "w! out.txt",
            CommandLineCommand::WriteToForce("out.txt".into()),
        ),
        (
            "wq out.txt",
            CommandLineCommand::WriteQuitTo("out.txt".into()),
        ),
        ("  quit  ", CommandLineCommand::Quit),
        (
            "e src/main.rs",
            CommandLineCommand::Edit(PathBuf::from("src/main.rs")),
        ),
        (
            "edit src/main.rs",
            CommandLineCommand::Edit(PathBuf::from("src/main.rs")),
        ),
        ("e", CommandLineCommand::Reload),
        ("edit", CommandLineCommand::Reload),
        ("  e  ", CommandLineCommand::Reload),
        ("e!", CommandLineCommand::ReloadDiscard),
        ("edit!", CommandLineCommand::ReloadDiscard),
        ("l", CommandLineCommand::Log),
        ("logs", CommandLineCommand::Log),
        ("rec", CommandLineCommand::Recover),
        ("recover", CommandLineCommand::Recover),
        ("d", CommandLineCommand::Diagnostics),
        ("diagnostics", CommandLineCommand::Diagnostics),
        (
            "e  a path/with space.rs ",
            CommandLineCommand::Edit(PathBuf::from("a path/with space.rs")),
        ),
        ("1", line(1)),
        ("0042", line(42)),
        ("4294967295", line(u32::MAX)),
    ];
    for (input, expected) in cases {
        assert_eq!(
            CommandLineCommand::parse(input),
            Ok(expected),
            "`:{input}` must parse"
        );
    }
}

#[test]
fn every_length_between_the_declared_minimum_and_the_full_name_parses() {
    for name in NAMES {
        let full = CommandLineCommand::parse(name.full);
        assert!(full.is_ok(), "the full name `:{}` must parse", name.full);
        for length in name.minimum..=name.full.len() {
            let abbreviation = &name.full[..length];
            assert_eq!(
                CommandLineCommand::parse(abbreviation),
                full,
                "`:{abbreviation}` must reach the same command as `:{}`",
                name.full
            );
        }
        for length in 0..name.minimum {
            let shorter = &name.full[..length];
            assert_ne!(
                CommandLineCommand::parse(shorter),
                full,
                "`:{shorter}` is below the declared minimum of `:{}`",
                name.full
            );
        }
    }
}

#[test]
fn each_declared_minimum_names_one_command() {
    let declared: Vec<&str> = NAMES.iter().map(|name| name.full).collect();
    let mut ordered = declared.clone();
    ordered.sort_unstable();
    ordered.dedup();
    assert_eq!(
        ordered, declared,
        "the completion offers the names in this order, and each one once"
    );
    for name in NAMES {
        let minimum = &name.full[..name.minimum];
        let shadowed: Vec<&str> = NAMES
            .iter()
            .filter(|other| {
                other.full != name.full
                    && other.full.starts_with(minimum)
                    && minimum.len() >= other.minimum
            })
            .map(|other| other.full)
            .collect();
        assert!(
            shadowed.is_empty(),
            "`:{minimum}` names `:{}` and also {shadowed:?}",
            name.full
        );
    }
}

#[test]
fn the_declared_minimum_of_write_resolves_the_prefix_that_wq_shares() {
    // A plain unique-prefix rule would reject `:w`, because `w` starts both
    // `write` and `wq`. The declared minimum of `write` names the winner.
    let cases = [
        ("w", CommandLineCommand::Write),
        ("wr", CommandLineCommand::Write),
        ("wri", CommandLineCommand::Write),
        ("writ", CommandLineCommand::Write),
        ("write", CommandLineCommand::Write),
        ("wq", CommandLineCommand::WriteQuit),
        ("wq!", CommandLineCommand::WriteQuitForce),
        (
            "wq! out.txt",
            CommandLineCommand::WriteQuitForceTo("out.txt".into()),
        ),
        ("wa", CommandLineCommand::WriteAll),
        ("wa!", CommandLineCommand::WriteAllForce),
        ("wqa", CommandLineCommand::WriteQuitAll),
        ("x", CommandLineCommand::Exit),
        ("x!", CommandLineCommand::ExitForce),
        ("xa", CommandLineCommand::WriteQuitAll),
        // An escaped blank at the end belongs to the name.
        (r"w a\  ", CommandLineCommand::WriteTo(r"a\ ".into())),
        (r"w a\\  ", CommandLineCommand::WriteTo(r"a\\".into())),
    ];
    for (input, expected) in cases {
        assert_eq!(
            CommandLineCommand::parse(input),
            Ok(expected),
            "`:{input}` must parse"
        );
    }
}

#[test]
fn the_name_source_offers_a_full_name_that_the_parser_accepts() {
    let cases: [(&str, &[&str]); 27] = [
        // A text without a `!` offers no `!` variant, so no cycle of that
        // text writes a command that discards unsaved changes.
        (
            "",
            &[
                "diagnostics",
                "edit",
                "logs",
                "qa",
                "quit",
                "recover",
                "wa",
                "wq",
                "wqa",
                "write",
                "x",
                "xa",
            ],
        ),
        ("d", &["diagnostics"]),
        // `diagnostics` has no `!` variant, so a typed `!` offers nothing.
        ("d!", &[]),
        ("e", &["edit"]),
        ("edit", &["edit"]),
        ("l", &["logs"]),
        ("logs", &["logs"]),
        // `log` has no `!` variant, so a typed `!` offers nothing.
        ("l!", &[]),
        ("q", &["qa", "quit"]),
        ("qa", &["qa"]),
        ("qu", &["quit"]),
        // The typed `!` is a deliberate choice, so the completion serves it.
        ("e!", &["edit!"]),
        ("edit!", &["edit!"]),
        ("q!", &["qa!", "quit!"]),
        ("qu!", &["quit!"]),
        ("quit!", &["quit!"]),
        // No name is a `!` variant, so `w` offers all four.
        ("w", &["wa", "wq", "wqa", "write"]),
        ("wr", &["write"]),
        ("wq", &["wq", "wqa"]),
        // `wqa` has no `!` variant, and `!` is no name.
        ("w!", &["wa!", "wq!", "write!"]),
        ("wq!", &["wq!"]),
        ("!", &[]),
        ("x", &["x", "xa"]),
        ("x!", &["x!"]),
        ("42", &[]),
        (" q", &[]),
        ("e src/ma", &[]),
    ];
    for (line, expected) in cases {
        let names = CommandLineCommand::names_matching(line);
        assert_eq!(names, expected, "`:{line}` offers {names:?}");
        for name in &names {
            assert!(
                CommandLineCommand::parse(name).is_ok(),
                "the completion offers `:{name}`, so the parser must accept it"
            );
            assert!(
                line.ends_with('!') || !name.ends_with('!'),
                "`:{line}` holds no `!`, so the completion must not offer `:{name}`"
            );
        }
    }
}

#[test]
fn every_other_line_is_a_typed_rejection() {
    let cases = [
        ("", CommandLineError::Empty),
        ("   ", CommandLineError::Empty),
        (
            "0",
            CommandLineError::LineNumberOutOfRange { max: u32::MAX },
        ),
        (
            "4294967296",
            CommandLineError::LineNumberOutOfRange { max: u32::MAX },
        ),
        // A text longer than the full name names no command.
        ("quitt", CommandLineError::Unknown("quitt".to_owned())),
        ("edits", CommandLineError::Unknown("edits".to_owned())),
        ("e!!", CommandLineError::Unknown("e!!".to_owned())),
        ("q!!", CommandLineError::Unknown("q!!".to_owned())),
        ("!", CommandLineError::Unknown("!".to_owned())),
        ("W", CommandLineError::Unknown("W".to_owned())),
        (":w", CommandLineError::Unknown(":w".to_owned())),
        ("s/a/b/", CommandLineError::Unknown("s/a/b/".to_owned())),
        ("12a", CommandLineError::Unknown("12a".to_owned())),
        ("wqall", CommandLineError::Unknown("wqall".to_owned())),
        // A known command with an argument or a `!` that it does not take.
        ("quit foo", CommandLineError::TakesNoPath("quit".to_owned())),
        ("log foo", CommandLineError::TakesNoPath("log".to_owned())),
        (
            "diagnostics foo",
            CommandLineError::TakesNoPath("diagnostics".to_owned()),
        ),
        (
            "e! src/main.rs",
            CommandLineError::TakesNoPath("e!".to_owned()),
        ),
        (
            "edit! src/main.rs",
            CommandLineError::TakesNoPath("edit!".to_owned()),
        ),
        ("q! x", CommandLineError::TakesNoPath("q!".to_owned())),
        ("x out", CommandLineError::TakesNoPath("x".to_owned())),
        ("x! out", CommandLineError::TakesNoPath("x!".to_owned())),
        ("wa out", CommandLineError::TakesNoPath("wa".to_owned())),
        ("wa! out", CommandLineError::TakesNoPath("wa!".to_owned())),
        ("wqa out", CommandLineError::TakesNoPath("wqa".to_owned())),
        ("xa out", CommandLineError::TakesNoPath("xa".to_owned())),
        ("rec x", CommandLineError::TakesNoPath("rec".to_owned())),
        ("12 a", CommandLineError::TakesNoPath("12".to_owned())),
        ("log!", CommandLineError::TakesNoBang("log".to_owned())),
        (
            "diagnostics!",
            CommandLineError::TakesNoBang("diagnostics".to_owned()),
        ),
        ("rec!", CommandLineError::TakesNoBang("rec".to_owned())),
        ("wqa!", CommandLineError::TakesNoBang("wqa".to_owned())),
        ("xa!", CommandLineError::TakesNoBang("xa".to_owned())),
        ("12!", CommandLineError::TakesNoBang("12".to_owned())),
        ("rec! x", CommandLineError::TakesNoBang("rec".to_owned())),
    ];
    for (input, expected) in cases {
        assert_eq!(
            CommandLineCommand::parse(input),
            Err(expected),
            "`:{input}` must be rejected"
        );
    }
}

#[test]
fn a_line_above_the_former_length_bound_parses() {
    // The former bound was 1,024 characters. Neovim bounds a command line by
    // memory only.
    let path = "d/".repeat(600);
    let line = format!("edit {path}");
    assert!(line.chars().count() > 1_024);
    assert_eq!(
        CommandLineCommand::parse(&line),
        Ok(CommandLineCommand::Edit(PathBuf::from(&path)))
    );
    let unknown = "w".repeat(1_025);
    assert_eq!(
        CommandLineCommand::parse(&unknown),
        Err(CommandLineError::Unknown(unknown.clone()))
    );
}
