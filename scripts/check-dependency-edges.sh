#!/usr/bin/env bash
#
# Rejects every dependency edge that `docs/architecture.md` does not permit.
#
# The script reads the layer table of that document, so the policy and the
# architecture can never disagree. It then reads `cargo tree` for each crate of
# the workspace and compares the two.
#
# The script checks four rules:
#
#   1. A direct kvim edge must appear in the table row of its crate.
#   2. A direct kvim edge must reach a lower layer.
#   3. A transitive kvim edge must stay inside the closure of the table row.
#   4. An isolation crate must reach none of the external crates that its
#      charter refuses.
#
# It also proves that every dependency of a supported external package is
# available to a consumer: one path below `crates/`, or one registry release.
#
# A tree that `cargo` cannot produce ends the script with a failure, because an
# unread tree proves nothing. `scripts/test-check-dependency-edges.sh` proves
# that behavior.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly REPO_ROOT
readonly ARCHITECTURE="$REPO_ROOT/docs/architecture.md"

# The supported external packages of `docs/architecture.md`.
readonly PUBLIC_PACKAGES="kvim-path kvim-fuzzy kvim-core kvim-settings kvim-keymap kvim-input kvim-editor kvim-syntax kvim-lsp kvim-language kvim-ui kvim-embed"

# The external crates that one isolation charter refuses.
#
# `docs/architecture.md` states that no syntax-only consumer compiles LSP,
# ratatui, or the editor, and that `kvim-keymap`, `kvim-path`, and `kvim-syntax`
# are layer 0 charters. `docs/embedding.md` keeps `kvim-ui` a pure geometry and
# composition charter. Each row below names one crate and the external crates
# that its tree must never hold.
readonly FORBIDDEN_EXTERNAL="\
kvim-syntax crossterm notify ratatui tokio tokio-util
kvim-keymap cap-std crossterm notify ratatui tokio tokio-util
kvim-path crossterm notify ratatui tokio tokio-util
kvim-lsp crossterm ratatui
kvim-language-headless pulldown-cmark tree-sitter kvim-core kvim-runtime kvim-syntax kvim-terminal kvim-tui
kvim-input cap-std crossterm notify ratatui tokio tokio-util
kvim-editor cap-std crossterm notify ratatui tokio tokio-util
kvim-embed cap-std crossterm notify tokio tokio-util
kvim-ui cap-std notify tokio tokio-util"

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf "$WORK"' EXIT

readonly TABLE="$WORK/table"
readonly CLOSURE="$WORK/closure"
readonly TREE="$WORK/tree"

failures=0

fail() {
    printf 'dependency policy: %s\n' "$1" >&2
    failures=$((failures + 1))
}

# Writes one `cargo tree` answer to "$TREE", or ends the script.
#
# Call this function as a plain command. Inside a command substitution, a
# process substitution, or a pipeline, `exit` leaves only the subshell, and the
# caller reads an empty tree as a tree without edges.
read_tree() {
    if ! cargo tree "$@" >"$TREE"; then
        printf 'dependency policy: cargo tree failed: %s\n' "$*" >&2
        exit 1
    fi
    # Every tree names at least its own root package.
    if [[ ! -s "$TREE" ]]; then
        printf 'dependency policy: cargo tree returned nothing: %s\n' "$*" >&2
        exit 1
    fi
}

# Prints the package names of "$TREE".
tree_names() {
    awk '{ print $1 }' "$TREE" | sort -u
}

# Succeeds when the newline-separated name list holds the exact name.
holds_name() {
    [[ $'\n'"$1"$'\n' == *$'\n'"$2"$'\n'* ]]
}

# Reads the layer table of the architecture document.
#
# Each output line is `<layer> <crate> <allowed direct kvim dependencies>`. A
# cell that says `every library above` becomes the marker `__ALL_BELOW__`, which
# the caller expands against the layer numbers.
parse_layer_table() {
    awk '
        /^## Dependency Direction/ { inside = 1; next }
        inside && /^## / { inside = 0 }
        inside && /^\|[[:space:]]*[0-9]+[[:space:]]*\|/ {
            split($0, cell, "|")
            layer = cell[2]
            name = cell[3]
            deps = cell[4]
            gsub(/[`[:space:]]/, "", layer)
            gsub(/[`[:space:]]/, "", name)
            allowed = ""
            rest = deps
            while (match(rest, /`kvim-[a-z-]+`/)) {
                allowed = allowed " " substr(rest, RSTART + 1, RLENGTH - 2)
                rest = substr(rest, RSTART + RLENGTH)
            }
            if (deps ~ /every library above/) {
                allowed = allowed " __ALL_BELOW__"
            }
            print layer, name, allowed
        }
    ' "$ARCHITECTURE"
}

# Replaces the `__ALL_BELOW__` marker with every crate of a lower layer.
expand_all_below() {
    local layer name allowed expanded other_layer other_name
    while read -r layer name allowed; do
        if [[ "$allowed" != *__ALL_BELOW__* ]]; then
            printf '%s %s %s\n' "$layer" "$name" "$allowed"
            continue
        fi
        expanded="${allowed//__ALL_BELOW__/}"
        while read -r other_layer other_name _; do
            if [[ "$other_layer" -lt "$layer" ]]; then
                expanded="$expanded $other_name"
            fi
        done <"$TABLE.raw"
        printf '%s %s %s\n' "$layer" "$name" "$expanded"
    done <"$TABLE.raw"
}

# Returns the layer of one crate.
layer_of() {
    awk -v name="$1" '$2 == name { print $1 }' "$TABLE"
}

# Builds the transitive closure of the permitted kvim edges.
#
# The table is one directed acyclic graph of at most one row for each crate, so
# the fixed point arrives after fewer rounds than there are crates.
#
# The copy below is written once and then only read, so the read and the write
# never overlap.
# shellcheck disable=SC2094
build_closure() {
    local rounds=0 changed=1 name allowed dependency reached extra
    cut -d' ' -f2- "$TABLE" >"$CLOSURE"
    while [[ "$changed" -eq 1 ]]; do
        changed=0
        rounds=$((rounds + 1))
        if [[ "$rounds" -gt 32 ]]; then
            fail "the permitted layer table did not settle, so it holds a cycle"
            return
        fi
        : >"$CLOSURE.next"
        # The round reads one snapshot and writes one new file, so no lookup
        # sees a half-written round.
        cp "$CLOSURE" "$CLOSURE.round"
        while read -r name allowed; do
            reached="$allowed"
            for dependency in $allowed; do
                extra="$(awk -v name="$dependency" '$1 == name { $1 = ""; print }' "$CLOSURE.round")"
                reached="$reached $extra"
            done
            reached="$(printf '%s' "$reached" | tr ' ' '\n' | sed '/^$/d' | sort -u | tr '\n' ' ')"
            printf '%s %s\n' "$name" "$reached" >>"$CLOSURE.next"
        done <"$CLOSURE.round"
        if ! cmp -s "$CLOSURE" "$CLOSURE.next"; then
            changed=1
        fi
        mv "$CLOSURE.next" "$CLOSURE"
    done
}

# Prints the kvim crates that "$TREE" holds, without the root name.
#
# `awk` succeeds without a match, so a crate without a kvim dependency stays
# different from a failed command.
kvim_edges() {
    awk -v name="$1" '$1 ~ /^kvim-/ && $1 != name { print $1 }' "$TREE" | sort -u
}

check_edges() {
    local layer name allowed permitted dependency dependency_layer edges
    while read -r layer name allowed; do
        read_tree --quiet -p "$name" -e normal --all-features --prefix none --no-dedupe --depth 1
        edges="$(kvim_edges "$name")"
        for dependency in $edges; do
            if [[ " $allowed " != *" $dependency "* ]]; then
                fail "$name depends on $dependency, which its architecture row refuses"
            fi
            dependency_layer="$(layer_of "$dependency")"
            if [[ -n "$dependency_layer" && "$dependency_layer" -ge "$layer" ]]; then
                fail "$name is layer $layer and depends on $dependency of layer $dependency_layer"
            fi
        done

        permitted="$(awk -v name="$name" '$1 == name { $1 = ""; print }' "$CLOSURE")"
        read_tree --quiet -p "$name" -e normal --all-features --prefix none --no-dedupe
        edges="$(kvim_edges "$name")"
        for dependency in $edges; do
            if [[ " $permitted " != *" $dependency "* ]]; then
                fail "$name reaches $dependency, which no permitted edge explains"
            fi
        done
    done <"$TABLE"
}

check_external_isolation() {
    local name forbidden reached crate
    while read -r name forbidden; do
        [[ -n "$name" ]] || continue
        local subject="$name"
        if [[ "$name" == "kvim-language-headless" ]]; then
            subject="kvim-language"
        fi
        local -a tree_args=(--quiet -p "$subject" -e normal --prefix none --no-dedupe)
        if [[ "$name" == "kvim-language-headless" ]]; then
            tree_args+=(--no-default-features)
        elif [[ "$name" != "kvim-embed" ]]; then
            tree_args+=(--all-features)
        fi
        read_tree "${tree_args[@]}"
        reached="$(tree_names)"
        for crate in $forbidden; do
            if holds_name "$reached" "$crate"; then
                fail "$subject reaches $crate, but its charter compiles no $crate"
            fi
        done
    done <<<"$FORBIDDEN_EXTERNAL"
}

check_public_packages() {
    local name line lines path
    for name in $PUBLIC_PACKAGES; do
        read_tree --quiet -p "$name" -e normal --all-features --prefix none --no-dedupe
        lines="$(awk 'index($0, "(/")' "$TREE")"
        while read -r line; do
            [[ -n "$line" ]] || continue
            path="${line#*(}"
            path="${path%)*}"
            if [[ "$path" != "$REPO_ROOT/crates/"* ]]; then
                fail "$name depends on $path, which no consumer of this repository can reach"
            fi
        done <<<"$lines"

        read_tree --quiet -p "$name" -e normal --prefix none --no-dedupe -f '{p} {f}'
        lines="$(awk '/test-support/' "$TREE")"
        while read -r line; do
            [[ -n "$line" ]] || continue
            fail "$name enables a test seam in a normal build: $line"
        done <<<"$lines"
    done
}

usage() {
    cat <<'USAGE'
Usage: check-dependency-edges.sh
       check-dependency-edges.sh --reject <crate> <forbidden crate>...
       check-dependency-edges.sh --reject-default <crate> <forbidden crate>...
       check-dependency-edges.sh --reject-features <crate> <features> <forbidden crate>...

Without arguments the script checks every rule of docs/architecture.md.

With `--reject` it checks the all-feature dependency tree of <crate>.
With `--reject-default` it checks the default-feature dependency tree instead.
With `--reject-features` it checks the named comma-separated feature selection.
All modes require that the tree holds none of the crates that follow. Use them
for a rule that one job must report under its own name.
USAGE
}

reject_named_edges() {
    local name="$1"
    local features="$2"
    shift 2
    local reached crate
    local -a cargo_args=(--quiet -p "$name" -e normal --prefix none --no-dedupe)
    if [[ "$features" == "all" ]]; then
        cargo_args+=(--all-features)
    elif [[ "$features" != "default" ]]; then
        cargo_args+=(--no-default-features --features "$features")
    fi
    read_tree "${cargo_args[@]}"
    reached="$(tree_names)"
    for crate in "$@"; do
        if holds_name "$reached" "$crate"; then
            fail "$name reaches $crate, which its charter refuses"
        fi
    done
}

main() {
    cd "$REPO_ROOT"

    local features subject
    case "${1:-}" in
        "") ;;
        --help | -h)
            usage
            exit 0
            ;;
        --reject | --reject-default)
            features="all"
            if [[ "$1" == "--reject-default" ]]; then
                features="default"
            fi
            shift
            if [[ "$#" -lt 2 ]]; then
                usage >&2
                exit 2
            fi
            subject="$1"
            shift
            ;;
        --reject-features)
            shift
            if [[ "$#" -lt 3 ]]; then
                usage >&2
                exit 2
            fi
            subject="$1"
            features="$2"
            shift 2
            ;;
        *)
            printf 'dependency policy: unknown argument: %s\n' "$1" >&2
            usage >&2
            exit 2
            ;;
    esac

    # Only a `--reject` mode sets the features.
    if [[ -n "${features:-}" ]]; then
        reject_named_edges "$subject" "$features" "$@"
        if [[ "$failures" -gt 0 ]]; then
            exit 1
        fi
        printf '%s reaches none of the refused crates.\n' "$subject"
        exit 0
    fi

    parse_layer_table >"$TABLE.raw"
    if [[ ! -s "$TABLE.raw" ]]; then
        fail "docs/architecture.md holds no readable layer table"
        exit 1
    fi
    expand_all_below >"$TABLE"
    build_closure
    check_edges
    check_external_isolation
    check_public_packages

    if [[ "$failures" -gt 0 ]]; then
        printf '%s forbidden dependency edge(s) found.\n' "$failures" >&2
        exit 1
    fi
    printf 'Every dependency edge matches docs/architecture.md.\n'
}

main "$@"
