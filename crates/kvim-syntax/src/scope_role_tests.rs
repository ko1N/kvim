use super::*;

fn stack(names: &[&str]) -> ScopeStack {
    ScopeStack::from_vec(
        names
            .iter()
            .map(|name| Scope::new(name).expect("a test scope is valid"))
            .collect(),
    )
}

#[test]
fn the_table_gives_each_role() {
    let roles = [
        SyntaxRole::Attribute,
        SyntaxRole::Boolean,
        SyntaxRole::Bracket,
        SyntaxRole::Comment,
        SyntaxRole::Constant,
        SyntaxRole::Constructor,
        SyntaxRole::Delimiter,
        SyntaxRole::Function,
        SyntaxRole::Keyword,
        SyntaxRole::Macro,
        SyntaxRole::Number,
        SyntaxRole::Operator,
        SyntaxRole::Parameter,
        SyntaxRole::Preprocessor,
        SyntaxRole::Property,
        SyntaxRole::Statement,
        SyntaxRole::String,
        SyntaxRole::Type,
        SyntaxRole::Variable,
    ];
    for role in roles {
        assert!(
            SCOPE_RULES
                .iter()
                .any(|&(_, rule)| rule == ScopeRule::Role(role)),
            "no scope names {role:?}"
        );
    }
}

#[test]
fn the_table_names_each_prefix_once_and_compiles() {
    let mut names: Vec<&str> = SCOPE_RULES.iter().map(|&(name, _)| name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), SCOPE_RULES.len());
    assert_eq!(ScopeTable::new().rules.len(), SCOPE_RULES.len());
}

#[test]
fn the_longest_prefix_decides() {
    let table = ScopeTable::new();
    let cases = [
        ("keyword.control.rust", SyntaxRole::Keyword),
        ("keyword.operator.arithmetic.rust", SyntaxRole::Operator),
        ("keyword.operator.word.python", SyntaxRole::Keyword),
        ("constant.numeric.integer.decimal.rust", SyntaxRole::Number),
        ("constant.character.escape.rust", SyntaxRole::String),
        ("storage.modifier.rust", SyntaxRole::Keyword),
        ("entity.name.function.rust", SyntaxRole::Function),
        (
            "entity.name.function.constructor.js",
            SyntaxRole::Constructor,
        ),
        ("punctuation.section.block.begin.rust", SyntaxRole::Bracket),
        ("punctuation.separator.comma.rust", SyntaxRole::Delimiter),
        ("punctuation.accessor.dot.rust", SyntaxRole::Operator),
    ];
    for (name, role) in cases {
        assert_eq!(
            table.role(&stack(&["source.rust", name]), "x"),
            Some(role),
            "{name}"
        );
    }
}

#[test]
fn the_innermost_scope_with_a_rule_decides() {
    let table = ScopeTable::new();
    let escape = stack(&[
        "source.rust",
        "string.quoted.double.rust",
        "constant.character.escape.rust",
    ]);
    assert_eq!(table.role(&escape, "\\n"), Some(SyntaxRole::String));
    let attribute = stack(&[
        "source.rust",
        "meta.annotation.rust",
        "variable.function.rust",
    ]);
    assert_eq!(table.role(&attribute, "derive"), Some(SyntaxRole::Function));
    assert_eq!(
        table.role(&stack(&["source.rust", "meta.block.rust"]), "x"),
        None
    );
    assert_eq!(table.role(&ScopeStack::new(), "x"), None);
}

#[test]
fn a_delimiter_takes_the_role_of_its_outer_scope() {
    let table = ScopeTable::new();
    let quote = stack(&[
        "source.rust",
        "string.quoted.double.rust",
        "punctuation.definition.string.begin.rust",
    ]);
    assert_eq!(table.role(&quote, "\""), Some(SyntaxRole::String));
    let slashes = stack(&[
        "source.rust",
        "comment.line.double-slash.rust",
        "punctuation.definition.comment.rust",
    ]);
    assert_eq!(table.role(&slashes, "//"), Some(SyntaxRole::Comment));
    let alone = stack(&["source.rust", "punctuation.definition.generic.begin.rust"]);
    assert_eq!(table.role(&alone, "<"), None);
}

#[test]
fn a_language_constant_is_a_boolean_only_for_true_and_false() {
    let table = ScopeTable::new();
    let constant = stack(&["source.python", "constant.language.python"]);
    assert_eq!(table.role(&constant, "True"), Some(SyntaxRole::Boolean));
    assert_eq!(table.role(&constant, "false"), Some(SyntaxRole::Boolean));
    assert_eq!(table.role(&constant, "None"), Some(SyntaxRole::Constant));
}

#[test]
fn a_storage_type_is_a_keyword_only_for_a_declaration_word() {
    let table = ScopeTable::new();
    let storage = stack(&["source.rust", "storage.type.rust"]);
    assert_eq!(table.role(&storage, "let"), Some(SyntaxRole::Keyword));
    assert_eq!(table.role(&storage, "u32"), Some(SyntaxRole::Type));
    let function = stack(&["source.js", "storage.type.function.js"]);
    assert_eq!(table.role(&function, "function"), Some(SyntaxRole::Keyword));
}
