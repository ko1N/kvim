use super::*;

fn variable(name: &str) -> Option<OsString> {
    let value = match name {
        "VAR" => "val",
        "EMPTY" => "",
        "NESTED" => "$VAR",
        "SP" => "two words",
        _ => return None,
    };
    Some(OsString::from(value))
}

fn expand(typed: &str, current: Option<&Path>) -> Result<PathBuf, PathExpansionError> {
    expand_path(typed, current, Some(Path::new("/home/u")), variable)
}

#[test]
fn each_typed_form_names_its_path() {
    // The values follow Neovim, except for a value that holds another form.
    for (typed, path) in [
        ("plain name", "plain name"),
        ("~", "/home/u"),
        ("~/x", "/home/u/x"),
        ("~x", "~x"),
        ("~root/x", "~root/x"),
        ("a~", "a~"),
        ("a/~/x", "a/~/x"),
        ("~$VAR", "~val"),
        ("$VAR", "val"),
        ("${VAR}x", "valx"),
        ("a$VAR.b", "aval.b"),
        ("$VAR$VAR", "valval"),
        ("$VARx", "$VARx"),
        ("$NOPE/x", "$NOPE/x"),
        ("${NOPE}", "${NOPE}"),
        ("$EMPTY", "$EMPTY"),
        ("$NESTED", "$VAR"),
        ("$SP", "two words"),
        ("$", "$"),
        ("a$", "a$"),
        ("$$", "$$"),
        ("${", "${"),
        ("${}", "${}"),
        ("${VAR", "${VAR"),
        ("%", "sub/a.txt"),
        ("%.bak", "sub/a.txt.bak"),
        ("%:h/x", "sub/x"),
        ("%:h:h/x", "./x"),
        ("%:x", "sub/a.txt:x"),
        ("a:%", "a:sub/a.txt"),
        ("#", "#"),
        (r"\%", "%"),
        (r"\#", "#"),
        (r"\$VAR", "$VAR"),
        (r"\~", "~"),
        (r"a\ b", "a b"),
        (r"a\\b", r"a\b"),
        (r"a\b", r"a\b"),
        (r"a\", r"a\"),
    ] {
        assert_eq!(
            expand(typed, Some(Path::new("sub/a.txt"))),
            Ok(PathBuf::from(path)),
            "{typed}"
        );
    }
}

#[test]
fn a_form_that_names_no_file_is_refused() {
    let file = Some(Path::new("sub/a.txt"));
    for (typed, current, error) in [
        ("%", None, PathExpansionError::NoFileName),
        ("x%.bak", None, PathExpansionError::NoFileName),
        ("%:t", file, PathExpansionError::Modifier),
        ("%:h:r", file, PathExpansionError::Modifier),
    ] {
        assert_eq!(expand(typed, current), Err(error), "{typed}");
    }
}

#[test]
fn an_escaped_path_expands_to_itself() {
    for path in ["a b", "100%", "#1", "$VAR", "~", "~/x", r"a\b", "end "] {
        assert_eq!(
            expand(&escape_path(path), None),
            Ok(PathBuf::from(path)),
            "{path}"
        );
    }
}
