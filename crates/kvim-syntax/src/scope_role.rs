//! The table that maps the scope names of the line engine to syntax roles.
//!
//! The syntaxes of the line engine name each range with dotted scopes of the
//! TextMate vocabulary, such as `string.quoted.double.rust`. The table below
//! maps the leading components of a scope to one [`SyntaxRole`], so both
//! engines return the same vocabulary (`docs/large-files.md`, D-046).

use syntect::parsing::{Scope, ScopeStack};

use crate::SyntaxRole;

/// What one scope prefix of the table means.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScopeRule {
    /// The scope names one role.
    Role(SyntaxRole),
    /// A language constant: `true` and `false` are booleans, the rest
    /// constants.
    LanguageConstant,
    /// A storage type: a declaration word, such as `let` or `fn`, is a
    /// keyword, and the rest, such as `u32` or `int`, a type name. The
    /// syntaxes give both the same scope.
    StorageType,
    /// The scope names the delimiters of an outer scope, such as the quotes
    /// of a string, so the outer scope decides the role.
    Outer,
}

/// The scope prefixes of the table. The longest prefix of a scope wins.
pub(crate) const SCOPE_RULES: &[(&str, ScopeRule)] = &[
    ("comment", ScopeRule::Role(SyntaxRole::Comment)),
    ("constant", ScopeRule::Role(SyntaxRole::Constant)),
    // A character and its escapes belong to the string role, as in the
    // capture table of the Tree-sitter path.
    ("constant.character", ScopeRule::Role(SyntaxRole::String)),
    ("constant.language", ScopeRule::LanguageConstant),
    (
        "constant.language.boolean",
        ScopeRule::Role(SyntaxRole::Boolean),
    ),
    ("constant.numeric", ScopeRule::Role(SyntaxRole::Number)),
    ("entity.name", ScopeRule::Role(SyntaxRole::Variable)),
    ("entity.name.class", ScopeRule::Role(SyntaxRole::Type)),
    (
        "entity.name.constant",
        ScopeRule::Role(SyntaxRole::Constant),
    ),
    ("entity.name.enum", ScopeRule::Role(SyntaxRole::Type)),
    (
        "entity.name.function",
        ScopeRule::Role(SyntaxRole::Function),
    ),
    (
        "entity.name.function.constructor",
        ScopeRule::Role(SyntaxRole::Constructor),
    ),
    ("entity.name.interface", ScopeRule::Role(SyntaxRole::Type)),
    ("entity.name.label", ScopeRule::Role(SyntaxRole::Statement)),
    ("entity.name.macro", ScopeRule::Role(SyntaxRole::Macro)),
    ("entity.name.module", ScopeRule::Role(SyntaxRole::Type)),
    ("entity.name.namespace", ScopeRule::Role(SyntaxRole::Type)),
    // A heading of a document takes the type role, as `markup.heading` does.
    ("entity.name.section", ScopeRule::Role(SyntaxRole::Type)),
    ("entity.name.struct", ScopeRule::Role(SyntaxRole::Type)),
    ("entity.name.tag", ScopeRule::Role(SyntaxRole::Type)),
    ("entity.name.trait", ScopeRule::Role(SyntaxRole::Type)),
    ("entity.name.type", ScopeRule::Role(SyntaxRole::Type)),
    ("entity.name.union", ScopeRule::Role(SyntaxRole::Type)),
    (
        "entity.other.attribute-name",
        ScopeRule::Role(SyntaxRole::Attribute),
    ),
    (
        "entity.other.inherited-class",
        ScopeRule::Role(SyntaxRole::Type),
    ),
    ("keyword", ScopeRule::Role(SyntaxRole::Keyword)),
    ("keyword.operator", ScopeRule::Role(SyntaxRole::Operator)),
    // A word operator, such as `and` of Python or `as` of Rust, reads as a
    // keyword, as in the Tree-sitter queries.
    (
        "keyword.operator.word",
        ScopeRule::Role(SyntaxRole::Keyword),
    ),
    ("markup.heading", ScopeRule::Role(SyntaxRole::Type)),
    ("markup.raw", ScopeRule::Role(SyntaxRole::String)),
    ("markup.underline.link", ScopeRule::Role(SyntaxRole::String)),
    ("meta.annotation", ScopeRule::Role(SyntaxRole::Attribute)),
    ("meta.attribute", ScopeRule::Role(SyntaxRole::Attribute)),
    (
        "meta.preprocessor",
        ScopeRule::Role(SyntaxRole::Preprocessor),
    ),
    ("punctuation", ScopeRule::Role(SyntaxRole::Operator)),
    ("punctuation.definition", ScopeRule::Outer),
    ("punctuation.section", ScopeRule::Role(SyntaxRole::Bracket)),
    (
        "punctuation.separator",
        ScopeRule::Role(SyntaxRole::Delimiter),
    ),
    (
        "punctuation.terminator",
        ScopeRule::Role(SyntaxRole::Delimiter),
    ),
    ("storage", ScopeRule::Role(SyntaxRole::Keyword)),
    ("storage.type", ScopeRule::StorageType),
    ("string", ScopeRule::Role(SyntaxRole::String)),
    ("support.class", ScopeRule::Role(SyntaxRole::Type)),
    ("support.constant", ScopeRule::Role(SyntaxRole::Constant)),
    ("support.function", ScopeRule::Role(SyntaxRole::Function)),
    ("support.macro", ScopeRule::Role(SyntaxRole::Macro)),
    ("support.module", ScopeRule::Role(SyntaxRole::Type)),
    ("support.type", ScopeRule::Role(SyntaxRole::Type)),
    (
        "support.type.property-name",
        ScopeRule::Role(SyntaxRole::Property),
    ),
    ("variable", ScopeRule::Role(SyntaxRole::Variable)),
    ("variable.function", ScopeRule::Role(SyntaxRole::Function)),
    (
        "variable.other.constant",
        ScopeRule::Role(SyntaxRole::Constant),
    ),
    (
        "variable.other.member",
        ScopeRule::Role(SyntaxRole::Property),
    ),
    (
        "variable.other.property",
        ScopeRule::Role(SyntaxRole::Property),
    ),
    ("variable.parameter", ScopeRule::Role(SyntaxRole::Parameter)),
];

/// The declaration words that the syntaxes scope as a storage type.
const DECLARATION_WORDS: &[&str] = &[
    "class",
    "const",
    "def",
    "enum",
    "fn",
    "func",
    "function",
    "impl",
    "interface",
    "let",
    "local",
    "mod",
    "struct",
    "trait",
    "type",
    "union",
    "var",
];

/// The compiled scope table.
#[derive(Debug)]
pub(crate) struct ScopeTable {
    rules: Vec<(Scope, ScopeRule)>,
}

impl ScopeTable {
    /// Compiles [`SCOPE_RULES`] into scope atoms.
    pub(crate) fn new() -> Self {
        let rules = SCOPE_RULES
            .iter()
            .map(|&(name, rule)| {
                // Every name of the table is a constant of a few atoms.
                let scope = Scope::new(name).expect("a table scope is valid");
                (scope, rule)
            })
            .collect();
        Self { rules }
    }

    /// Returns the rule of the longest table prefix of one scope.
    fn rule(&self, scope: Scope) -> Option<ScopeRule> {
        self.rules
            .iter()
            .filter(|(prefix, _)| prefix.is_prefix_of(scope))
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|&(_, rule)| rule)
    }

    /// Returns the role of one range from its scope stack and its text.
    ///
    /// The innermost scope with a rule decides. A delimiter scope defers to
    /// the scope around it.
    pub(crate) fn role(&self, stack: &ScopeStack, text: &str) -> Option<SyntaxRole> {
        for &scope in stack.as_slice().iter().rev() {
            match self.rule(scope) {
                Some(ScopeRule::Role(role)) => return Some(role),
                Some(ScopeRule::LanguageConstant) => {
                    let boolean = matches!(text, "true" | "false" | "True" | "False");
                    return Some(if boolean {
                        SyntaxRole::Boolean
                    } else {
                        SyntaxRole::Constant
                    });
                }
                Some(ScopeRule::StorageType) => {
                    let declaration = DECLARATION_WORDS.contains(&text);
                    return Some(if declaration {
                        SyntaxRole::Keyword
                    } else {
                        SyntaxRole::Type
                    });
                }
                Some(ScopeRule::Outer) | None => {}
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "scope_role_tests.rs"]
mod tests;
