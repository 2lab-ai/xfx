//! The inline menu that completes a slash command.
//!
//! It is the band's third elastic block, and it is deliberately **not** a
//! second approval panel. A question owns the focus, because the session is
//! waiting to be told what to do and every keystroke is an answer to it; a
//! completion menu is a *view of what the composer already holds*, so the
//! caret stays where the text is being typed and only the five keys the menu
//! binds are taken out of the stream ([`PickerAction::of`]). The two can
//! therefore never both be up: `super::shell`'s `ask` dismisses a menu before
//! it installs a question, and the band paints one block, not two.
//!
//! The live composer supplies the query. Commands use the shared name
//! ranking with the primary spelling before its aliases on a tie. Skills
//! join only while the line can still be a skill invocation. The frame
//! keeps its height, reserves a row for overflow and measures all matches.
//! A dismissal belongs to the trigger, so editing a dismissed slash line
//! does not reopen it. See fx v0.0.20, picker_presentation and menu_frame.

use crate::interactive::{SlashSpec, SLASH_REGISTRY};
use crate::skills::Skill;

use super::fuzzy_match::{self, Field, Ranking, Tier as Rank};
#[cfg(test)]
use super::menu_frame::Window;
use super::menu_frame::{self, Layout};
use super::theme::Palette;

/// The most commands the menu shows at once (`list_window.zig:3`,
/// `default_max_picker_rows`).
///
/// Also the window the mark scrolls against when it moves
/// ([`Picker::apply`]), exactly as upstream's `advanceSelection` does; the
/// layout re-clamps that against the rows the screen really has.
const MOST_COMMAND_ROWS: u16 = 6;

/// The header and the blank row under it.
const HEADER_ROWS: u16 = 2;

/// The band's rows the menu cannot have (`inlinePickerRowBudgetCapped`'s
/// `fixed_rows`, `picker_presentation.zig:765`).
const FIXED_ROWS: u16 = 5;

/// The document rows the menu leaves on any screen tall enough to have them
/// (`minimum_transcript_rows`, `picker_presentation.zig:766`).
const MINIMUM_TRANSCRIPT_ROWS: u16 = 5;

#[cfg(test)]
const INDENT: &str = "  ";

/// What the hint row says while the menu is up, widest first
/// (`src/ui/footer/input_presentation.zig:862-883`, `composeSlashMenuHintRow`).
///
/// The first one that fits the screen is the one shown, and the last is shown
/// -- cut by the painter -- when none does.
const KEY_HELP: [&str; 5] = [
    "\u{2191}\u{2193} navigate     enter use     esc close",
    "\u{2191}\u{2193} navigate  enter use  esc close",
    "\u{2191}\u{2193} move  enter use  esc",
    "enter use  esc close",
    "enter esc",
];

/// What a cut row ends in.
const ELLIPSIS: &str = "\u{2026}";

/// What kind of completion the composer is asking for.
///
/// An `enum` rather than a `bool` because [`Dismissed`] remembers *which*
/// kind was dismissed: the `@` file picker's trigger must not inherit the
/// dismissal of a slash one, nor the other way round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// The draft begins with `/` past its leading blanks -- or, for the ghost
    /// after the caret, its last word is a slash word with words before it
    /// (`super::inline_completion::slash_word`): upstream's one `.slash`
    /// kind covers the popup and that ghost both (`InlinePickerKind`,
    /// `picker_state.zig:28-34`).
    Slash,
    /// The caret ends a `$word` (`super::inline_completion::skill_word`):
    /// the skill ghost's, which Escape on the `$` menu dismisses too
    /// (`cancelSkillsMenu`, `app_input_runtime.zig:3230-3242`).
    Skill,
    /// The caret is in an `@` word (`super::file_picker::query_at`). Upstream
    /// asks for it before the slash kind (`inlinePickerTriggerKind`,
    /// `picker_state.zig:287-296@481104fd`), so it wins when both hold: in
    /// `/help @f` the caret's `@` word is the kind, not the slash line.
    File,
}

impl Trigger {
    /// The slash kind `text` is, if it is one: what a dismissal lasts while
    /// (`inlinePickerTriggerKind`'s last two lines,
    /// `picker_state.zig:293-294@481104fd`).
    ///
    /// The **whole** draft, not the word under the caret: a slash command is a
    /// line whose first character past spaces, tabs, CR and LF is `/`, so
    /// `say /help` is a prompt here exactly as it is to
    /// `crate::interactive::classify`. `/help me` is still the kind --
    /// upstream's `.slash` covers a slash line with an argument -- though no
    /// menu opens for it ([`query_of`]).
    pub(crate) fn of(text: &str) -> Option<Self> {
        text.trim_start_matches(BLANKS)
            .starts_with('/')
            .then_some(Self::Slash)
    }
}

/// The bytes upstream skips before a slash word, and the ones that end it
/// (`std.mem.trimStart(u8, …, " \t\r\n")`, `picker_state.zig:293@481104fd`;
/// `findAny(u8, prefix, " \t\r\n")`, `command_specs.zig:569-572`).
pub(crate) const BLANKS: [char; 4] = [' ', '\t', '\r', '\n'];

/// The draft's leading slash prefix. Once a known command takes an
/// argument its completion belongs to the argument menu.
pub(crate) fn query_of(text: &str) -> Option<&str> {
    prefix_in(SLASH_REGISTRY, text)
}

/// [`query_of`] over a registry named by the caller ([`Picker::over`]'s seam).
fn prefix_in<'t>(registry: &[SlashSpec], text: &'t str) -> Option<&'t str> {
    let prefix = text.trim_start_matches(BLANKS);
    if !prefix.starts_with('/') {
        return None;
    }
    let Some(end) = prefix.find(BLANKS) else {
        return Some(prefix);
    };
    let name = &prefix[..end];
    match registry
        .iter()
        .find(|spec| spec.name == name || spec.aliases.contains(&name))
    {
        None => Some(prefix),
        Some(spec) => (spec.has_args && !super::arg_lists::anchored(prefix)).then_some(prefix),
    }
}

/// Whether Enter on `prefix` runs a command whichever row is marked: the line
/// is a name or an alias, exactly or with spaces and tabs after it
/// (`matchExact` and its `matchesCommandToken`,
/// `src/core/mods/registry.zig:47-55`, `:69-78`, asked by
/// `submitSlashPickerSelection`, `app_input_runtime.zig:2366-2374`).
fn names_exactly(registry: &[SlashSpec], prefix: &str) -> bool {
    let names = |token: &str| {
        registry
            .iter()
            .any(|spec| spec.name == token || spec.aliases.contains(&token))
    };
    names(prefix) || (prefix.ends_with([' ', '\t']) && names(prefix.trim_end_matches([' ', '\t'])))
}

/// Whether words follow a command that `prefix` names exactly
/// (`namesCommandWithArguments`, `command_specs.zig` v0.0.21). They are that
/// command's own, so a row that names a command alone never takes their place:
/// `/rename name` is a title, though every word of it is in the command's name.
fn names_with_words(registry: &[SlashSpec], prefix: &str) -> bool {
    prefix.split_once(BLANKS).is_some_and(|(name, words)| {
        let known = |spec: &SlashSpec| spec.name == name || spec.aliases.contains(&name);
        !words.trim_matches(BLANKS).is_empty() && registry.iter().any(known)
    })
}

/// The trigger whose menu the user closed, while it is still the trigger.
///
/// Held by the shell across keystrokes. The whole of its job is that a menu
/// dismissed by Escape does not come back on the next letter of the same word,
/// and that it *does* come back once the word it belonged to is gone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Dismissed(Option<Trigger>);

impl Dismissed {
    /// Records that the menu for `trigger` was closed by the user.
    pub(crate) fn dismiss(&mut self, trigger: Trigger) {
        self.0 = Some(trigger);
    }

    /// Whether a menu may be open for `trigger` now.
    ///
    /// **Reconciling rather than asking**, which is why it takes `&mut self`:
    /// a dismissal outlives only the trigger it was made against, so a call
    /// that finds a different trigger -- or none -- forgets it here rather than
    /// leaving a stale `Some` for some later keystroke to be confused by.
    pub(crate) fn admits(&mut self, trigger: Option<Trigger>) -> bool {
        if self.0.is_some() && self.0 == trigger {
            return false;
        }
        self.0 = None;
        trigger.is_some()
    }

    /// Whether `trigger` is the one dismissed, asked without reconciling: what
    /// the paint asks between edits (`isInlinePickerDismissed`).
    pub(crate) fn holds(&self, trigger: Trigger) -> bool {
        self.0 == Some(trigger)
    }

    /// Forgets the dismissal: a new episode (`resetInlinePickerEpisode`,
    /// `picker_state.zig:142-147`).
    pub(crate) fn forget(&mut self) {
        self.0 = None;
    }
}

/// One command the query found, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Match {
    spec: &'static SlashSpec,
    rank: Rank,
    /// The name the query matched: the command's own, or the alias that
    /// matched it better.
    ///
    /// What the row shows and what Tab and Enter put in the composer, because a
    /// menu that listed `/quit` for the letters `ex` without saying why would
    /// look like a bug -- and the alias says why by being the row.
    label: &'static str,
}

/// One row of the menu: a command the query found, or a skill.
///
/// Upstream's popup lists the commands and then the skills the query finds
/// (`MixedSlashCompletionEntry`, `picker_presentation.zig:1067-1100`;
/// `mixedSlashCompletionEntry`, `:1178-1185`): each skill by its name, its
/// description and its source, in the skills menu's own order on `All`
/// (`fillSkillMenuRangeAtQuery`, `.all`, the query without its slash).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Command(Match),
    Skill(Skill),
}

impl Entry {
    /// The row's first column: the command's name, or the skill's name with
    /// no slash (`slashMenuRowContent`, `:1242-1266`).
    fn label(&self) -> &str {
        match self {
            Self::Command(found) => found.label,
            Self::Skill(skill) => &skill.name,
        }
    }

    fn summary(&self) -> &str {
        match self {
            Self::Command(found) => found.spec.summary,
            Self::Skill(skill) => &skill.description,
        }
    }

    /// The last column, while the menu shows one: a command's category, a
    /// skill's short source (`skillSourceShortLabel`,
    /// `skill_runtime.zig:1156-1172`).
    fn category(&self, categories: bool) -> &str {
        if !categories {
            return "";
        }
        match self {
            Self::Command(found) => found.spec.category,
            Self::Skill(skill) => skill.source.short_label(),
        }
    }
}

/// What one keystroke means to an open menu.
///
/// The menu's own vocabulary rather than [`super::input::Action`], for the
/// reason `super::approval::Action` is one: the shell translates, so a key the
/// menu does not bind cannot be swallowed by accident.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PickerAction {
    /// The previous match.
    Up,
    /// The next one.
    Down,
    /// Put the marked name in the composer. Tab.
    Complete,
    /// Run the marked command. Enter.
    Submit,
    /// Close it and leave the draft alone. Escape.
    Escape,
}

impl PickerAction {
    /// What an ordinary decoded action means to a menu, and `None` for the
    /// keystrokes that go on meaning what they mean.
    pub(crate) fn of(action: super::input::Action) -> Option<Self> {
        match action {
            // `C-k` and `C-j` walk a menu that is up (`routePickerControlByte`,
            // `app_input_runtime.zig:1220-1235`).
            super::input::Action::Up | super::input::Action::ControlK => Some(Self::Up),
            super::input::Action::Down | super::input::Action::ControlJ => Some(Self::Down),
            super::input::Action::Tab => Some(Self::Complete),
            super::input::Action::Submit => Some(Self::Submit),
            super::input::Action::Escape => Some(Self::Escape),
            _ => None,
        }
    }
}

/// What one keystroke did to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PickerOutcome {
    /// The marked row moved. A frame, and nothing else.
    Changed,
    /// This name is what the composer should hold, for the user to go on
    /// typing after it: Tab's, and Enter's on a command that needs an argument.
    Complete(&'static str),
    /// This name is the line Enter runs (`input_submit_runtime.zig:1087-1089`
    /// and `:1806-1811`): the menu is gone, and **the keystroke goes on** to
    /// submit it, so one Return runs the marked command.
    Run(&'static str),
    /// A skill row was chosen, by Tab or by Enter: the query -- the slash word,
    /// or past its blank the whole line -- becomes the skill's token and
    /// nothing is submitted (`bindSelectedSlashSkill`,
    /// `app_input_runtime.zig:2895-2919`, from Tab at `:1519-1521` and Enter
    /// at `:2820-2839`; `fx-skills-slash-40x120-slash-dem-tab`, `-rel-enter`).
    Bind(Skill),
    /// Enter on a command's row with words after the command's name, or on a
    /// skill row of a line that is a command's name with a blank after it,
    /// which no command row answers (`/rename `): the keystroke goes on and
    /// submits what was typed (`submitSlashPickerSelection`'s `matchExact`,
    /// `app_input_runtime.zig:2366-2374@481104fd`, then
    /// `resolveSlashSubmission`, `command_specs.zig` v0.0.21).
    Typed,
    /// The menu is gone and the draft is untouched. Escape.
    Dismiss,
}

/// The matches for one query, and which of them is marked.
#[derive(Debug)]
pub(crate) struct Picker {
    /// Used only to reset navigation on an edit. The results are always
    /// computed from the current composer, including on catalog refresh.
    navigation: menu_frame::Navigation,
    word: usize,
    /// The trigger this menu belongs to, for the dismissal it may become.
    trigger: Trigger,
    /// Never empty: [`Self::over`] is the only constructor and it refuses a
    /// query nothing matches, which is what makes the arithmetic below total.
    /// The commands first, then the skills.
    matches: Vec<Entry>,
    /// How many of [`Self::matches`] are commands: the header says
    /// `Commands` while that is all of them and `Results` otherwise.
    commands: usize,
    /// Whether the line is a command's name ([`names_exactly`]): Enter then
    /// runs a command, not a skill.
    exact: bool,
    /// Whether words follow it ([`names_with_words`]): Enter then sends the
    /// line, and Tab leaves it.
    words: bool,
    /// Whether a blank has been typed after it: a command that needs an
    /// argument is then sent as it stands ([`Self::enter`]).
    blank: bool,
    /// An index into [`Self::matches`].
    selected: usize,
    /// The first match in view, as the last move left it.
    ///
    /// **State, not derived from the mark**, because upstream's window scrolls
    /// only when the mark reaches an edge (`list_window.zig:50-62`): walking
    /// down past the last row and back up one moves the mark and leaves the
    /// window where it was, rather than snapping the window back to the top.
    window_start: usize,
}

impl Picker {
    /// The menu `query` deserves over the commands and `skills`, or `None`
    /// when it names nothing.
    pub(crate) fn open(query: &str, skills: &[Skill]) -> Option<Self> {
        Self::over(SLASH_REGISTRY, query, skills)
    }

    /// The same, over a registry named by the caller.
    ///
    /// The seam the ranking is tested through: the live registry has no
    /// command whose name begins with an alias's first letters, so the whole
    /// three-tier order cannot be produced from it.
    fn over(registry: &'static [SlashSpec], query: &str, skills: &[Skill]) -> Option<Self> {
        let word = prefix_in(registry, query)?;
        let commands: Vec<_> = registry.iter().map(|spec| found(spec, word)).collect();
        let order = Ranking::new(
            |index: usize| commands[index].as_ref().map(|pair| pair.0),
            commands.len(),
        );
        let mut matches: Vec<_> = order
            .iter()
            .filter_map(|i| commands[i].map(|pair| Entry::Command(pair.1)))
            .collect();
        let count = matches.len();
        if lists_skills(registry, word) {
            matches.extend(
                super::skills_menu::matching(skills, &word[1..])
                    .into_iter()
                    .map(Entry::Skill),
            );
        }
        (!matches.is_empty()).then(|| Self {
            navigation: menu_frame::Navigation::new(query),
            word: query.len() - word.len(),
            // A query is a slash line, so the kind is the slash one.
            trigger: Trigger::Slash,
            matches,
            commands: count,
            exact: names_exactly(registry, word),
            words: names_with_words(registry, word),
            blank: word.contains([' ', '\t']),
            selected: 0,
            window_start: 0,
        })
    }

    pub(crate) fn refresh(&mut self, query: &str, skills: &[Skill]) -> bool {
        let Some(mut next) = Self::open(query, skills) else {
            return false;
        };
        if self.navigation == next.navigation {
            next.selected = self.selected.min(next.matches.len() - 1);
            next.window_start = self.window_start;
            next.follow();
        }
        *self = next;
        true
    }

    /// The trigger it belongs to.
    pub(crate) fn trigger(&self) -> Trigger {
        self.trigger
    }

    /// Which match is marked, and how many there are: what a session's cases
    /// read a move off.
    #[cfg(test)]
    pub(crate) fn marked(&self) -> (usize, usize) {
        (self.selected, self.matches.len())
    }

    /// The menu's shape on a screen `terminal_rows` tall, under a composer
    /// `input_extra` rows taller than one (`slashMenuLayoutForCounts`,
    /// `picker_presentation.zig:754-771@481104fd`, handed
    /// `geometry.input_extra` by `surface_frame.zig:543-551`).
    ///
    /// A draft that opens a menu is more than one row whenever line breaks
    /// come before its slash word, or enough blanks to wrap ([`query_of`]).
    /// `banner_rows`, upstream's third input, is its steering banner, which
    /// xfx does not have.
    fn layout(&self, terminal_rows: u16, input_extra: u16) -> Layout {
        let budget = row_budget(terminal_rows, input_extra);
        Layout::new(self.matches.len(), self.selected, self.window_start, budget)
    }

    /// The menu's rows, top first, exactly as many as [`Self::height`] says.
    ///
    /// **One layout for both**, the same rule the approval panel is built on:
    /// the height the band solved its geometry from is this list's length, so a
    /// row painted without a row of geometry to put it on -- or a row of
    /// geometry with nothing painted into it -- is not a state this can reach.
    /// The two rules round it are the band's, not the menu's.
    ///
    /// `categories` is `/settings`' `Slash menu categories`: off, no row has a
    /// category column and the summaries have the whole width
    /// (`slashMenuRowContent`'s `include_metadata`,
    /// `picker_presentation.zig:1242-1266`, read at `paint_plan.zig:844-881`).
    pub(crate) fn rows(
        &self,
        cols: u16,
        terminal_rows: u16,
        input_extra: u16,
        palette: Palette,
        categories: bool,
    ) -> Vec<String> {
        menu_frame::Frame {
            title: if self.commands == self.matches.len() {
                "commands"
            } else {
                "results"
            },
            tab: None,
            selected: self.selected,
            layout: self.layout(terminal_rows, input_extra),
            empty: ["", ""],
            flex_description: true,
        }
        .paint(
            self.matches.len(),
            |index| {
                let entry = &self.matches[index];
                [entry.label(), entry.summary(), entry.category(categories)]
            },
            cols,
            palette,
        )
    }

    /// How many rows the band has to give it.
    pub(crate) fn height(&self, terminal_rows: u16, input_extra: u16) -> u16 {
        self.layout(terminal_rows, input_extra).rows
    }

    /// Where the slash word begins in the draft: past the blanks a skill's
    /// token leaves in place (`bindSelectedSlashSkill`'s `leading_ws`,
    /// `app_input_runtime.zig:2464-2468@481104fd`).
    pub(crate) fn word_start(&self) -> usize {
        self.word
    }

    /// What one keystroke does to it.
    pub(crate) fn apply(&mut self, action: PickerAction) -> PickerOutcome {
        match action {
            PickerAction::Up => {
                self.advance(false);
                PickerOutcome::Changed
            }
            PickerAction::Down => {
                self.advance(true);
                PickerOutcome::Changed
            }
            PickerAction::Complete => match &self.matches[self.selected] {
                Entry::Skill(skill) => PickerOutcome::Bind(skill.clone()),
                Entry::Command(_) if self.words => PickerOutcome::Changed,
                Entry::Command(found) => PickerOutcome::Complete(found.label),
            },
            PickerAction::Submit => match &self.matches[self.selected] {
                // A line that **is** a command's name runs a command on
                // Enter, whichever row is marked: upstream binds a skill row
                // only when no command matches exactly
                // (`submitSlashPickerSelection`'s `matchExact`,
                // `app_input_runtime.zig:2366-2374@481104fd`), and its submit
                // takes the mark modulo the commands -- or, with none listed,
                // the line as typed (`resolveSlashSubmission`,
                // `input_submit_runtime.zig:1818-1823`).
                Entry::Skill(_) if self.exact => match self.commands {
                    0 => PickerOutcome::Typed,
                    commands => match &self.matches[self.selected % commands] {
                        Entry::Command(found) => self.enter(found),
                        Entry::Skill(skill) => PickerOutcome::Bind(skill.clone()),
                    },
                },
                Entry::Skill(skill) => PickerOutcome::Bind(skill.clone()),
                Entry::Command(_) if self.words => PickerOutcome::Typed,
                Entry::Command(found) => self.enter(found),
            },
            PickerAction::Escape => PickerOutcome::Dismiss,
        }
    }

    /// What Enter does with the row `found`: runs it, or writes it with a space
    /// to wait for the argument it needs. A name with a blank after it was sent
    /// on purpose, so it runs and says how it is used
    /// (`submitSlashPickerSelection`, `app_input_runtime.zig:4562-4616@v0.0.21`).
    fn enter(&self, found: &Match) -> PickerOutcome {
        if found.spec.requires_args && !self.blank {
            PickerOutcome::Complete(found.label)
        } else {
            PickerOutcome::Run(found.label)
        }
    }

    fn follow(&mut self) {
        self.window_start = Layout::new(
            self.matches.len(),
            self.selected,
            self.window_start,
            MOST_COMMAND_ROWS + HEADER_ROWS,
        )
        .window
        .start;
    }

    /// Moves the mark a page of `rows` (`routeComposerVertical` with `page`,
    /// `input_completion_runtime.zig:209-262`): past either end it goes to the
    /// other end however far it was asked to go, as upstream's
    /// `advanceSelection` does with any delta (`list_window.zig:40-48`).
    pub(crate) fn page(&mut self, down: bool, rows: u16) {
        let count = self.matches.len();
        let rows = i64::from(rows.max(1));
        self.selected = advanced(self.selected, count, if down { rows } else { -rows });
        self.follow();
    }

    /// Moves the mark one row, wrapping at both ends, and scrolls the window
    /// only as far as keeps the mark in view (`list_window.zig:40-48`,
    /// `advanceSelection`).
    fn advance(&mut self, down: bool) {
        let count = self.matches.len();
        self.selected = if down {
            (self.selected + 1) % count
        } else {
            (self.selected + count - 1) % count
        };
        self.follow();
    }
}

/// What the hint row says while the menu is up, on a screen `cols` wide.
pub(crate) fn key_help(cols: u16) -> &'static str {
    keys_that_fit(&KEY_HELP, cols)
}

/// The widest of `variants` that fits a screen `cols` wide, and the last when
/// none does (`widestFittingHint`, `input_presentation.zig:951` v0.0.21).
pub(super) fn keys_that_fit(variants: &[&'static str], cols: u16) -> &'static str {
    variants
        .iter()
        .copied()
        .find(|candidate| cells(candidate) <= usize::from(cols))
        .or(variants.last().copied())
        .unwrap_or_default()
}

/// The rows a screen `terminal_rows` tall gives the menu under a composer
/// `input_extra` rows past its first (`inlinePickerRowBudgetCapped`,
/// `picker_presentation.zig:793-803@481104fd`).
///
/// What is left after the band's fixed rows, the composer's extra ones and
/// [`MINIMUM_TRANSCRIPT_ROWS`] of document, at most [`MOST_COMMAND_ROWS`] plus
/// the header, and **never none**: a screen too short for the reserve still
/// gets one row, because a completion can always show fewer matches -- it
/// never has to be refused.
fn row_budget(terminal_rows: u16, input_extra: u16) -> u16 {
    room(terminal_rows, input_extra).min(MOST_COMMAND_ROWS + HEADER_ROWS)
}

/// The same before the most rows a menu takes, for one that has its own most.
pub(super) fn room(terminal_rows: u16, input_extra: u16) -> u16 {
    terminal_rows
        .saturating_sub(FIXED_ROWS.saturating_add(input_extra))
        .saturating_sub(MINIMUM_TRANSCRIPT_ROWS)
        .max(1)
}

/// Where a mark at `current` lands after a move of `delta` over `count` rows
/// (`advanceSelection`, `list_window.zig:40-48`): past either end it goes to
/// the **other** end, however far past it was asked to go -- so a page from
/// the last row is the first one, not a page into the list.
pub(super) fn advanced(current: usize, count: usize, delta: i64) -> usize {
    if count == 0 {
        return 0;
    }
    let count = i64::try_from(count).unwrap_or(i64::MAX);
    let current = i64::try_from(current).unwrap_or(0) % count;
    let next = current.saturating_add(delta);
    let next = if next < 0 {
        count - 1
    } else if next >= count {
        0
    } else {
        next
    };
    usize::try_from(next).unwrap_or(0)
}

/// Where a window of `rows` over `count` matches starts once `selected` is
/// kept in it, moving from `current` only as far as it has to
/// (`list_window.zig:50-62`, `updateEdgeStart`).
pub(super) fn edge_start(current: usize, count: usize, selected: usize, rows: u16) -> usize {
    let rows = usize::from(rows);
    if count == 0 || rows == 0 || count <= rows {
        return 0;
    }
    let selected = selected.min(count - 1);
    let start = current.min(count - rows);
    if selected < start {
        selected
    } else if selected >= start + rows {
        selected + 1 - rows
    } else {
        start
    }
}

/// How many cells `text` takes, by the measure the painter cuts with.
pub(super) fn cells(text: &str) -> usize {
    usize::from(super::wrap::width(text))
}

/// Spaces onto `row` until it is `target` cells wide, colours not counted
/// (`appendSpacesToVisibleWidth`, `picker_presentation.zig:1406-1409`).
pub(super) fn pad_to(row: &mut String, target: usize) {
    let mut width = cells(row);
    while width < target {
        row.push(' ');
        width += 1;
    }
}

/// `text` in at most `budget` cells, its tail swapped for an ellipsis when it
/// does not fit (`appendSingleLineEllipsized`, `row_text.zig:60-101`).
pub(super) fn ellipsized(text: &str, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    if cells(text) <= budget {
        return text.to_string();
    }
    if budget == 1 {
        return ELLIPSIS.to_string();
    }
    // Below the text's own width here, which is itself a `u16`, so the
    // narrowing cannot fail.
    let keep = u16::try_from(budget - 1).unwrap_or(u16::MAX);
    format!("{}{ELLIPSIS}", super::frame::clip(text, keep))
}

fn lists_skills(registry: &[SlashSpec], word: &str) -> bool {
    word.find(BLANKS).is_none_or(|end| {
        let command = &word[..end];
        !registry
            .iter()
            .any(|spec| spec.name == command || spec.aliases.contains(&command))
    })
}

fn found(spec: &'static SlashSpec, query: &str) -> Option<(fuzzy_match::Match, Match)> {
    let mut fields = [Field::name(spec.name); fuzzy_match::RANKED_FIELD_LIMIT];
    let mut count = 1;
    for (field, alias) in fields[1..].iter_mut().zip(spec.aliases) {
        *field = Field::name(alias);
        count += 1;
    }
    let hit = fuzzy_match::of(query, &fields[..count])?;
    let label = if hit.field == 0 {
        spec.name
    } else {
        spec.aliases[hit.field - 1]
    };
    Some((
        hit,
        Match {
            spec,
            rank: hit.tier,
            label,
        },
    ))
}

/// What completing `name` puts in the composer.
///
/// A command that takes an argument is completed **with the space**, because
/// the next thing the user types is the argument and a menu that made them
/// press the space bar would have done half a job. One that takes none is
/// completed exactly, so Enter runs it. An alias takes an argument when its
/// command does (`slashCompletionHasArgs`, `command_specs.zig:674-685`).
pub(crate) fn completed(name: &str) -> String {
    if SLASH_REGISTRY
        .iter()
        .any(|spec| spec.has_args && (spec.name == name || spec.aliases.contains(&name)))
    {
        return format!("{name} ");
    }
    name.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::theme::Drawn as _;

    #[test]
    fn a_move_past_either_end_lands_on_the_other_end() {
        // `advanceSelection` (`list_window.zig:40-48`): however far past.
        assert_eq!(advanced(0, 9, -1), 8);
        assert_eq!(advanced(0, 9, -11), 8);
        assert_eq!(advanced(8, 9, 1), 0);
        assert_eq!(advanced(3, 9, 11), 0);
        assert_eq!(advanced(3, 9, 2), 5);
        assert_eq!(advanced(0, 0, 1), 0);
    }

    use crate::interactive::{Slash, SlashSpec, SLASH_REGISTRY};

    use super::super::theme::Mode;

    /// The palette every row below is painted in: an undecided terminal's.
    const PALETTE: Palette = Palette { mode: Mode::Dark };

    /// What the marked row opens with: upstream's `selected_completion_style`
    /// (`core/shared/theme.zig:97`).
    const MARKED: &str = "\u{1b}[1;38;5;255m";

    /// What every other row, and the header, opens with: `dim_style`
    /// (`core/shared/theme.zig:85`).
    const DIM: &str = "\u{1b}[38;5;245m";

    const RESET: &str = "\u{1b}[0m";

    /// A registry that produces all three ranks for one query.
    ///
    /// The live one cannot: no canonical name is `/ex` or begins with it, so
    /// `/ex` has no exact or prefix name to rank beside `/exit`. Rather than
    /// assert a third of the order and call it the order, the ranking is asked
    /// the whole question here and the **live** alias path is asserted
    /// separately, below, against `SLASH_REGISTRY` itself.
    static THREE_TIERS: &[SlashSpec] = &[
        named("/annex"),
        SlashSpec {
            aliases: &["/exit"],
            ..named("/settle")
        },
        named("/ex"),
        named("/exercise"),
    ];

    /// A registry whose widest name scrolls out of view.
    static SCROLLING: &[SlashSpec] = &[
        named("/a"),
        named("/the-widest"),
        named("/b"),
        named("/c"),
        named("/d"),
        named("/e"),
        named("/f"),
        named("/g"),
    ];

    /// A row of a test registry: a name and nothing else worth reading.
    const fn named(name: &'static str) -> SlashSpec {
        SlashSpec {
            command: Slash::Help,
            name,
            aliases: &[],
            help_entry: name,
            summary: "a summary",
            category: "General",
            has_args: false,
            requires_args: false,
        }
    }

    fn command(entry: &Entry) -> &Match {
        match entry {
            Entry::Command(found) => found,
            Entry::Skill(skill) => panic!("a skill row, {}, where a command was meant", skill.name),
        }
    }

    fn labels(picker: &Picker) -> Vec<&'static str> {
        picker
            .matches
            .iter()
            .map(|entry| command(entry).label)
            .collect()
    }

    fn ranks(picker: &Picker) -> Vec<Rank> {
        picker
            .matches
            .iter()
            .map(|entry| command(entry).rank)
            .collect()
    }

    /// The text of a row with its colours taken out.
    fn plain(row: &str) -> String {
        let mut out = String::new();
        let mut rest = row;
        while !rest.is_empty() {
            if let Some(len) = super::super::pacer::escape_at(rest) {
                rest = &rest[len..];
                continue;
            }
            let mut characters = rest.chars();
            out.extend(characters.next());
            rest = characters.as_str();
        }
        out
    }

    /// The column a command row's summary starts in: past the indent, the
    /// name, and the spaces after it.
    fn summary_column(row: &str) -> usize {
        let text = plain(row);
        let after_indent = &text[INDENT.len()..];
        let name = after_indent.find(' ').expect("a gap after the name");
        let rest = &after_indent[name..];
        INDENT.len() + name + (rest.len() - rest.trim_start().len())
    }

    /// A picker on the live registry with the mark moved `downs` rows.
    fn walked(query: &str, downs: usize) -> Picker {
        let mut picker = Picker::open(query, &[]).expect("a query that matches");
        for _ in 0..downs {
            assert_eq!(picker.apply(PickerAction::Down), PickerOutcome::Changed);
        }
        picker
    }

    #[test]
    fn a_primary_prefix_precedes_an_alias_in_the_same_tier() {
        let picker = Picker::over(THREE_TIERS, "/ex", &[]).expect("four matches");
        // The primary name outranks an alias on the same tier. The
        // leading slash participates in literal matches, then the query
        // can match at word boundaries.
        assert_eq!(labels(&picker), ["/ex", "/exercise", "/exit", "/annex"]);
        assert_eq!(
            ranks(&picker),
            [Rank::Exact, Rank::Prefix, Rank::Prefix, Rank::Words]
        );
        let live = Picker::open("/e", &[]).expect("alias and primary name");
        assert_eq!(command(&live.matches[0]).spec.name, "/effort");
        assert_eq!(command(&live.matches[1]).spec.name, "/quit");
        assert_eq!(command(&live.matches[1]).label, "/exit");
        assert_eq!(&ranks(&live)[..2], &[Rank::Prefix, Rank::Prefix]);
        assert!(live.matches[2..]
            .iter()
            .all(|entry| command(entry).rank < Rank::Prefix));
        assert!(labels(&live).contains(&"/help"));
        assert!(labels(&live).contains(&"/version"));
        // The slash is not a letter of any name: a second one finds nothing.
        assert!(Picker::open("//", &[]).is_none());
    }

    #[test]
    fn dismissal_survives_query_growth_until_the_trigger_kind_changes() {
        let mut dismissed = Dismissed::default();
        assert!(dismissed.admits(Trigger::of("/he")));
        dismissed.dismiss(Trigger::Slash);
        // The query grows; the dismissal is about the trigger, not the text.
        assert!(!dismissed.admits(Trigger::of("/hel")));
        assert!(!dismissed.admits(Trigger::of("/help")));
        // A blank after the word, or before it, is still the kind
        // (`suppressionAfterEdit` against `inlinePickerTriggerKind`,
        // `picker_state.zig:520-532`, `:293-294@481104fd`): `/help ` and back
        // to `/help` is not a new menu.
        assert!(!dismissed.admits(Trigger::of("/help ")));
        assert!(!dismissed.admits(Trigger::of("/help me")));
        assert!(!dismissed.admits(Trigger::of("/help")));
        assert!(!dismissed.admits(Trigger::of("\n  /help")));
        // The trigger goes away, and with it the dismissal.
        assert!(!dismissed.admits(Trigger::of("")));
        assert!(dismissed.admits(Trigger::of("/h")));
        dismissed.dismiss(Trigger::Slash);
        assert!(!dismissed.admits(Trigger::of("say /h")));
        assert!(dismissed.admits(Trigger::of("  /h")));
    }

    #[test]
    fn a_slash_word_past_spaces_tabs_and_line_breaks_is_the_query() {
        // `inlinePickerTriggerKind`'s trimmed draft (`picker_state.zig:293-294`)
        // and `slashCompletionPrefix` (`command_specs.zig:568-576@481104fd`):
        // upstream skips exactly ` `, `\t`, `\r` and `\n` before the slash.
        let bare = Picker::open("/he", &[]).expect("a query that matches");
        for draft in ["  /he", "\n/he", "\t/he", "\r\n/he", " \t\n\n /he"] {
            assert_eq!(Trigger::of(draft), Some(Trigger::Slash), "{draft:?}");
            assert_eq!(query_of(draft), Some("/he"), "{draft:?}");
            let picker = Picker::open(draft, &[]).expect("the blanks are skipped");
            assert_eq!(labels(&picker), labels(&bare), "{draft:?}");
            // Built for the whole draft, so a blank edited is a new query; the
            // word is where a skill's token goes.
            assert_eq!(picker.navigation, menu_frame::Navigation::new(draft));
            assert_eq!(picker.word_start(), draft.len() - "/he".len(), "{draft:?}");
        }
        // The header reads the word: a bare slash past blanks still says
        // `type to filter` (`fx-p5-slash-leading-ws-short-18x80-four-all`).
        let header = |draft: &str| {
            let picker = Picker::open(draft, &[]).expect("every command");
            plain(&picker.rows(120, 40, 0, PALETTE, true)[0])
        };
        assert_eq!(header("\n\n\n/"), header("/"));
        assert_eq!(header("  /"), "commands");
        // Other blanks are not upstream's four.
        for draft in ["\u{a0}/he", "\u{b}/he", "\u{c}/he", "\u{3000}/he", "x/he"] {
            assert_eq!(Trigger::of(draft), None, "{draft:?}");
            assert_eq!(query_of(draft), None, "{draft:?}");
            assert!(Picker::open(draft, &[]).is_none(), "{draft:?}");
        }
        // A slash word after other words is the ghost's
        // (`super::inline_completion::slash_word`), never the menu's.
        assert_eq!(Trigger::of("say /he"), None);
        assert_eq!(query_of("say /he"), None);
        // The kind outlives a blank after the word. The query goes on past it
        // for a name no command has, and for one that takes an argument
        // (`slashCompletionPrefix`, `command_specs.zig:568-576@481104fd`) --
        // trailing whitespace does not hide a matching command.
        for draft in ["/he ", "  /model acme", "\n/he\nx", "/he\t"] {
            assert_eq!(Trigger::of(draft), Some(Trigger::Slash), "{draft:?}");
            assert_eq!(
                query_of(draft),
                Some(draft.trim_start_matches(BLANKS)),
                "{draft:?}"
            );
            assert_eq!(
                Picker::open(draft, &[]).is_some(),
                draft.trim() == "/he",
                "{draft:?}"
            );
        }
        // `/help` takes none: its line is nobody's past the blank.
        assert_eq!(Trigger::of("/help me"), Some(Trigger::Slash));
        assert_eq!(query_of("/help me"), None);
    }

    #[test]
    fn past_a_blank_the_query_goes_on_for_a_name_nobody_has_or_one_with_an_argument() {
        // `slashCompletionPrefix` (`command_specs.zig:568-576@481104fd`) over
        // `registry.lookup` (`src/core/mods/registry.zig:42-55`): the word
        // before the blank looked up exactly, case kept, its name or an alias.
        for (draft, query) in [
            ("/git log", Some("/git log")),
            ("  /git  log ", Some("/git  log ")),
            ("/rename notes", Some("/rename notes")),
            ("/rename ", Some("/rename ")),
            ("/img x", Some("/img x")),
            ("/Help x", Some("/Help x")),
            ("/ ", Some("/ ")),
            // No argument: the alias's command's, too.
            ("/help x", None),
            ("/clear the notes", None),
            ("/exit now", None),
            ("/balance x", None),
            // Anchored: the argument lists', never the skills'
            // (`argCompletionAnchor`, `:636-644`).
            ("/statusline bell", None),
            ("/sound the", None),
            ("/permissions x", None),
            ("/workspace\tx", None),
            ("/allowlist bogus words", None),
            ("/mcp x", None),
            ("/mcp\tx", None),
            // The command, then a blank: `/statuslinex` is no command.
            ("/statuslinex bell", Some("/statuslinex bell")),
        ] {
            assert_eq!(query_of(draft), query, "{draft:?}");
        }
        // A word nothing names is matched whole, the blank and all: no command
        // answers it.
        let skills = [skill(
            "release-notes",
            "Write release notes from the git log",
            crate::skills::Source::WorkspaceShared,
        )];
        let picker = Picker::open("/git log", &skills).expect("the skill");
        assert_eq!((picker.commands, picker.marked()), (0, (0, 1)));
        assert_eq!(
            plain(&picker.rows(120, 40, 0, PALETTE, true)[0]).trim_end(),
            "results"
        );
        assert!(Picker::open("/statusline git log", &skills).is_none());
        // A slash and a blank searches for nothing, which every skill
        // answers, and is not the bare slash's `type to filter`.
        let all = Picker::open("/ ", &skills).expect("every skill");
        assert_eq!(
            plain(&all.rows(120, 40, 0, PALETTE, true)[0]).trim_end(),
            "results"
        );
    }

    #[test]
    fn enter_on_a_skill_row_binds_it_unless_the_line_is_a_commands_name() {
        // `submitSlashPickerSelection` (`app_input_runtime.zig:2366-2396@481104fd`):
        // `matchExact` on the line, a blank or a tab after the name included
        // (`matchesCommandToken`, `src/core/mods/registry.zig:69-78`).
        for (prefix, exact) in [
            ("/rename", true),
            ("/rename ", true),
            ("/rename \t ", true),
            ("/img ", true),
            ("/rename x", false),
            ("/rename\n", false),
            ("/ren", false),
            ("/Rename ", false),
        ] {
            assert_eq!(names_exactly(SLASH_REGISTRY, prefix), exact, "{prefix:?}");
        }
        let tidy = skill(
            "tidy",
            "Clear the notes and rename the help",
            crate::skills::Source::WorkspaceShared,
        );
        let skills = [tidy.clone()];
        // A name and a blank: no command row, so the line as typed.
        // The known command owns its argument, including the blank.
        let spaced = Picker::open("/rename ", &skills).expect("the command");
        assert_eq!(labels(&spaced), ["/rename"]);
        assert!(Picker::open("/rename the help", &skills).is_none());
        let mut words = Picker::open("/the help", &skills).expect("skill by description");
        assert_eq!(
            words.apply(PickerAction::Submit),
            PickerOutcome::Bind(tidy.clone())
        );
        let mut name = Picker::open("/rename", &skills).expect("the command and the skill");
        assert_eq!(name.apply(PickerAction::Down), PickerOutcome::Changed);
        assert_eq!(
            name.apply(PickerAction::Submit),
            PickerOutcome::Run("/rename")
        );
    }

    #[test]
    fn words_typed_after_a_commands_name_are_kept_by_enter_and_tab() {
        // `keepsTypedArguments`, `command_specs.zig` v0.0.21: every word of
        // these is found in the name `/rename`, and is a title all the same.
        for line in ["/rename name", "  /rename name re", "/rename \"\""] {
            let mut open = Picker::open(line, &[]).expect("the row of /rename");
            assert_eq!(labels(&open), ["/rename"], "{line:?}");
            assert_eq!(open.apply(PickerAction::Submit), PickerOutcome::Typed);
            assert_eq!(open.apply(PickerAction::Complete), PickerOutcome::Changed);
        }
        for line in ["/rename ", "/renam"] {
            let mut open = Picker::open(line, &[]).expect("the row of /rename");
            assert_eq!(
                open.apply(PickerAction::Submit),
                PickerOutcome::Run("/rename"),
                "{line:?}"
            );
        }
    }

    #[test]
    fn picker_rows_and_height_come_from_one_layout() {
        for (rows, cols) in [(24_u16, 80_u16), (7, 20), (40, 200), (10, 24), (13, 30)] {
            for query in ["/", "/e", "/q", "/exit"] {
                let picker = Picker::open(query, &[]).expect("a query that matches");
                let painted = picker.rows(cols, rows, 0, PALETTE, true);
                assert_eq!(
                    usize::from(picker.height(rows, 0)),
                    painted.len(),
                    "{query} on {rows}x{cols}"
                );
                // Every row ends a cell short of the edge, as upstream's do.
                assert!(
                    painted
                        .iter()
                        .all(|row| super::super::wrap::width(row) < cols),
                    "{query} on {rows}x{cols}: {painted:?}"
                );
            }
        }
    }

    #[test]
    fn the_budget_is_upstreams_and_never_refuses_a_menu() {
        // `inlinePickerRowBudget`: five fixed rows and five rows of document
        // off the screen, at most six commands and the header's two rows, at
        // least one row. Spelled out rather than recomputed from the
        // constants, so a constant that drifted fails here.
        for (rows, budget) in [
            (7, 1),
            (10, 1),
            (11, 1),
            (12, 2),
            (13, 3),
            (17, 7),
            (18, 8),
            (24, 8),
            (40, 8),
        ] {
            assert_eq!(row_budget(rows, 0), budget, "{rows} rows");
        }
        let picker = Picker::open("/", &[]).expect("every command");
        assert_eq!(picker.height(40, 0), 8, "header, blank, six commands");
        assert_eq!(picker.height(12, 0), 2, "two commands and no header");
        assert_eq!(picker.height(7, 0), 1, "the shortest screen still has one");
    }

    #[test]
    fn the_budget_leaves_a_taller_composer_its_rows() {
        // `inlinePickerRowBudgetCapped` (`picker_presentation.zig:793-803@481104fd`):
        // `input_extra` -- the composer's rows past its first -- comes off the
        // screen with the five fixed rows, and still never below one row.
        for (rows, extra, budget) in [
            (18, 0, 8),
            (18, 1, 7),
            (18, 3, 5),
            (24, 3, 8),
            (24, 7, 7),
            (13, 1, 2),
            (12, 1, 1),
            (12, 9, 1),
            (40, u16::MAX, 1),
        ] {
            assert_eq!(
                row_budget(rows, extra),
                budget,
                "{rows} rows, {extra} extra"
            );
        }
        let picker = Picker::open("\n\n\n/he", &[]).expect("a query that matches");
        assert_eq!(picker.height(18, 3), 5, "header, blank, three commands");
        assert_eq!(picker.rows(80, 18, 3, PALETTE, true).len(), 5);
        assert_eq!(picker.height(13, 1), 2, "two commands and no header");
    }

    #[test]
    fn a_bare_slash_has_five_commands_and_the_remaining_count() {
        let picker = Picker::open("/", &[]).unwrap();
        let rows = picker.rows(120, 40, 0, PALETTE, true).drawn();
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0], format!("{DIM}commands{RESET}"));
        assert_eq!(rows[1], "");
        for (row, spec) in rows[2..7].iter().zip(SLASH_REGISTRY) {
            let text = plain(row);
            assert!(text.starts_with(&format!("  {} ", spec.name)), "{text:?}");
            assert!(text.contains(spec.summary), "{text:?}");
            assert!(text.ends_with(spec.category), "{text:?}");
        }
        assert_eq!(
            plain(&rows[7]),
            format!("  ↓ {} more", SLASH_REGISTRY.len() - 5)
        );
    }

    #[test]
    fn the_marked_row_is_bright_and_the_rest_are_dim() {
        let rows = walked("/", 2).rows(120, 40, 0, PALETTE, true).drawn();
        assert!(rows[4].starts_with(&format!("{MARKED}  /new ")));
        assert!(rows[4].ends_with(&format!("Session{RESET}")));
        assert!(rows[4].contains("start a fresh session"));
        assert!(!rows[4].contains(DIM));
        for (index, row) in rows.iter().enumerate().skip(2) {
            if index != 4 {
                assert!(
                    row.starts_with(DIM) && row.ends_with(RESET) && !row.contains(MARKED),
                    "{row:?}"
                );
            }
        }
    }

    #[test]
    fn the_window_scrolls_at_its_edge_and_only_there() {
        let mut picker = walked("/", 4);
        assert_eq!(picker.layout(40, 0).window, Window { start: 0, end: 5 });
        picker.apply(PickerAction::Down);
        assert_eq!(picker.layout(40, 0).window, Window { start: 1, end: 6 });
        let rows = picker.rows(120, 40, 0, PALETTE, true).drawn();
        assert!(rows[6].starts_with(MARKED));
        assert!(plain(&rows[6]).starts_with(&format!("  {}", SLASH_REGISTRY[5].name)));
        assert_eq!(
            plain(&rows[7]),
            format!("  ↓ {} more", SLASH_REGISTRY.len() - 6)
        );
        picker.apply(PickerAction::Up);
        assert_eq!(picker.layout(40, 0).window, Window { start: 1, end: 6 });
        assert!(picker.rows(120, 40, 0, PALETTE, true).drawn()[5].starts_with(MARKED));
        let last = SLASH_REGISTRY.len() - 1;
        while picker.selected < last {
            picker.apply(PickerAction::Down);
        }
        assert_eq!(
            picker.layout(40, 0).window,
            Window {
                start: last - 4,
                end: last + 1
            }
        );
        let rows = picker.rows(120, 40, 0, PALETTE, true).drawn();
        assert!(plain(&rows[6]).starts_with("  /quit"));
        assert!(rows[7].is_empty());
        picker.apply(PickerAction::Down);
        assert_eq!(picker.selected, 0);
        assert_eq!(picker.layout(40, 0).window, Window { start: 0, end: 5 });
    }

    #[test]
    fn the_name_column_is_stable_after_the_widest_name_scrolls_out() {
        let quit = Picker::open("/q", &[]).unwrap();
        assert_eq!(
            summary_column(&quit.rows(120, 40, 0, PALETTE, true)[2]),
            2 + 5 + 6
        );
        let mut picker = Picker::over(SCROLLING, "/", &[]).unwrap();
        let top = picker.rows(120, 40, 0, PALETTE, true);
        for _ in 0..7 {
            picker.apply(PickerAction::Down);
        }
        let scrolled = picker.rows(120, 40, 0, PALETTE, true);
        assert!(scrolled.iter().all(|s| !s.contains("/the-widest")));
        assert_eq!(summary_column(&top[2]), 2 + "/the-widest".len() + 6);
        assert_eq!(summary_column(&top[2]), summary_column(&scrolled[2]));
    }

    #[test]
    fn a_filtered_menu_keeps_its_height_with_blank_rows() {
        let picker = Picker::open("/q", &[]).expect("one command");
        let rows = picker.rows(120, 40, 0, PALETTE, true).drawn();
        assert_eq!(rows.len(), 8, "the menu shrank with the list");
        // No `type to filter` once something is typed, and no range while
        // everything fits.
        assert_eq!(rows[0], format!("{DIM}commands{RESET}"));
        assert_eq!(rows[1], "");
        assert!(rows[2].starts_with(MARKED), "{:?}", rows[2]);
        assert_eq!(
            plain(&rows[2]),
            "  /quit      exit the interactive shell      General"
        );
        assert!(rows[3..].iter().all(String::is_empty), "{rows:?}");
    }

    #[test]
    fn a_screen_with_two_rows_or_fewer_drops_the_header() {
        let picker = Picker::open("/", &[]).expect("every command");
        let rows = picker.rows(80, 12, 0, PALETTE, true).drawn();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].starts_with(MARKED), "{rows:?}");
        assert!(plain(&rows[0]).starts_with("  /help"), "{rows:?}");
        assert_eq!(
            plain(&rows[1]),
            format!("  ↓ {} more", SLASH_REGISTRY.len() - 1)
        );
        let rows = picker.rows(80, 11, 0, PALETTE, true).drawn();
        assert_eq!(rows.len(), 1);
        assert!(plain(&rows[0]).starts_with("  /help"));
        let rows = picker.rows(80, 13, 0, PALETTE, true).drawn();
        assert_eq!(rows.len(), 3);
        assert_eq!(plain(&rows[0]), "commands");
        assert_eq!(rows[1], "");
        assert!(plain(&rows[2]).starts_with("  /help"));
    }

    #[test]
    fn a_narrow_screen_drops_the_category_and_cuts_the_summary() {
        let picker = Picker::open("/mo", &[]).unwrap();
        let row = plain(&picker.rows(32, 18, 0, PALETTE, true)[2]);
        assert!(!row.contains("Model"), "{row:?}");
        assert!(row.ends_with('…'));
        assert_eq!(cells(&row), 31);
        let tiny = picker.rows(6, 40, 0, PALETTE, true);
        assert_eq!(plain(&tiny[0]), "comm…");
        assert!(tiny.iter().all(|row| cells(row) < 6));
    }

    #[test]
    fn with_categories_off_no_row_has_one_and_the_summary_takes_the_width() {
        // `/settings`' `Slash menu categories` off
        // (`fx-settings-cats-40x120-popup-off`: `  /help     show available
        // slash commands` and nothing at the right).
        let picker = Picker::open("/", &[]).expect("all");
        let shown = picker.rows(120, 40, 0, PALETTE, true).drawn();
        let hidden = picker.rows(120, 40, 0, PALETTE, false).drawn();
        assert_eq!(shown[0], hidden[0], "the header does not change");
        assert!(
            plain(&shown[2]).trim_end().ends_with("General"),
            "{:?}",
            shown[2]
        );
        for row in &hidden[2..] {
            let text = plain(row);
            for category in crate::interactive::SLASH_CATEGORIES {
                assert!(!text.trim_end().ends_with(category), "{text:?}");
            }
        }
        assert_eq!(
            hidden[2],
            format!(
                "{MARKED}  /help{}show available slash commands{RESET}",
                " ".repeat(summary_column(&hidden[2]) - 7)
            )
        );
        // On a narrow screen the summary keeps the room a category would have
        // taken.
        let narrow = Picker::open("/mo", &[]).expect("one command");
        let row = plain(&narrow.rows(42, 18, 0, PALETTE, false)[2]);
        assert_eq!(row.chars().count(), 41, "{row:?}");
    }

    #[test]
    fn the_key_help_is_upstreams_and_fits_the_screen() {
        assert_eq!(
            key_help(120),
            "\u{2191}\u{2193} navigate     enter use     esc close"
        );
        assert_eq!(
            key_help(38),
            "\u{2191}\u{2193} navigate  enter use  esc close"
        );
        assert_eq!(key_help(23), "\u{2191}\u{2193} move  enter use  esc");
        assert_eq!(key_help(20), "enter use  esc close");
        assert_eq!(key_help(12), "enter esc");
        for cols in 9..60 {
            assert!(cells(key_help(cols)) <= usize::from(cols), "{cols}");
        }
    }

    #[test]
    fn a_query_that_names_nothing_opens_no_picker() {
        assert!(Picker::open("/zzz", &[]).is_none());
        assert!(
            Picker::open("/login", &[]).is_none(),
            "no xfx name has `login` in it"
        );
        assert!(Trigger::of("say /help to me").is_none());
        assert!(Picker::open("/model acme", &[]).is_none());
    }

    #[test]
    fn completing_a_command_that_takes_an_argument_leaves_room_for_one() {
        assert_eq!(completed("/model"), "/model ");
        assert_eq!(completed("/help"), "/help");
        assert_eq!(completed("/exit"), "/exit");
        for spec in SLASH_REGISTRY {
            assert!(completed(spec.name).starts_with(spec.name), "{}", spec.name);
        }
    }

    #[test]
    fn the_marked_row_is_the_one_tab_and_enter_take() {
        let mut picker = Picker::open("/", &[]).expect("every command");
        assert_eq!(
            picker.apply(PickerAction::Complete),
            PickerOutcome::Complete("/help")
        );
        assert_eq!(picker.apply(PickerAction::Down), PickerOutcome::Changed);
        assert_eq!(
            picker.apply(PickerAction::Complete),
            PickerOutcome::Complete("/clear")
        );
        assert_eq!(
            picker.apply(PickerAction::Submit),
            PickerOutcome::Run("/clear")
        );
        // Up from the top wraps.
        assert_eq!(picker.apply(PickerAction::Up), PickerOutcome::Changed);
        assert_eq!(picker.apply(PickerAction::Up), PickerOutcome::Changed);
        assert_eq!(
            picker.apply(PickerAction::Complete),
            PickerOutcome::Complete("/quit")
        );
        assert_eq!(picker.apply(PickerAction::Escape), PickerOutcome::Dismiss);
        // An alias row takes the alias, which is the name it is shown as.
        let mut exit = Picker::open("/ex", &[]).expect("the alias");
        assert_eq!(
            exit.apply(PickerAction::Submit),
            PickerOutcome::Run("/exit")
        );
    }

    fn skill(name: &str, description: &str, source: crate::skills::Source) -> Skill {
        Skill {
            name: name.to_string(),
            description: description.to_string(),
            path: std::path::PathBuf::from(format!("/w/skills/{name}")),
            source,
        }
    }

    #[test]
    fn skills_follow_the_commands_with_their_description_and_source() {
        // `fx-skills-slash-40x120-slash-de`, `-slash-dem`, `-slash-all`.
        use crate::skills::Source;
        let skills = [
            skill(
                "demo",
                "Demo workspace skill for the capture",
                Source::WorkspaceXfx,
            ),
            skill(
                "release-notes",
                "Write release notes from the git log",
                Source::WorkspaceShared,
            ),
        ];
        let picker = Picker::open("/dem", &skills).expect("a skill row");
        let rows: Vec<String> = picker
            .rows(120, 40, 0, PALETTE, true)
            .iter()
            .map(|row| plain(row))
            .collect();
        assert_eq!(rows[0].trim_end(), "results");
        assert_eq!(
            rows[2],
            "  demo      Demo workspace skill for the capture      workspace .xfx"
        );
        // The commands first, then the skills, in one name column.
        let picker = Picker::open("/", &skills).expect("everything");
        let all = picker.rows(120, 40, 0, PALETTE, true);
        assert_eq!(plain(&all[0]), "results");
        assert_eq!(picker.matches.len(), SLASH_REGISTRY.len() + 2);
        assert!(
            matches!(picker.matches.last(), Some(Entry::Skill(found)) if found.name == "release-notes")
        );
        // Tab and Enter on a skill bind it.
        let mut bound = Picker::open("/rel", &skills).expect("one skill");
        assert_eq!(
            bound.apply(PickerAction::Submit),
            PickerOutcome::Bind(skills[1].clone())
        );
        assert_eq!(
            bound.apply(PickerAction::Complete),
            PickerOutcome::Bind(skills[1].clone())
        );
        // Commands alone are still `Commands`.
        let only = Picker::open("/he", &[]).expect("a command");
        assert!(plain(&only.rows(120, 40, 0, PALETTE, true)[0]).starts_with("commands"));
    }

    #[test]
    fn p6_commands_filter_live_and_leave_space_for_hidden_rows() {
        let mut p = Picker::open("/", &[]).unwrap();
        let count = p.marked().1;
        let rows = p.rows(120, 40, 0, PALETTE, true);
        assert_eq!(plain(&rows[0]), "commands");
        assert_eq!(plain(&rows[7]), format!("  ↓ {} more", count - 5));
        let column = summary_column(&rows[2]);
        for _ in 0..5 {
            p.apply(PickerAction::Down);
        }
        let rows = p.rows(120, 40, 0, PALETTE, true);
        assert_eq!(summary_column(&rows[2]), column);
        assert_eq!(plain(&rows[7]), format!("  ↓ {} more", count - 6));
        for cols in 0..=9 {
            let rows = p.rows(cols, 40, 0, PALETTE, true);
            assert!(rows
                .iter()
                .all(|s| cells(s) <= usize::from(cols.saturating_sub(1))));
        }
    }

    #[test]
    fn p6_mdl_selects_model_at_two_widths() {
        let mut p = Picker::open("/mdl", &[]).expect("fx ordered-subsequence match");
        assert_eq!(p.marked(), (0, 1));
        assert_eq!(
            plain(&p.rows(120, 40, 0, PALETTE, true)[2]),
            "  /model      choose what model and reasoning effort to use      Model"
        );
        assert_eq!(
            plain(&p.rows(48, 24, 0, PALETTE, true)[2]),
            "  /model  choose what model and reasoni…  Model"
        );
        assert_eq!(
            p.apply(PickerAction::Complete),
            PickerOutcome::Complete("/model")
        );
    }
}
