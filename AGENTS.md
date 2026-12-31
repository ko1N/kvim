# Repository Guidance

## Repo Facts

- The goal of kvim is to replicate Neovim and the user's Neovim configuration closely in one Rust program (D-007).
- This repository is the standalone kvim terminal editor.
- The project uses one Cargo workspace. Every module charter is one library crate under `crates/`: `kvim-clipboard`, `kvim-core`, `kvim-editor`, `kvim-embed`, `kvim-fuzzy`, `kvim-input`, `kvim-keymap`, `kvim-language`, `kvim-lsp`, `kvim-path`, `kvim-runtime`, `kvim-settings`, `kvim-syntax`, `kvim-terminal`, `kvim-tui`, `kvim-ui`, and `kvim-workspace`. The `crates/kvim` binary crate produces the `kvim` executable.
- The supported external packages are `kvim-path`, `kvim-fuzzy`, `kvim-core`, `kvim-settings`, `kvim-keymap`, `kvim-input`, `kvim-editor`, `kvim-syntax`, `kvim-lsp`, `kvim-language`, `kvim-ui`, and `kvim-embed`. `kvim-language` supports grammar-free profiles and headless diagnostics with default features disabled. `kvim-embed` is the supported high-level editor facade. `docs/architecture.md` owns the public feature matrix and the stability policy.
- Each directory under `fixtures/consumer/` is an independent outside-workspace package consumer. `scripts/check-external-consumer.sh` builds all consumers through revision-pinned Git dependencies. Its `--local-source` mode includes uncommitted files without remote authentication.
- `kvim-syntax`, `kvim-language`, and `kvim-tui` enable no grammar by default. `kvim-language` enables `editor-services` by default; its `--no-default-features` path is grammar-free and headless. `kvim-tui` enables its internal `editor` partition by default; its no-grammar check uses default features. A `kvim-tui` grammar feature implies `editor`, so grammar-only checks disable defaults and select the grammar. Test no grammar, `grammar-rust`, and `all-grammars`. Test `kvim-embed` with default, no-default, `worktree`, `grammar-rust`, and `all-grammars`.
- The crate boundaries make the one-way dependency direction a compile error. `docs/architecture.md` owns the layer table.
- Declare every dependency version in `[workspace.dependencies]` only. A member references it with `workspace = true`, grouped under the comment headers of that table.
- macOS and Linux are both first-class platforms. Verify every release on both.
- Binding architecture documents live under `docs/`.
- `[workspace.lints]` denies `missing_docs` and `clippy::absolute_paths`, and every crate inherits it. `crates/kvim/tests/source_rules.rs` checks the rules that no lint can: history in documents, cited decisions, test placement, dependency declarations, and one example for each supported package (D-038).
- Plans live under `plans/` and are committed project records (D-014). Decisions live in `docs/decisions.md`.
- The default Nix development shell uses Rust 1.97.1 from `rust-toolchain.toml` for normal development and releases. Run project commands through `nix develop -c <command>`.
- The workspace minimum supported Rust version (MSRV) is Rust 1.94.1 from `[workspace.package].rust-version`. The `msrv` Nix shell and CI enforce it separately.
- The default and `ci` dev shells put mbx (the build cache and `target/` manager), cargo-nextest, and on Linux clang with mold on `PATH`. The `ci` shell lacks the language tools. Each test has a 60-second kill (D-037). The `msrv` and `supply-chain` shells have no mbx.
- Commit subjects use imperative sentence case without a prefix.

## Verification Economy

- During multi-slice plan execution, run `cargo check` only for the directly affected crate or highest affected consumer.
- Run only tests added or changed by the current slice. Select them with exact test or module filters.
- Do not run a complete package or workspace test suite for each slice.
- Defer doctests, all examples, Clippy, release builds, MSRV rebuilds, `cargo doc`, and Nix build checks to the final closeout slice.
- A toolchain or verification-infrastructure slice can run its one required establishment check.
- Broaden verification before closeout only when a narrower command cannot prove the changed boundary. State the reason.
- If the mbx build cache stalls, retry the same narrow command with `MBX_DISABLE=1`. Do not replace it with a broad command.
- `cargo nextest run` runs no doctest. Run `cargo test --doc -p <crate>` for a changed doctest.
- The final closeout slice runs every deferred test and slow compilation path once.

## Source Layout

- Keep production source files small enough for human review: about 1,000 lines, and slightly above only while the file stays one cohesive unit (D-044). A test fails above 1,200 lines. Unit tests must not inflate them.
- Do not append a large `#[cfg(test)] mod tests` block at the bottom of a source file.
- Put the unit tests for `<module>.rs` in a sibling file `<module>_tests.rs` in the same
  directory. Declare it at the bottom of `<module>.rs` as a child module with an explicit path:

  ```rust
  #[cfg(test)]
  #[path = "<module>_tests.rs"]
  mod tests;
  ```

  Use `use super::*;` in the test file; the child-module declaration keeps private items
  reachable.
- A crate root is the one exception to the file name. `lib.rs` and `main.rs` declare
  `#[cfg(test)] mod tests;` and put the tests in `src/tests.rs`, because the default module
  resolution already finds that file.
- A tiny inline test module (roughly 30 lines or fewer) is acceptable when a separate file would
  not help.
- Integration tests stay under each crate's `tests/` directory. Doctests stay on the items they
  document.
- High-level public APIs must carry a doc example, and the example must be a runnable doctest.
  This covers the entry points a consumer starts from: builders, registries, parsers, printers,
  verifiers, and typed wrappers. Small accessors and plain data types do not need one.
- High-level user functions must also have a dedicated runnable example under the owning crate's
  `examples/` directory, runnable with `cargo run -p <crate> --example <name>`. One example per
  user workflow, not per function: for example, author-verify-print a module, or parse and
  inspect one. Examples are maintained code: they compile in every check and follow the same
  lint rules. Put an example in the lowest crate that can express the whole workflow.

## Architecture Rules

- Keep the terminal event loop free from filesystem, process, Git, language server, formatting, and Tree-sitter work.
- Keep visible editor state under one event-loop owner.
- Bound queues, buffers, files, searches, previews, protocol messages, retries, processes, worker jobs, and caches. Each bound has an anchor (D-022), or its owner bounds it: a queue with one entry for each running operation has no number.
- Give every background request an explicit identity, cancellation owner, and buffer version. The user or a newer request can always stop it. Set a deadline only when its value has an anchor (D-022, D-023).
- Reject obsolete picker, preview, analysis, formatting, and language server results.
- Represent text changes as deterministic edit transactions and apply them as undoable units.
- Stage fallible file and workspace mutations before changing live editor state.
- Keep byte offsets, character positions, source columns, and terminal-cell columns as distinct types or validated boundaries.
- Keep terminal, process, filesystem, clipboard, and language server behavior behind portable boundaries.
- Keep all adjustable behavior in the `EditorSettings` structure in `kvim-settings`.
- Select a language path only through a language adapter.
- Record architecture decisions in the owning document under `docs/` before implementation depends on them.
- Record the origin of adapted ReviewGraph code in a module document line.
