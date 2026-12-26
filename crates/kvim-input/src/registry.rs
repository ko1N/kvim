//! The mapping registry that binds a key sequence to a semantic command.
//!
//! `kvim-keymap` owns the generic registry, its bounds, and its conflict checks.
//! This module names the kvim command type, the kvim scope type, and the
//! first-release binding table. Every kvim binding is a surface contribution:
//! the editor executes the command, and a host contributes its own bindings
//! beside them.

use std::sync::Arc;

use kvim_keymap::{Key, KeyCode, KeySequence, Registry as KeymapRegistry, WhichKeyHint};
use kvim_settings::PENDING_KEYS_MAX;

use super::command::{Command, CommandGroup};
use super::mode::{BindingScope, Mode};

/// One mapping from a key sequence to a semantic command.
pub type Binding = kvim_keymap::Binding<Command, BindingScope>;

/// A rejected registry construction.
pub type RegistryError = kvim_keymap::RegistryError<Command, BindingScope>;

/// What one next key of the which-key overlay reaches.
///
/// `kvim-keymap` owns the fold that counts the distinct commands behind one
/// key, so the overlay and dispatch always read one table.
pub type WhichKeyTarget = kvim_keymap::WhichKeyTarget<Command>;

/// One which-key overlay row.
///
/// The overlay shows one level at a time, so a row names the single key that may
/// follow the pending sequence, never a complete sequence. See
/// `docs/input-actions.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WhichKeyRow {
    /// The key that follows the pending sequence.
    pub key: Key,
    /// What the key reaches.
    pub target: WhichKeyTarget,
    /// The group of every command behind the key.
    ///
    /// A key that reaches commands of several groups carries
    /// [`CommandGroup::Other`], so one row always names exactly one group.
    pub group: CommandGroup,
}

impl WhichKeyRow {
    /// Returns the key in its help form.
    ///
    /// ```
    /// use kvim_input::{Mode, Registry};
    /// use kvim_keymap::{Key, KeyCode};
    ///
    /// let registry = Registry::first_release();
    /// let rows = registry.rows_for_prefix(Mode::Normal, &[Key::plain(KeyCode::Char(' '))]);
    /// let first = rows.first().expect("the leader reaches several commands");
    /// assert_eq!(first.key_label().to_string(), "/");
    /// ```
    #[inline]
    #[must_use]
    pub const fn key_label(&self) -> kvim_keymap::KeyLabel {
        self.key.label()
    }

    /// Adds the kvim command group to one shared which-key hint.
    ///
    /// The group selects the icon of the row. A key that reaches commands of
    /// several groups carries [`CommandGroup::Other`].
    pub(crate) fn of(hint: &WhichKeyHint<Command>) -> Self {
        let mut commands = hint.commands().iter().map(|command| command.group());
        let group = commands.next().unwrap_or(CommandGroup::Other);
        Self {
            key: hint.key(),
            target: hint.target(),
            group: commands.fold(group, CommandGroup::merged),
        }
    }
}

/// The validated kvim mapping registry, keyed by binding scope.
///
/// One key sequence may appear in several scopes with different commands,
/// because only one scope is active.
///
/// ```
/// use kvim_input::{Command, Mode, Registry};
/// use kvim_keymap::{Key, KeyCode};
///
/// let registry = Registry::first_release();
/// let keys = [Key::plain(KeyCode::Char('d'))];
/// assert_eq!(
///     registry.command(Mode::Normal, &keys),
///     Some(Command::DeleteOverMotion)
/// );
/// assert_eq!(
///     registry.command(Mode::Visual, &keys),
///     Some(Command::DeleteSelection)
/// );
/// ```
#[derive(Clone, Debug)]
pub struct Registry(Arc<KeymapRegistry<Command, BindingScope>>);

impl Registry {
    /// Builds the registry from a binding list and validates it.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] for every rule that `kvim-keymap` checks,
    /// including an empty sequence, a sequence longer than `keys_max`, a
    /// duplicate sequence inside one scope, and a strict prefix pair inside one
    /// scope.
    pub fn from_bindings(bindings: &[Binding], keys_max: u8) -> Result<Self, RegistryError> {
        KeymapRegistry::from_bindings(bindings, keys_max).map(|registry| Self(Arc::new(registry)))
    }

    /// Returns the shared snapshot that the resolver dispatches against.
    ///
    /// The snapshot is immutable, so one clone serves dispatch, conflict
    /// reports, help, and the which-key overlay of every composed interface.
    #[must_use]
    pub fn shared(&self) -> Arc<KeymapRegistry<Command, BindingScope>> {
        Arc::clone(&self.0)
    }

    /// Builds the hardcoded first-release registry.
    ///
    /// This is the explicit standalone profile. It preserves the historic
    /// first-release table exactly.
    ///
    /// # Panics
    ///
    /// Panics when the hardcoded table breaks a registry rule.
    #[must_use]
    pub fn first_release() -> Self {
        Self::standalone()
    }

    /// Builds the validated standalone binding profile.
    ///
    /// This profile preserves the first-release key table exactly.
    ///
    /// # Panics
    ///
    /// Panics when the hardcoded table breaks a registry rule.
    #[must_use]
    pub fn standalone() -> Self {
        let bindings = first_release_bindings();
        match Self::from_bindings(&bindings, PENDING_KEYS_MAX) {
            Ok(registry) => registry,
            Err(error) => panic!("the hardcoded first-release binding table is invalid: {error}"),
        }
    }

    pub(crate) fn first_release_bindings() -> Vec<Binding> {
        first_release_bindings()
    }

    /// Returns the command that the exact sequence reaches in the scope.
    #[must_use]
    pub fn command(&self, scope: impl Into<BindingScope>, keys: &[Key]) -> Option<Command> {
        self.0.command(scope.into(), keys)
    }

    /// Reports whether the scope holds a sequence that extends the prefix.
    #[must_use]
    pub fn has_longer_sequence(&self, scope: impl Into<BindingScope>, prefix: &[Key]) -> bool {
        self.0.has_longer_sequence(scope.into(), prefix)
    }

    /// Returns the distinct next keys that the prefix can still reach.
    ///
    /// The overlay lists one level at a time, so the rows hold one key each. A
    /// key that reaches exactly one command carries that command. A key that
    /// reaches several carries a group marker with the command count.
    ///
    /// The registry returns every extension of the prefix in sequence order, so
    /// the sequences behind one next key are contiguous and the rows keep the
    /// deterministic key order of the registry.
    #[must_use]
    pub fn rows_for_prefix(
        &self,
        scope: impl Into<BindingScope>,
        prefix: &[Key],
    ) -> Vec<WhichKeyRow> {
        self.0
            .hints_for_prefix(scope.into(), prefix)
            .iter()
            .map(WhichKeyRow::of)
            .collect()
    }

    /// Returns every binding of one scope in sequence order.
    pub fn bindings(
        &self,
        scope: impl Into<BindingScope>,
    ) -> impl Iterator<Item = (&KeySequence, Command)> {
        self.0
            .bindings(scope.into())
            .map(|(keys, bound)| (keys, bound.command))
    }
}

fn ch(value: char) -> Key {
    Key::plain(KeyCode::Char(value))
}

fn ctrl(value: char) -> Key {
    Key::ctrl(KeyCode::Char(value))
}

fn ctrl_alt(value: char) -> Key {
    Key::ctrl_alt(KeyCode::Char(value))
}

/// The leader key. `docs/input-actions.md` selects Space.
fn leader() -> Key {
    ch(' ')
}

/// The scopes in which the leader key opens its sequences.
///
/// The leader belongs to the leader everywhere, so a surface that owns keys
/// still passes the leader through. A modal surface that reads its own answer,
/// such as the picker or the review, is not one of these scopes, because it
/// takes every key while it stays open.
const LEADER_SCOPES: &[BindingScope] = &[BindingScope::Mode(Mode::Normal), BindingScope::Sidebar];

/// Every mode that accepts a motion.
///
/// `docs/input-actions.md` applies every motion row to Visual Block mode too.
const MOTION_MODES: &[Mode] = &[
    Mode::Normal,
    Mode::Visual,
    Mode::VisualLine,
    Mode::VisualBlock,
];

/// The three Visual modes.
const VISUAL_MODES: &[Mode] = &[Mode::Visual, Mode::VisualLine, Mode::VisualBlock];

/// Every scope that accepts a decimal count before a command.
///
/// A count digit is a surface command, so the shared registry holds it and no
/// second key table reads digits. Insert mode and the text scopes stay out,
/// because a digit is text there.
const COUNT_SCOPES: &[BindingScope] = &[
    BindingScope::Mode(Mode::Normal),
    BindingScope::Mode(Mode::Visual),
    BindingScope::Mode(Mode::VisualLine),
    BindingScope::Mode(Mode::VisualBlock),
    BindingScope::Sidebar,
    BindingScope::OperatorPending,
];

/// The nine count digits that open or extend a count.
///
/// `0` is absent: it names the first-column motion until a count is already
/// open, so it keeps [`Command::MoveFirstColumn`] and the semantic reducer
/// reads it as the zero digit.
const COUNT_DIGITS: &[(char, Command)] = &[
    ('1', Command::CountDigitOne),
    ('2', Command::CountDigitTwo),
    ('3', Command::CountDigitThree),
    ('4', Command::CountDigitFour),
    ('5', Command::CountDigitFive),
    ('6', Command::CountDigitSix),
    ('7', Command::CountDigitSeven),
    ('8', Command::CountDigitEight),
    ('9', Command::CountDigitNine),
];

/// Every scope in which a text object names a range.
///
/// A waiting operator takes the object as its target, and a Visual mode takes it
/// as its selection.
const TEXT_OBJECT_SCOPES: &[BindingScope] = &[
    BindingScope::OperatorPending,
    BindingScope::Mode(Mode::Visual),
    BindingScope::Mode(Mode::VisualLine),
    BindingScope::Mode(Mode::VisualBlock),
];

/// The key of each text object, with its inner command and its around command.
///
/// The open and the close delimiter name the same object, so `i(` and `i)` both
/// reach [`Command::SelectInnerParen`].
const TEXT_OBJECTS: &[(char, Command, Command)] = &[
    ('w', Command::SelectInnerWord, Command::SelectAroundWord),
    (
        'W',
        Command::SelectInnerLongWord,
        Command::SelectAroundLongWord,
    ),
    ('(', Command::SelectInnerParen, Command::SelectAroundParen),
    (')', Command::SelectInnerParen, Command::SelectAroundParen),
    (
        '[',
        Command::SelectInnerBracket,
        Command::SelectAroundBracket,
    ),
    (
        ']',
        Command::SelectInnerBracket,
        Command::SelectAroundBracket,
    ),
    ('{', Command::SelectInnerBrace, Command::SelectAroundBrace),
    ('}', Command::SelectInnerBrace, Command::SelectAroundBrace),
    ('<', Command::SelectInnerAngle, Command::SelectAroundAngle),
    ('>', Command::SelectInnerAngle, Command::SelectAroundAngle),
    (
        '"',
        Command::SelectInnerDoubleQuote,
        Command::SelectAroundDoubleQuote,
    ),
    (
        '\'',
        Command::SelectInnerSingleQuote,
        Command::SelectAroundSingleQuote,
    ),
    (
        '`',
        Command::SelectInnerBacktick,
        Command::SelectAroundBacktick,
    ),
];

/// Every mode that `Esc` and `Ctrl-C` leave for Normal mode.
const NON_NORMAL_MODES: &[Mode] = &[
    Mode::Insert,
    Mode::Visual,
    Mode::VisualLine,
    Mode::VisualBlock,
];

/// Normal mode alone.
const NORMAL: &[Mode] = &[Mode::Normal];

/// Every mode, for a command that must stay reachable while the user types.
const ALL_MODES: &[Mode] = &[
    Mode::Normal,
    Mode::Insert,
    Mode::Visual,
    Mode::VisualLine,
    Mode::VisualBlock,
];

fn add(bindings: &mut Vec<Binding>, modes: &[Mode], keys: &[Key], command: Command) {
    for &mode in modes {
        bindings.push(Binding::surface(BindingScope::Mode(mode), keys, command));
    }
}

/// Adds one binding to every named scope.
///
/// A scope list is wider than a mode list: the operator-pending scope is no
/// editor mode, but it owns a table like one.
fn add_scoped(
    bindings: &mut Vec<Binding>,
    scopes: &[BindingScope],
    keys: &[Key],
    command: Command,
) {
    for &scope in scopes {
        bindings.push(Binding::surface(scope, keys, command));
    }
}

/// Adds one single-key binding of the file-tree sidebar.
fn add_tree(bindings: &mut Vec<Binding>, key: Key, command: Command) {
    add_tree_keys(bindings, &[key], command);
}

/// Adds one binding of the file-tree sidebar over a key sequence.
fn add_tree_keys(bindings: &mut Vec<Binding>, keys: &[Key], command: Command) {
    bindings.push(Binding::surface(BindingScope::Sidebar, keys, command));
}

pub(super) fn add_embedded_secondary_bindings(bindings: &mut Vec<Binding>) {
    let normal = BindingScope::Mode(Mode::Normal);
    bindings.push(Binding::surface(
        normal,
        &[ch(']'), ch('j')],
        Command::JumpForward,
    ));
    bindings.push(Binding::surface(
        normal,
        &[ch('['), ch('j')],
        Command::JumpBack,
    ));
    bindings.push(Binding::surface(
        BindingScope::Review,
        &[ch(']'), ch('s')],
        Command::NextReviewSection,
    ));
    bindings.push(Binding::surface(
        BindingScope::Review,
        &[ch('['), ch('s')],
        Command::PreviousReviewSection,
    ));
    // Only an embedding host installs a source presentation. A standalone table
    // that bound these keys would hold two motions that reach nothing.
    bindings.push(Binding::surface(
        normal,
        &[ch(']'), ch('a')],
        Command::NextSourceAnnotation,
    ));
    bindings.push(Binding::surface(
        normal,
        &[ch('['), ch('a')],
        Command::PreviousSourceAnnotation,
    ));
}

pub(super) fn is_review_tab_navigation(sequence: &[Key]) -> bool {
    sequence == [Key::plain(KeyCode::Tab)] || sequence == [Key::plain(KeyCode::BackTab)]
}

pub(super) fn is_embedded_host_navigation(scope: BindingScope, sequence: &[Key]) -> bool {
    matches!(
        scope,
        BindingScope::Mode(Mode::Normal | Mode::Visual | Mode::VisualLine | Mode::VisualBlock)
            | BindingScope::Sidebar
    ) && is_review_tab_navigation(sequence)
}

/// Builds the complete first-release binding table.
///
/// The table mirrors `docs/input-actions.md`. It holds no operator grammar: `d`,
/// `c`, and `y` each reach one operator command, and the operator-pending state
/// of the editor consumes the following motion. `dd`, `cc`, and `yy` are
/// therefore absent, because they would collide with the `d`, `c`, and `y`
/// prefixes.
fn first_release_bindings() -> Vec<Binding> {
    let mut bindings = Vec::new();
    let table = &mut bindings;

    // Modes.
    add(table, NORMAL, &[ch('i')], Command::InsertBeforeCursor);
    add(table, NORMAL, &[ch('I')], Command::InsertAtFirstNonBlank);
    add(table, NORMAL, &[ch('a')], Command::InsertAfterCursor);
    add(table, NORMAL, &[ch('A')], Command::InsertAtLineEnd);
    add(table, NORMAL, &[ch('o')], Command::OpenLineBelow);
    add(table, NORMAL, &[ch('O')], Command::OpenLineAbove);
    add(table, NORMAL, &[ch('v')], Command::EnterVisual);
    add(table, NORMAL, &[ch('V')], Command::EnterVisualLine);
    add(table, NORMAL, &[ctrl('v')], Command::EnterVisualBlock);
    add(table, NORMAL, &[ch(':')], Command::OpenCommandLine);
    add(
        table,
        NON_NORMAL_MODES,
        &[Key::plain(KeyCode::Esc)],
        Command::ReturnToNormal,
    );
    // The reference configuration maps `<C-c>` to `<Esc>` in every one of these
    // modes, so both keys leave the mode.
    add(
        table,
        NON_NORMAL_MODES,
        &[ctrl('c')],
        Command::ReturnToNormal,
    );

    // Mode switching between the Visual modes. Vim switches with the same key
    // that enters the target mode, and the key of the active mode returns to
    // Normal mode. The editing state keeps the selection anchor, so only the
    // shape of the selection changes.
    add(
        table,
        &[Mode::VisualLine, Mode::VisualBlock],
        &[ch('v')],
        Command::EnterVisual,
    );
    add(
        table,
        &[Mode::Visual, Mode::VisualBlock],
        &[ch('V')],
        Command::EnterVisualLine,
    );
    add(
        table,
        &[Mode::Visual, Mode::VisualLine],
        &[ctrl('v')],
        Command::EnterVisualBlock,
    );
    add(table, &[Mode::Visual], &[ch('v')], Command::ReturnToNormal);
    add(
        table,
        &[Mode::VisualLine],
        &[ch('V')],
        Command::ReturnToNormal,
    );
    add(
        table,
        &[Mode::VisualBlock],
        &[ctrl('v')],
        Command::ReturnToNormal,
    );

    // Motions.
    add(table, MOTION_MODES, &[ch('h')], Command::MoveLeft);
    add(table, MOTION_MODES, &[ch('j')], Command::MoveDown);
    add(table, MOTION_MODES, &[ch('k')], Command::MoveUp);
    add(table, MOTION_MODES, &[ch('l')], Command::MoveRight);
    add(table, MOTION_MODES, &[ch('w')], Command::MoveNextWordStart);
    add(
        table,
        MOTION_MODES,
        &[ch('b')],
        Command::MovePreviousWordStart,
    );
    add(table, MOTION_MODES, &[ch('e')], Command::MoveNextWordEnd);
    // The arrow keys name the same four motions as `h`, `j`, `k`, and `l`, and
    // they stay available in Insert mode, where a letter is buffer text. The
    // `Ctrl` arrows name the two word motions there as well, so the user never
    // leaves Insert mode to move by word. `terminal` folds the macOS `Option`
    // chord into the `Ctrl` arrow, so one entry serves both chords.
    for (key, command) in [
        (Key::plain(KeyCode::Left), Command::MoveLeft),
        (Key::plain(KeyCode::Down), Command::MoveDown),
        (Key::plain(KeyCode::Up), Command::MoveUp),
        (Key::plain(KeyCode::Right), Command::MoveRight),
        (Key::ctrl(KeyCode::Left), Command::MovePreviousWordStart),
        (Key::ctrl(KeyCode::Right), Command::MoveNextWordStart),
    ] {
        add(table, ALL_MODES, &[key], command);
    }
    add(table, MOTION_MODES, &[ch('0')], Command::MoveFirstColumn);
    add(table, MOTION_MODES, &[ch('^')], Command::MoveFirstNonBlank);
    // `_` and `^` name the first non-blank character, and `g_` names the last
    // one. `$` and `g_` differ only on a line that ends with blanks.
    add(table, MOTION_MODES, &[ch('_')], Command::MoveFirstNonBlank);
    add(table, MOTION_MODES, &[ch('$')], Command::MoveLineEnd);
    add(
        table,
        MOTION_MODES,
        &[ch('g'), ch('_')],
        Command::MoveLastNonBlank,
    );
    add(
        table,
        MOTION_MODES,
        &[ch('%')],
        Command::MoveMatchingBracket,
    );
    // `Home` and `End` reach the two ends of the line that `0` and `$` reach,
    // and they stay available in Insert mode, where a letter is buffer text.
    add(
        table,
        ALL_MODES,
        &[Key::plain(KeyCode::Home)],
        Command::MoveFirstColumn,
    );
    add(
        table,
        ALL_MODES,
        &[Key::plain(KeyCode::End)],
        Command::MoveLineEnd,
    );
    add(
        table,
        MOTION_MODES,
        &[ch('g'), ch('g')],
        Command::MoveFirstLine,
    );
    add(table, MOTION_MODES, &[ch('G')], Command::MoveLastLine);
    add(table, MOTION_MODES, &[ctrl('d')], Command::MoveHalfPageDown);
    add(table, MOTION_MODES, &[ctrl('u')], Command::MoveHalfPageUp);
    add(table, MOTION_MODES, &[ctrl('f')], Command::MoveFullPageDown);
    add(table, MOTION_MODES, &[ctrl('b')], Command::MoveFullPageUp);
    add(
        table,
        MOTION_MODES,
        &[ch('z'), ch('z')],
        Command::CenterCursorLine,
    );
    add(
        table,
        MOTION_MODES,
        &[ch('z'), ch('t')],
        Command::AlignCursorLineTop,
    );
    add(
        table,
        MOTION_MODES,
        &[ch('z'), ch('b')],
        Command::AlignCursorLineBottom,
    );

    // The jump list. A terminal reports `Ctrl-I` as `Tab`, so `Tab` carries the
    // forward step in Normal mode. It keeps its own commands in Insert mode and
    // on the prompt line, where a jump reaches nothing.
    add(table, NORMAL, &[ctrl('o')], Command::JumpBack);
    add(
        table,
        NORMAL,
        &[Key::plain(KeyCode::Tab)],
        Command::JumpForward,
    );

    // Operators, registers, and repeat.
    add(table, NORMAL, &[ch('d')], Command::DeleteOverMotion);
    add(table, NORMAL, &[ch('c')], Command::ChangeOverMotion);
    add(table, NORMAL, &[ch('y')], Command::YankOverMotion);
    add(table, VISUAL_MODES, &[ch('d')], Command::DeleteSelection);
    add(table, VISUAL_MODES, &[ch('c')], Command::ChangeSelection);
    add(table, VISUAL_MODES, &[ch('y')], Command::YankSelection);
    add(
        table,
        &[Mode::VisualBlock],
        &[ch('I')],
        Command::BlockInsertBefore,
    );
    add(
        table,
        &[Mode::VisualBlock],
        &[ch('A')],
        Command::BlockInsertAfter,
    );
    add(table, NORMAL, &[ch('D')], Command::DeleteToLineEnd);
    add(table, NORMAL, &[ch('C')], Command::ChangeToLineEnd);
    add(table, NORMAL, &[ch('Y')], Command::YankToLineEnd);
    add(
        table,
        &[Mode::Visual, Mode::VisualLine],
        &[ch('Y')],
        Command::YankSelectionLines,
    );
    // Neovim yanks the block itself with `Y`, and not the complete lines.
    add(
        table,
        &[Mode::VisualBlock],
        &[ch('Y')],
        Command::YankSelection,
    );
    add(table, MOTION_MODES, &[ch('p')], Command::PasteAfter);
    add(table, MOTION_MODES, &[ch('P')], Command::PasteBefore);
    add(table, NORMAL, &[ch('u')], Command::Undo);
    add(table, NORMAL, &[ctrl('r')], Command::Redo);
    add(table, NORMAL, &[ch('.')], Command::RepeatChange);
    add(
        table,
        &[
            Mode::Normal,
            Mode::Visual,
            Mode::VisualLine,
            Mode::VisualBlock,
        ],
        &[ch('~')],
        Command::ToggleCase,
    );

    // Search.
    add(table, NORMAL, &[ch('/')], Command::OpenSearchPrompt);
    add(table, NORMAL, &[ch('n')], Command::SearchNext);
    add(table, NORMAL, &[ch('N')], Command::SearchPrevious);
    // The reference configuration ends the search highlight from Normal mode,
    // and it maps `<C-c>` to `<Esc>` everywhere, so both keys end the search.
    add(
        table,
        NORMAL,
        &[Key::plain(KeyCode::Esc)],
        Command::EndSearch,
    );
    add(table, NORMAL, &[ctrl('c')], Command::EndSearch);

    // Visual selection.
    add(table, VISUAL_MODES, &[ch('J')], Command::MoveSelectionDown);
    add(table, VISUAL_MODES, &[ch('K')], Command::MoveSelectionUp);
    add(table, VISUAL_MODES, &[ch('<')], Command::ShiftSelectionLeft);
    add(
        table,
        VISUAL_MODES,
        &[ch('>')],
        Command::ShiftSelectionRight,
    );

    // Files and buffers.
    add(table, ALL_MODES, &[ctrl('s')], Command::SaveBuffer);
    add(table, NORMAL, &[ctrl('e')], Command::RevealInFileTree);
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('o')],
        Command::OpenBufferPicker,
    );
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('f'), ch('b')],
        Command::OpenBufferPicker,
    );
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('x')],
        Command::UnloadBuffer,
    );
    // The write group of the reference configuration. `<leader>w` opens it, so
    // no command may take that prefix alone.
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('w'), ch('a')],
        Command::SaveAllBuffers,
    );
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('w'), ch('w')],
        Command::SaveBuffer,
    );
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('w'), ch('q')],
        Command::SaveBufferAndClose,
    );
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('f'), ch('f')],
        Command::OpenFilePicker,
    );
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('f'), ch('/')],
        Command::OpenRipgrepPicker,
    );

    // The review of one captured diff. The reference configuration opens its
    // Git interface on the same sequence, so the key that a reader already
    // knows opens this one.
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('g'), ch('g')],
        Command::OpenReview,
    );
    add_review_bindings(table);

    // Windows.
    add(table, NORMAL, &[ctrl('h')], Command::FocusWindowLeft);
    add(table, NORMAL, &[ctrl('j')], Command::FocusWindowDown);
    add(table, NORMAL, &[ctrl('k')], Command::FocusWindowUp);
    add(table, NORMAL, &[ctrl('l')], Command::FocusWindowRight);
    add(table, NORMAL, &[ctrl_alt('h')], Command::ResizeWindowLeft);
    add(table, NORMAL, &[ctrl_alt('j')], Command::ResizeWindowDown);
    add(table, NORMAL, &[ctrl_alt('k')], Command::ResizeWindowUp);
    add(table, NORMAL, &[ctrl_alt('l')], Command::ResizeWindowRight);
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), Key::plain(KeyCode::Enter)],
        Command::SplitAdaptive,
    );
    add(
        table,
        NORMAL,
        &[Key::ctrl(KeyCode::Enter)],
        Command::SplitAdaptive,
    );
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('\\')],
        Command::SplitInverseAdaptive,
    );
    add(table, NORMAL, &[ctrl('\\')], Command::SplitInverseAdaptive);
    // `<leader>q` and `<C-q>` close the focused window, as `:q` does and as the
    // reference configuration does. The buffer stays loaded. `<leader>x`
    // unloads the buffer. In the sidebar the same window command hides the
    // sidebar.
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('q')],
        Command::CloseWindow,
    );
    add(table, ALL_MODES, &[ctrl('q')], Command::CloseWindow);

    // Language services.
    add(
        table,
        &[Mode::Normal, Mode::Visual, Mode::VisualLine],
        &[leader(), ch('/')],
        Command::ToggleComment,
    );
    add(table, NORMAL, &[ch('g'), ch('d')], Command::GoToDefinition);
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('k')],
        Command::ShowHover,
    );
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('e')],
        Command::ShowDiagnosticFloat,
    );
    add(table, NORMAL, &[ch(']'), ch('d')], Command::NextDiagnostic);
    add(
        table,
        NORMAL,
        &[ch('['), ch('d')],
        Command::PreviousDiagnostic,
    );
    add_scoped(
        table,
        LEADER_SCOPES,
        &[leader(), ch('c'), ch('f')],
        Command::ToggleFormatOnSave,
    );

    // Insert-mode text entry. Every printable key reaches the text fallback of
    // the Insert scope, so only these four keys carry a command there.
    add(
        table,
        &[Mode::Insert],
        &[Key::plain(KeyCode::Enter)],
        Command::InsertLineBreak,
    );
    add(
        table,
        &[Mode::Insert],
        &[Key::plain(KeyCode::Backspace)],
        Command::DeleteCharacterBefore,
    );
    // Vim, readline, and every terminal shell delete the word before the
    // cursor on `Ctrl-W` while text is written, so an embedded editor must not
    // leave the chord to a host prefix. See `docs/input-actions.md`.
    add(
        table,
        &[Mode::Insert],
        &[ctrl('w')],
        Command::DeleteWordBefore,
    );
    add(
        table,
        &[Mode::Insert],
        &[Key::plain(KeyCode::Tab)],
        Command::InsertIndent,
    );

    add_count_and_register_bindings(table);
    add_prompt_bindings(table);
    add_text_object_bindings(table);
    add_operator_pending_bindings(table);
    add_tree_bindings(table);
    add_picker_bindings(table);
    bindings
}

/// Adds the count digits and the register selection.
///
/// Both are grammar prefixes, so they complete no operation. The semantic
/// reducer composes them with the operator and the motion that follow.
fn add_count_and_register_bindings(table: &mut Vec<Binding>) {
    for &(key, command) in COUNT_DIGITS {
        add_scoped(table, COUNT_SCOPES, &[ch(key)], command);
    }
    // A register qualifies one completed operation. Vim reads `\"ayy` in Normal
    // mode and `\"ay` over a selection, and it reads no register between an
    // operator and its target.
    add(
        table,
        &[
            Mode::Normal,
            Mode::Visual,
            Mode::VisualLine,
            Mode::VisualBlock,
        ],
        &[ch('"')],
        Command::SelectRegister,
    );
}

/// Adds the keys that the open review owns.
///
/// The review reads no text and changes no buffer, so its table holds
/// navigation and view keys alone. The walk keys repeat the buffer motions, so
/// a reader moves through hunks with the keys that already move through lines.
/// See `docs/diff-view.md`.
fn add_review_bindings(table: &mut Vec<Binding>) {
    const REVIEW: &[BindingScope] = &[BindingScope::Review];

    // Leaving the review restores the layout that it replaced.
    add_scoped(table, REVIEW, &[ch('q')], Command::CloseReview);
    add_scoped(
        table,
        REVIEW,
        &[Key::plain(KeyCode::Esc)],
        Command::CloseReview,
    );
    add_scoped(table, REVIEW, &[ctrl('c')], Command::CloseReview);

    // One key switches the two views, because a reader compares them often.
    add_scoped(table, REVIEW, &[ch('s')], Command::ToggleReviewView);

    // The two regions of the review move like an ordinary buffer, so the
    // review binds the motions that the buffer and the sidebar already publish
    // and needs no motion vocabulary of its own.
    add_scoped(table, REVIEW, &[ch('j')], Command::MoveDown);
    add_scoped(table, REVIEW, &[ch('k')], Command::MoveUp);
    add_scoped(table, REVIEW, &[ctrl('d')], Command::MoveHalfPageDown);
    add_scoped(table, REVIEW, &[ctrl('u')], Command::MoveHalfPageUp);
    add_scoped(table, REVIEW, &[ctrl('f')], Command::MoveFullPageDown);
    add_scoped(table, REVIEW, &[ctrl('b')], Command::MoveFullPageUp);
    add_scoped(table, REVIEW, &[ch('g'), ch('g')], Command::MoveFirstLine);
    add_scoped(table, REVIEW, &[ch('G')], Command::MoveLastLine);

    // The focus moves between the two regions with the keys that already move
    // between windows, and the same chords resize the panel, exactly as they
    // resize a window.
    add_scoped(table, REVIEW, &[ctrl('h')], Command::FocusWindowLeft);
    add_scoped(table, REVIEW, &[ctrl('l')], Command::FocusWindowRight);
    add_scoped(table, REVIEW, &[ctrl_alt('h')], Command::ResizeWindowLeft);
    add_scoped(table, REVIEW, &[ctrl_alt('l')], Command::ResizeWindowRight);

    // Vim walks the hunks of a diff with this bracket pair, so the review does
    // too. The file walk keeps the bare brackets.
    add_scoped(table, REVIEW, &[ch(']'), ch('c')], Command::NextHunk);
    add_scoped(table, REVIEW, &[ch('['), ch('c')], Command::PreviousHunk);
    add_scoped(table, REVIEW, &[ch('n')], Command::NextUnreadHunk);
    add_scoped(table, REVIEW, &[ch('N')], Command::PreviousUnreadHunk);
    add_scoped(table, REVIEW, &[ch(']'), ch('f')], Command::NextChangedFile);
    add_scoped(
        table,
        REVIEW,
        &[ch('['), ch('f')],
        Command::PreviousChangedFile,
    );

    // One key walks the sections of the review, so a reader needs no mapping
    // for each one. `Tab` is the key that every interface uses for this.
    add_scoped(
        table,
        REVIEW,
        &[Key::plain(KeyCode::Tab)],
        Command::NextReviewSection,
    );
    add_scoped(
        table,
        REVIEW,
        &[Key::plain(KeyCode::BackTab)],
        Command::PreviousReviewSection,
    );

    // The file watch skips the Git directory, so an index write reaches no
    // burst and a staged change needs this key. The sidebar refreshes with the
    // same one. See `docs/diff-view.md`.
    add_scoped(table, REVIEW, &[ch('R')], Command::RefreshReview);

    // Marking a hunk read is the one state that a review records.
    add_scoped(table, REVIEW, &[ch('m')], Command::MarkHunkRead);

    // The jump into the file is what makes a review a working surface instead
    // of a report, so it takes the key that opens everything else.
    add_scoped(
        table,
        REVIEW,
        &[Key::plain(KeyCode::Enter)],
        Command::OpenHunkFile,
    );
}

/// Adds the binding table of the prompt line.
///
/// Every prompt reads the same keys, so one table serves the command line, the
/// search prompt, the file-tree prompts, and the picker query. A printable key
/// reaches no binding and falls through to the text of the scope.
fn add_prompt_bindings(table: &mut Vec<Binding>) {
    const PROMPT: &[BindingScope] = &[BindingScope::Prompt];
    let shared = [
        (Key::plain(KeyCode::Enter), Command::PromptAccept),
        (Key::plain(KeyCode::Esc), Command::PromptCancel),
        (ctrl('c'), Command::PromptCancel),
        (
            Key::plain(KeyCode::Backspace),
            Command::PromptDeleteBackward,
        ),
        // Vim, readline, and every terminal shell delete the word before the
        // cursor on `Ctrl-W` while text is written, so the prompt line must not
        // leave the chord to a host prefix either. See `docs/input-actions.md`.
        (ctrl('w'), Command::PromptDeleteWordBackward),
    ];
    for (key, command) in shared {
        add_scoped(table, PROMPT, &[key], command);
    }
    add_scoped(
        table,
        PROMPT,
        &[Key::plain(KeyCode::Tab)],
        Command::PromptCompleteNext,
    );
    add_scoped(
        table,
        PROMPT,
        &[Key::plain(KeyCode::BackTab)],
        Command::PromptCompletePrevious,
    );
    // Each motion takes a key that a terminal reader already presses: the
    // arrow keys, `Home` and `End`, and the readline chords of every shell. `Ctrl-Left` and `Ctrl-Right` already name the two word
    // motions in the editing scopes, and `kvim-terminal` folds the macOS
    // `Option` arrows into them, so the prompt reuses the pair. See
    // `docs/input-actions.md`.
    for (key, command) in [
        (Key::plain(KeyCode::Left), Command::PromptCursorLeft),
        (ctrl('b'), Command::PromptCursorLeft),
        (Key::plain(KeyCode::Right), Command::PromptCursorRight),
        (ctrl('f'), Command::PromptCursorRight),
        (Key::ctrl(KeyCode::Left), Command::PromptCursorWordBackward),
        (Key::ctrl(KeyCode::Right), Command::PromptCursorWordForward),
        (Key::plain(KeyCode::Home), Command::PromptCursorLineStart),
        (ctrl('a'), Command::PromptCursorLineStart),
        (Key::plain(KeyCode::End), Command::PromptCursorLineEnd),
        (ctrl('e'), Command::PromptCursorLineEnd),
    ] {
        add_scoped(table, PROMPT, &[key], command);
    }
}

/// Adds the `i` and `a` text objects to every scope that takes one.
fn add_text_object_bindings(table: &mut Vec<Binding>) {
    for &(key, inner, around) in TEXT_OBJECTS {
        add_scoped(table, TEXT_OBJECT_SCOPES, &[ch('i'), ch(key)], inner);
        add_scoped(table, TEXT_OBJECT_SCOPES, &[ch('a'), ch(key)], around);
    }
}

/// Adds the binding table that answers while an operator waits for its target.
///
/// The table repeats the motions of Normal mode, because an operator takes a
/// motion. It adds `Esc` and `Ctrl-C`, which reach no Normal-mode command and
/// would otherwise leave the operator waiting. It keeps `d`, `c`, and `y`,
/// because a repeated operator key means linewise. Every other Normal-mode key
/// stays out, so `d` followed by an unrelated key changes nothing. See
/// `docs/input-actions.md`.
fn add_operator_pending_bindings(table: &mut Vec<Binding>) {
    const SCOPE: &[BindingScope] = &[BindingScope::OperatorPending];
    let single = [
        (ch('h'), Command::MoveLeft),
        (ch('j'), Command::MoveDown),
        (ch('k'), Command::MoveUp),
        (ch('l'), Command::MoveRight),
        (Key::plain(KeyCode::Left), Command::MoveLeft),
        (Key::plain(KeyCode::Down), Command::MoveDown),
        (Key::plain(KeyCode::Up), Command::MoveUp),
        (Key::plain(KeyCode::Right), Command::MoveRight),
        (ch('w'), Command::MoveNextWordStart),
        (ch('b'), Command::MovePreviousWordStart),
        (ch('e'), Command::MoveNextWordEnd),
        (ch('0'), Command::MoveFirstColumn),
        (ch('^'), Command::MoveFirstNonBlank),
        (ch('_'), Command::MoveFirstNonBlank),
        (ch('$'), Command::MoveLineEnd),
        (ch('%'), Command::MoveMatchingBracket),
        (Key::plain(KeyCode::Home), Command::MoveFirstColumn),
        (Key::plain(KeyCode::End), Command::MoveLineEnd),
        (ch('G'), Command::MoveLastLine),
        (ctrl('d'), Command::MoveHalfPageDown),
        (ctrl('u'), Command::MoveHalfPageUp),
        (ctrl('f'), Command::MoveFullPageDown),
        (ctrl('b'), Command::MoveFullPageUp),
        (ch('n'), Command::SearchNext),
        (ch('N'), Command::SearchPrevious),
        (ch('d'), Command::DeleteOverMotion),
        (ch('c'), Command::ChangeOverMotion),
        (ch('y'), Command::YankOverMotion),
        (Key::plain(KeyCode::Esc), Command::ReturnToNormal),
        (ctrl('c'), Command::ReturnToNormal),
    ];
    for (key, command) in single {
        add_scoped(table, SCOPE, &[key], command);
    }
    add_scoped(table, SCOPE, &[ch('g'), ch('g')], Command::MoveFirstLine);
    add_scoped(table, SCOPE, &[ch('g'), ch('_')], Command::MoveLastNonBlank);
}

/// Adds the binding table of the picker.
///
/// The picker reads a query, so every printable key belongs to that query. Only
/// these chords reach a command. `Esc` and `Ctrl-C` close the picker through
/// the prompt, and `Enter` accepts the selected row. `Ctrl-D` and `Ctrl-U` move
/// the selection by half a result page, so the result list steps like a buffer
/// window. See `docs/input-actions.md`.
fn add_picker_bindings(table: &mut Vec<Binding>) {
    for (key, command) in [
        (Key::plain(KeyCode::Down), Command::PickerSelectNext),
        (Key::plain(KeyCode::Up), Command::PickerSelectPrevious),
        (ctrl('j'), Command::PickerSelectNext),
        (ctrl('k'), Command::PickerSelectPrevious),
        (ctrl('d'), Command::PickerSelectPageNext),
        (ctrl('u'), Command::PickerSelectPagePrevious),
    ] {
        table.push(Binding::surface(BindingScope::Picker, &[key], command));
    }
}

/// Adds the binding table of the file-tree sidebar.
///
/// The keys follow the reference Neo-tree subset, and the navigation keys
/// follow the buffer instead, so one row list moves like another. The arrow
/// keys therefore name the same four keys as `h`, `j`, `k`, and `l`. The sidebar
/// holds no leader sequence. `n` and `N` move between the search matches, and
/// `Esc` and `Ctrl-C` end the search, as they do in a buffer window. `Ctrl-E`
/// and `q` both close the sidebar, the directional focus keys leave it, and the
/// directional resize keys change its width.
///
/// `a` reads one path, so it creates a file, a directory, or a file inside new
/// directories. The preset therefore binds no second add key, and `A` stays
/// free. [`Command::TreeAddDirectory`] still opens its own prompt for a host
/// that binds it. See `docs/input-actions.md`.
fn add_tree_bindings(table: &mut Vec<Binding>) {
    add_tree(table, ch('j'), Command::MoveDown);
    add_tree(table, ch('k'), Command::MoveUp);
    add_tree(table, ctrl('d'), Command::MoveHalfPageDown);
    add_tree(table, ctrl('u'), Command::MoveHalfPageUp);
    add_tree(table, ctrl('f'), Command::MoveFullPageDown);
    add_tree(table, ctrl('b'), Command::MoveFullPageUp);
    add_tree_keys(table, &[ch('g'), ch('g')], Command::MoveFirstLine);
    add_tree(table, ch('G'), Command::MoveLastLine);
    add_tree(table, Key::plain(KeyCode::Enter), Command::TreeOpenEntry);
    // `l` and `h` open and close an entry, and `Enter` opens it. `Tab` toggles
    // it, so one key answers both directions. The leader key belongs to the
    // leader in every scope. See `docs/input-actions.md`.
    add_tree(table, ch('l'), Command::TreeExpandEntry);
    add_tree(table, ch('h'), Command::TreeCollapseEntry);
    // An embedding host reserves `Tab` and `S-Tab` in the sidebar, so the
    // embedded profile strips this binding and keeps its own navigation key.
    add_tree(table, Key::plain(KeyCode::Tab), Command::TreeToggleEntry);
    // The arrow keys name the same four keys as `h`, `j`, `k`, and `l`, exactly
    // as they do in a buffer window, so one row list moves like another.
    for (key, command) in [
        (Key::plain(KeyCode::Down), Command::MoveDown),
        (Key::plain(KeyCode::Up), Command::MoveUp),
        (Key::plain(KeyCode::Right), Command::TreeExpandEntry),
        (Key::plain(KeyCode::Left), Command::TreeCollapseEntry),
    ] {
        add_tree(table, key, command);
    }
    add_tree(table, ch('R'), Command::TreeRefresh);
    add_tree(table, ch('a'), Command::TreeAddFile);
    add_tree(table, ch('d'), Command::TreeDelete);
    add_tree(table, ch('r'), Command::TreeRename);
    add_tree(table, ch('y'), Command::TreeCopyEntry);
    add_tree(table, ch('x'), Command::TreeCutEntry);
    add_tree(table, ch('p'), Command::TreePasteEntries);
    add_tree(table, ch('H'), Command::TreeToggleHidden);
    add_tree(table, ch('/'), Command::TreeSearch);
    add_tree(table, ch('n'), Command::SearchNext);
    add_tree(table, ch('N'), Command::SearchPrevious);
    add_tree(table, Key::plain(KeyCode::Esc), Command::EndSearch);
    add_tree(table, ctrl('c'), Command::EndSearch);
    add_tree(
        table,
        Key::plain(KeyCode::Backspace),
        Command::TreeSelectParent,
    );
    add_tree(table, ch('q'), Command::CloseWindow);
    add_tree(table, ctrl('e'), Command::CloseWindow);
    add_tree(table, ctrl('h'), Command::FocusWindowLeft);
    add_tree(table, ctrl('j'), Command::FocusWindowDown);
    add_tree(table, ctrl('k'), Command::FocusWindowUp);
    add_tree(table, ctrl('l'), Command::FocusWindowRight);
    add_tree(table, ctrl_alt('h'), Command::ResizeWindowLeft);
    add_tree(table, ctrl_alt('j'), Command::ResizeWindowDown);
    add_tree(table, ctrl_alt('k'), Command::ResizeWindowUp);
    add_tree(table, ctrl_alt('l'), Command::ResizeWindowRight);
    add_tree(table, ctrl('s'), Command::SaveBuffer);
    add_tree(table, ctrl('q'), Command::CloseWindow);
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
