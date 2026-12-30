#!/usr/bin/env bash
#
# Proves that `check-dependency-edges.sh` cannot pass without a check.
#
# A stub `cargo` answers every `cargo tree` call with a tree that holds the
# root package alone. One case at a time makes the stub fail, answer nothing, or
# add one forbidden package. The script writes only in its own temporary
# directory and compiles nothing.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly REPO_ROOT
readonly CHECK="$REPO_ROOT/scripts/check-dependency-edges.sh"

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf "$WORK"' EXIT

cat >"$WORK/cargo" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail

arguments="$*"
name=""
while [[ "$#" -gt 0 ]]; do
    if [[ "$1" == "-p" ]]; then
        name="$2"
    fi
    shift
done

# The unquoted right sides are glob patterns over the whole argument line.
if [[ -n "${STUB_FAIL:-}" && "$arguments" == $STUB_FAIL ]]; then
    printf 'error: stub failure\n' >&2
    exit 101
fi
if [[ -n "${STUB_EMPTY:-}" && "$arguments" == $STUB_EMPTY ]]; then
    exit 0
fi

printf '%s v0.1.0 (%s/crates/%s)\n' "$name" "$STUB_ROOT" "$name"
if [[ -n "${STUB_ADD:-}" && "$arguments" == $STUB_ADD ]]; then
    printf '%s\n' "$STUB_LINE"
fi
STUB
chmod +x "$WORK/cargo"

failures=0

# Runs the check against the stub and compares the status and one message.
#
# usage: expect <case> <status> <message> [NAME=value...] -- [argument...]
expect() {
    local label="$1" wanted="$2" message="$3"
    shift 3
    local -a settings=("PATH=$WORK:$PATH" "TMPDIR=$WORK" "STUB_ROOT=$REPO_ROOT")
    while [[ "$1" != "--" ]]; do
        settings+=("$1")
        shift
    done
    shift

    local status=0
    env "${settings[@]}" "$CHECK" "$@" >"$WORK/output" 2>&1 || status=$?
    if [[ "$status" -ne "$wanted" ]] || ! grep -qF -- "$message" "$WORK/output"; then
        printf 'FAIL %s: status %s, wanted %s with: %s\n' "$label" "$status" "$wanted" "$message" >&2
        cat "$WORK/output" >&2
        failures=$((failures + 1))
    fi
}

readonly PASSED="Every dependency edge matches docs/architecture.md."
readonly FAILED="cargo tree failed"

expect "trees without edges pass" 0 "$PASSED" --

# One case for each kind of tree that the full check reads.
expect "a direct edge tree fails" 1 "$FAILED" \
    "STUB_FAIL=*-p kvim-tui *--depth 1" --
expect "a transitive tree fails" 1 "$FAILED" \
    "STUB_FAIL=*-p kvim-workspace -e normal --all-features --prefix none --no-dedupe" --
expect "an isolation tree fails" 1 "$FAILED" \
    "STUB_FAIL=*-p kvim-language *--no-default-features" --
expect "a test seam tree fails" 1 "$FAILED" \
    "STUB_FAIL=*-p kvim-embed *{p} {f}" --
expect "an empty tree fails" 1 "cargo tree returned nothing" \
    "STUB_EMPTY=*-p kvim-tui *" --

expect "a forbidden kvim edge fails" 1 "kvim-path depends on kvim-ui, which its architecture row refuses" \
    "STUB_ADD=*-p kvim-path *" "STUB_LINE=kvim-ui v0.1.0 ($REPO_ROOT/crates/kvim-ui)" --
expect "a forbidden external crate fails" 1 "kvim-syntax reaches ratatui" \
    "STUB_ADD=*-p kvim-syntax *" "STUB_LINE=ratatui v0.29.0" --
expect "an unreachable dependency fails" 1 "which no consumer of this repository can reach" \
    "STUB_ADD=*-p kvim-core *" "STUB_LINE=outside v0.1.0 (/outside)" --
expect "an enabled test seam fails" 1 "enables a test seam" \
    "STUB_ADD=*-p kvim-core *{p} {f}" "STUB_LINE=kvim-core v0.1.0 test-support" --

expect "a named rejection passes" 0 "kvim-lsp reaches none of the refused crates." \
    -- --reject kvim-lsp ratatui
expect "a feature rejection passes" 0 "kvim-embed reaches none of the refused crates." \
    -- --reject-features kvim-embed worktree crossterm
expect "a named rejection finds a crate" 1 "kvim-lsp reaches ratatui" \
    "STUB_ADD=*" "STUB_LINE=ratatui v0.29.0" -- --reject-default kvim-lsp ratatui
expect "a named rejection reports a failed tree" 1 "$FAILED" \
    "STUB_FAIL=*" -- --reject kvim-lsp ratatui

expect "an unknown option is refused" 2 "unknown argument: --rejct" -- --rejct kvim-lsp ratatui

if [[ "$failures" -gt 0 ]]; then
    printf '%s dependency check case(s) failed.\n' "$failures" >&2
    exit 1
fi
printf 'The dependency check reports every case.\n'
