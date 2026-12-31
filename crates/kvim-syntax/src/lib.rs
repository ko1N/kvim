//! Syntax highlighting for one fragment of source.
//!
//! The crate answers one question: which ranges of this text carry which
//! meaning? It names no editor, no language server, no terminal, and no
//! runtime. A consumer selects a language, calls the highlighter, and paints
//! the returned [`SyntaxRole`] values with a palette of its own.
//!
//! # Grammars
//!
//! No grammar is bundled by default. Each language sits behind a Cargo feature
//! named `grammar-<language>`, and `all-grammars` enables every one of them, so
//! a consumer compiles only what it needs.
//!
//! # Line Engine
//!
//! The feature `engine-syntect`, off by default, adds `LineSyntaxes`: the
//! `syntect` engine, which colors one line from the kept state of the line
//! before it and returns the same [`SyntaxRole`] spans. It colors the visible
//! lines of a large file (`docs/large-files.md`).
//!
//! # Cancellation
//!
//! A request carries no size bound: the text bounds the tree and the spans, and
//! the caller holds the fragment. The caller supplies a [`CancellationSignal`],
//! which the highlighter asks during parser and query work, so a newer request
//! stops an older one.
//!
//! [`SyntaxHighlighter::highlight`] is synchronous processor work. It creates
//! no task and reads no clock. A consumer submits it to a bounded worker of its
//! own, and that scheduler owns the cancellation signal. No
//! host event loop calls it directly.
//!
//! # Examples
//!
//! `crates/kvim-syntax/examples/highlight.rs` is one complete consumer that
//! needs no editor and no language server:
//!
//! ```text
//! cargo run -p kvim-syntax --example highlight \
//!     --no-default-features --features grammar-rust
//! ```
//!
//! ```
//! # #[cfg(feature = "grammar-rust")] {
//! use kvim_syntax::{NeverCancelled, SyntaxHighlighter};
//!
//! let entry = kvim_syntax::language("rust").expect("the feature bundles Rust");
//! let mut highlighter = SyntaxHighlighter::new();
//! let highlighted = highlighter
//!     .highlight(entry, "fn main() {}\n", &NeverCancelled)
//!     .expect("the fragment is highlighted");
//!
//! assert!(!highlighted.spans().is_empty());
//! assert!(highlighted.errors().is_empty());
//! # }
//! ```
#![cfg_attr(test, allow(clippy::absolute_paths))]

// The crate is one supported external package. Every published item names
// its own contract, so no implementation API can reach a consumer by accident.

mod catalog;
mod grammars;
mod highlight;
#[cfg(feature = "engine-syntect")]
mod line_engine;
mod role;
#[cfg(feature = "engine-syntect")]
mod scope_role;

#[cfg(test)]
mod tests;

pub use catalog::{Grammar, LanguageCatalogEntry};
pub use grammars::bundled;
pub use highlight::{
    CancellationSignal, HighlightFailure, Highlighted, NeverCancelled, SyntaxError,
    SyntaxHighlighter,
};
#[cfg(feature = "engine-syntect")]
pub use line_engine::{LINE_CHARS_MAX, LineState, LineSyntax, LineSyntaxes};
pub use role::{HighlightSpan, SyntaxRole};

/// Returns the bundled grammar with one stable identity.
///
/// The lookup is an exact, case-sensitive match against the stable grammar
/// identifier. Language aliases and path selection belong to `kvim-language`.
/// An identifier that this build does not bundle returns `None`.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "grammar-rust")] {
/// assert_eq!(kvim_syntax::language("rust").map(|entry| entry.id()), Some("rust"));
/// assert!(kvim_syntax::language("Rust").is_none());
/// # }
/// assert!(kvim_syntax::language("no-such-language").is_none());
/// ```
#[must_use]
pub fn language(name: &str) -> Option<&'static LanguageCatalogEntry> {
    bundled().iter().copied().find(|entry| entry.id() == name)
}
