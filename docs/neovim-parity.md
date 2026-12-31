# Neovim Parity

## Purpose

The goal of kvim is to replicate Neovim and the user's Neovim configuration closely
in one Rust program. This document owns the behavior choices that follow from that
goal. D-007 in [`decisions.md`](decisions.md) gives the rule and the delegation. The
Fable model made each choice below on 2026-12-25. The user can overrule each one.

A row describes the agreed behavior. The code can still differ from it. When a change
implements a row, that change also updates the owning document.

- "Run" means that a real `nvim` 0.12 with the user's options and mappings showed the
  behavior.
- "Source" means that the installed plugin source shows it.
- "Known" means that it comes from knowledge of Neovim and was not run.
- "Chosen" means that Neovim gives no exact answer.

## Editing

| Topic | Behavior | Basis |
|---|---|---|
| Block insert | The first row shows the text while the user types. `Esc` applies it to every row as one undo step. | Run |
| `cw` | On a word it acts as `ce`, also on the last character. On blanks it acts as `dw`. | Run |
| `D`, `C` on an empty line | They never join lines. | Run |
| `d2w` across a line end | It stops before the third word, on any line. | Run |
| Empty delete or yank | It writes no register and no clipboard. Neovim stores an empty value in some cases. | Chosen |
| `.` | It repeats the operator, the count, the register, and the typed text. A new count replaces the old one. | Run |
| Paste that waits for the clipboard | Later keys wait in order until the paste ends. | Chosen |
| `i(` on empty parentheses | Visual mode does not change. `c` enters Insert mode inside. `d` and `y` do nothing. | Run |
| Block over a block | The paste replaces row by row and pads short rows. | Run |
| Visual `p` | It keeps the register and replaces the text in place, also at a line end. | Chosen |
| Undo step in Insert mode | One step covers one Insert session. Arrows, `Home`, `End`, a click, `Ctrl-O`, `Ctrl-W`, and `Ctrl-U` start a new step. | Run, `Ctrl-U` known |
| `Esc` and `Ctrl-C` in Insert mode | The cursor moves one character to the left. | Run |
| Count before an insert | `Esc` repeats the text. The result is one undo step. | Run |
| `Y` | It yanks to the end of the line. In Visual mode it yanks the selected lines, and in Visual Block mode the block. | Run |
| Paste after a failed clipboard write | It uses the register until a later write succeeds. Neovim pastes the older clipboard text. | Chosen |
| Very large edits | kvim never reports success for an edit that it dropped. | Known |

## Windows And Quit

D-003 and D-008 own the refusal of a quit. The rows below complete them.

| Topic | Behavior | Basis |
|---|---|---|
| `:q`, more than one window | The window closes without a message. An unsaved buffer stays visible in another window, or it stays hidden and unsaved. | Run |
| `:q!`, more than one window | The window closes. If no other window shows the buffer, its changes are discarded and its recovery record goes away. An unnamed buffer becomes empty. If another window shows the buffer, nothing is discarded. | Run, record and unnamed buffer chosen |
| `:wq` | kvim saves, and then it acts as `:q`. A failed or stale write closes nothing. | Run |
| `:wq` with the question of D-009 | `y` writes, and then kvim acts as `:q`. `n` does not write, and then kvim acts as `:q`. | Run |
| `:qa` | It refuses while any buffer holds unsaved changes. If a window shows the named buffer, that window takes the focus. If not, the focused window shows the buffer. | Run |
| `Space q` and `Ctrl-Q` | They act as `:q`. `Ctrl-Q` keeps Insert mode and ends a selection. In the sidebar they hide the sidebar (D-001). | Run and configuration |
| Order of unsaved buffers | First the focused window, then the other windows from the first leaf, then the hidden buffers from the oldest. | Run, window order known |
| Focus after a close | A chain of nested splits with one orientation is one row or one column. The neighbor before the closed window takes the focus. If the closed window was the first, the next neighbor takes it. A neighbor that is a split gives the focus to its first leaf. The sidebar never takes the focus. | Run |
| Relative `XDG_STATE_HOME` | kvim ignores the value, uses `$HOME/.local/state`, and writes one warning to the editor log. | Chosen |

## Files And Commands

| Topic | Behavior | Basis |
|---|---|---|
| `:w <path>` | It names an unnamed buffer. It writes a copy for a named buffer. | Run |
| A file outside the workspace | `:e`, `:w`, links, and `gd` reach it. `~` stands for the home directory. An external formatter runs for it. A second path to the file gives the same buffer. | Run |
| Read-only file | `:w` refuses. `:w!` writes and keeps the mode. | Run |
| Hard links and symlinks | A save keeps them. A save through a symlink replaces the target by a rename. | Chosen |
| Write in place | A file with hard links, with an owner that a new file cannot take, or in a directory without write permission is written in place after a backup copy. The copy is `<name>~` beside the file, or a file below the state directory. This path is not atomic. | Run |
| State directory | Only the user can read it, as for Neovim. | Run |
| Copy of a link | The copy is a link with the same content. | Chosen |
| Final line ending | A save of text that is not empty always ends with a line ending. | Run |
| Line ends | Only LF and CRLF end a line. A mixed file keeps the ending of each line. | Run, mixed files chosen |
| Rename over an open file | The question stays. One buffer then owns the path, and the old clean buffer closes. | Chosen |
| Rename during a save | The rename waits for the save. | Chosen |
| Picker opened from the tree | The chosen file takes the focus. The tree stays open. | Source |
| `Ctrl-Z` | It suspends kvim in Normal mode, the Visual modes, and the file tree. The screen returns on resume. In Insert mode, a prompt, and a picker it does nothing. A kvim that leads its session does not stop, because no shell could continue it. | Run |
| `Esc` and a key in one read | `Esc` runs, and then the key. An `Alt` chord without a binding is read in the same way. | Source |
| `:w` on a file that changed on disk | It asks. Only `y` overwrites, and only the version that the question was about. Keys typed before the question never answer it. Neovim lets them answer, and it overwrites a later version. | Run, protection chosen |
| `:w <path>` on an existing file | It refuses and names `:w! <path>`. A file of another loaded buffer is refused also with `!`. | Run |
| Scroll of a long float | `Ctrl-E`, `Ctrl-Y`, `Ctrl-D`, `Ctrl-U`, `Ctrl-F`, and `Ctrl-B` scroll a float that hides rows. Neovim scrolls it after a second hover enters it. | Chosen |
| Hover or `gd` while a server loads | An empty answer shows `the language server is still loading`. Neovim shows its text for an empty answer. | D-028 |
| Format on save without the formatting server | The save writes and names the missing formatter. Neovim is silent. | D-028 |
| Slow hover or `gd` | No deadline. After 1 second a notice names the server. A cursor move, an edit, a newer question, or `Ctrl-C` cancels it. In Neovim `gd` still jumps after a cursor move. | D-029, cancel chosen |
| Findings of an older text | They stay. The statusline shows `diag:old` while a server owes a report. Neovim shows nothing. | D-029 |
| Failed request for diagnostics | A server that cancels it is asked again. Another failure goes to `:logs` only. Neovim shows nothing. | Source |
| Format on a copy | `:w <path>` to another file does not format. In Neovim a format on save also changes the buffer then. | Chosen |
| `Ctrl-C` during a format before a save | The format ends, the file gets the unformatted text, and `:wq` still closes. A filter such as `%!cmd` that is stopped writes an empty file in Neovim. kvim keeps the text. | Run, text kept |
| `Ctrl-C` during a quit that waits for a save | kvim quits at once, names the save, and reports a failure status. | Chosen by the user on 2026-12-26 |
| Typed paths | `~`, `$NAME`, `${NAME}`, `%`, `%:h`, and the backslash work as in Neovim. An unknown variable stays as text. | Run, unknown variable chosen |
| `:wa` with a failure | It writes the other buffers and names the first failure, the number of the others, and the buffers without a name. | Known |
| `:wqa` and `:xa` after the answer `n` | kvim stays open and shows the unsaved file. Neovim quits and loses the text. | Chosen by the user on 2026-12-26 |
| New commands | `:e #`. A missing path is a new file. | Known, in part run |

## Crash Recovery

D-005, D-018, and D-019 own the dialog, the number of records, and the lock.

| Topic | Behavior | Basis |
|---|---|---|
| File changed or gone since the crash | The dialog offers the same choices and warns. Restore replaces the buffer text as one undo step. A later `:w` asks nothing. | Run, undo step chosen |
| After Later | The record stays. New edits go to another record. `:recover` or the next open asks again. | Run |
| `:recover` | It also works on a modified buffer, because one undo reverses it. | Chosen |
| Undecided record | It stays through `:w`, `:q!`, and `:e!`. A rename moves it. | Run, rename chosen |
| File open in another kvim | No dialog. One message. Each process has its own record. | Run |
| After Restore | The buffer is modified. The record becomes the one of this session. | Run, record chosen |
| Undo to the saved text | It deletes the record of this session. A redo writes it again. | Chosen |
| Several records | The dialog asks for the newest first. Discard asks for the next one. Restore and Later stop. | Chosen |
| Which buffer asks | Only the buffer of the focused window, one dialog at a time. Another buffer asks when it gets the focus. | Run, focus chosen |
| Early keys | A key that kvim read before it drew the dialog does not answer it. | Chosen |
| Small window | The rule for each question in a small window holds, below. The record stays undecided. | Chosen |

## Search, Scrolling, And Prompts

| Topic | Behavior | Basis |
|---|---|---|
| Case in `/` | The search is case-sensitive. Pickers keep smart case. | Run |
| `n` and `N` | They follow the search direction and wrap. | Run |
| Search highlight | `Esc` hides it and keeps the pattern. `n` shows it again. | Run |
| `scrolloff` | Two rows, also after `zt` and `zb`. | Run |
| Wheel | Three rows. A wheel down never moves the view up. The last line can reach the top row. | Run |
| Motions in lists | Every motion brings the selection into view, also when it does not move. | Chosen |
| Paste into a prompt | The prompt takes the first line only and never accepts by itself. | Run, pickers and tree chosen |
| Control characters in a prompt | The prompt draws a tab as `^I` in two cells, and the others in the same notation. | Run |
| Question in a small window | kvim asks in rows at the bottom. If they do not fit, it shows `window too small`, and the question stays open until the window is larger. No key answers a question that is not visible. | Chosen, user approved on 2026-12-27 |

## Message Texts

| Case | Text |
|---|---|
| Quit with unsaved changes | `a.txt holds unsaved changes; save it with :w or discard it with :q!` |
| `:qa` with unsaved changes | `a.txt holds unsaved changes; save it with :w or discard every change with :qa!` |
| Quit with an unsaved buffer without a name | `[Scratch] holds unsaved changes; save it with :w <path> or discard it with :q!` |
| `:qa` with an unsaved buffer without a name | `[Scratch] holds unsaved changes; save it with :w <path> or discard every change with :qa!` |
| Relative `XDG_STATE_HOME`, in the editor log | `XDG_STATE_HOME is not an absolute path; kvim uses ~/.local/state` |
| Save without a name | `the buffer holds no file name; use :w <path> to name one` |
| Save to an existing file | `cannot save: the file exists; use :w! b.txt to overwrite it` |
| Save of a read-only file | `cannot save: the file is read-only (ro.txt); use :w! to write it` |
| Recovery dialog | `Unsaved changes from an earlier session were found for a.txt` |
| Recovery dialog, several records | `Record 1 of 2, newest first` |
| Recovery dialog, file changed | `a.txt changed on disk after these changes were made.` and `Restore replaces the buffer text; u brings the disk text back.` |
| Recovery dialog, file gone | `a.txt no longer exists on disk.` and `Restore keeps the text in the buffer; :w creates the file again.` |
| Recovery question in rows | `Unsaved changes from an earlier session were found for a.txt: (r)estore, (d)iscard, (l)ater?` |
| The same, file changed | `Unsaved changes from an earlier session were found for a.txt, which changed on disk since: (r)estore, (d)iscard, (l)ater?` |
| The same, file gone | `Unsaved changes from an earlier session were found for a.txt, which no longer exists: (r)estore, (d)iscard, (l)ater?` |
| After Restore | `the unsaved changes of a.txt were restored; u brings the disk text back` |
| After Discard | `the recovery record of a.txt was discarded` |
| After Later | `the recovery record of a.txt is kept; use :recover to decide` |
| `:recover` without a record | `a.txt holds no recovery record` |
| File open in another kvim | `a.txt is open in another kvim process` |
| Decision on a record of a running kvim | `the recovery record of a.txt belongs to a running kvim process` |
| Decision on a missing record | `the recovery record of a.txt no longer exists` |
| Recovery dialog, after a Discard | `Record 2 of 2, newest first` |
| Failed Restore or Discard | `cannot change the recovery record of a.txt; see :logs` |
| Description of `:recover` for a host | `Ask about the recovery records of the active file` |
| All records in use | `a.txt holds 8 recovery records; new edits have no crash protection until you restore or discard one with :recover` |
| Window too small for a question | `window too small` |
| Confirmation in rows | `Delete a.txt (y/n)` |

## Missing Keys

The list is in order of likely daily use.

1. `x`, `X`, `r`, `s`
2. `f`, `F`, `t`, `T`, `;`, `,`
3. `>>`, `<<`, `>` and `<` with a motion, `=`, `==`
4. `J` in Normal mode
5. `*`, `#`, `?`
6. `W`, `B`, `E`, `ge`, `{`, `}`, `H`, `M`, `L`
7. `gv`, Visual `o`, `gu`, `gU`, `g~`, Visual `u` and `U`
8. `:s` and `:%s`
9. Insert mode `Ctrl-U`, `Delete`, `Ctrl-R`, `Ctrl-O`, `Ctrl-T`, `Ctrl-D`
10. `Ctrl-H`, `Ctrl-J`, `Ctrl-K`, `Ctrl-L` from Insert and Visual mode
11. Text objects `ip`, `ap`, `it`, `at`, `ib`, `iB`
12. Marks and macros
13. `R`, `S`, `Ctrl-A`, `Ctrl-X`, `gJ`, `ZZ`, `Ctrl-^`, `&`
14. Comment operators `Space /` with a motion, `gcc`, `gc`
15. `:bd`, `:noh`, `:sort`, `:sp`, `:vs`, `:ToggleAutoformat`
16. `Space fg`, `Space ca`, `Space E`, `Space ?`, `Space fh`, Visual `Space r` and `Space s`
17. `K`, `grn`, `grr`, the `Ctrl-W` commands, `gx`

Missing plugin features: completion, code action, language-server rename, references,
signature help, a diagnostics list, and `:term`.
