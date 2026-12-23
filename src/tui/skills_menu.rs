//! Skills from the current catalog in query rank, then source order.
//! The composer owns the live search text. The menu holds only the ordered
//! indices and re-evaluates them when the catalog lands.

use std::ops::Range;

use crate::skills::{Skill, Source};

use super::fuzzy_match::{self, Field, Ranking};
use super::menu_frame::{Frame, Layout};
use super::picker::edge_start;
use super::theme::Palette;

/// The most rows the menu is given: six skills under a header and a gap
/// (`inlinePickerRowBudget`, `picker_presentation.zig:751-758`, over
/// `max_model_picker_rows + 2`).
const MOST_ROWS: u16 = 8;

/// The band's rows the menu cannot have (`inlinePickerRowBudgetCapped`'s
/// `fixed_rows`, `picker_presentation.zig:766`), before the composer's extra
/// rows are added to them.
const FIXED_ROWS: u16 = 5;

/// The document rows left on any screen tall enough to have them.
const MINIMUM_TRANSCRIPT_ROWS: u16 = 5;

/// What the hint row says while the menu is up, widest first
/// (`source_variants`, `input_presentation.zig:820-826`).
const KEY_HELP: [&str; 5] = [
    "\u{2191}\u{2193} navigate     tab source     enter use     esc close",
    "\u{2191}\u{2193} navigate  tab source  enter use  esc close",
    "\u{2191}\u{2193} move  tab source  enter  esc",
    "enter use  esc close",
    "enter esc",
];

const TAB_HELP: [&str; 3] = ["tab source     esc close", "tab source  esc", "tab  esc"];

/// How the menu was opened, which is what the composer means to it
/// (`SkillMenuOrigin`, `skill_runtime.zig:240-254`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// `/skills`: the whole composer is the search.
    Command,
    /// A typed `$`: the word after it is.
    Dollar,
    /// A `$word` that arrived in a paste.
    Paste,
}

impl Origin {
    /// Whether the search is one `$` word rather than the composer
    /// (`isMention`).
    pub(crate) fn is_mention(self) -> bool {
        matches!(self, Self::Dollar | Self::Paste)
    }
}

/// One source tab (`SkillMenuSourceFilter`, cut to xfx's roots).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    All,
    Xfx,
    Workspace,
}

/// The tabs, in the order upstream lists the ones xfx has
/// (`skill_menu_source_filters`, `:229-238`).
const FILTERS: [Filter; 3] = [Filter::All, Filter::Xfx, Filter::Workspace];

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Xfx => "xfx",
            Self::Workspace => "Workspace",
        }
    }

    /// The tab a source is under (`skillMenuFilterForSource`, `:1187-1198`).
    fn of(source: Source) -> Self {
        match source {
            Source::Managed | Source::WorkspaceXfx => Self::Xfx,
            Source::WorkspaceShared => Self::Workspace,
        }
    }

    fn admits(self, source: Source) -> bool {
        self == Self::All || Self::of(source) == self
    }
}

/// The scope a row says beside its name (`skillSourceScopeLabel`,
/// `skills_menu_presentation.zig:422-438`).
fn scope(source: Source) -> &'static str {
    match source {
        Source::Managed => "xfx \u{b7} Global",
        Source::WorkspaceXfx | Source::WorkspaceShared => "xfx \u{b7} Workspace",
    }
}

fn listed(items: &[Skill], filter: Filter, query: &str) -> Vec<usize> {
    let mut positions: Vec<_> = (0..items.len())
        .filter(|&i| filter.admits(items[i].source))
        .collect();
    positions.sort_by_key(|&i| items[i].source.group().0);
    let order = Ranking::new(
        |i: usize| {
            let skill = &items[positions[i]];
            let path = skill.path.to_string_lossy();
            fuzzy_match::of(
                query,
                &[
                    Field::name(&skill.name),
                    Field::text(&skill.description),
                    Field::text(skill.source.short_label()),
                    Field::text(&path.as_bytes()),
                ],
            )
        },
        positions.len(),
    );
    order.iter().map(|i| positions[i]).collect()
}

/// Every skill a search finds on `All`, in the menu's order: what the slash
/// popup lists after its commands (`fillSkillMenuRangeAtQuery` with `.all`,
/// `picker_presentation.zig:1123-1131`).
pub(crate) fn matching(items: &[Skill], query: &str) -> Vec<Skill> {
    listed(items, Filter::All, query)
        .into_iter()
        .map(|index| items[index].clone())
        .collect()
}

/// The menu: what it lists from, which tab is up, which skill is marked, and
/// what the search is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillsMenu {
    /// The skills discovered when it opened.
    items: Vec<Skill>,
    filter: Filter,
    /// An index into the listed skills. Moves stop at either end rather than
    /// wrapping (`moveVisibleRowsCount`, `:1488-1505`).
    selected: usize,
    /// The first listed skill in view, as the last move left it.
    window_start: usize,
    origin: Origin,
    /// The `$` word a mention menu replaces, `$` included.
    target: Option<Range<usize>>,
    matches: Vec<usize>,
    searching: bool,
}

impl SkillsMenu {
    /// A menu on `All`, the first skill marked (`openWithQuery`, `:1438-1449`).
    pub(crate) fn open(
        items: Vec<Skill>,
        origin: Origin,
        target: Option<Range<usize>>,
        query: &str,
    ) -> Self {
        let matches = listed(&items, Filter::All, query);
        Self {
            items,
            filter: Filter::All,
            selected: 0,
            window_start: 0,
            origin,
            target,
            matches,
            searching: !query.is_empty(),
        }
    }

    /// `/skills show <name>`: the menu on the skill's own tab with it marked,
    /// or `None` when no one skill has that name (`openMenuFocusedByName`,
    /// `:2553-2576`).
    pub(crate) fn focused(items: Vec<Skill>, name: &str) -> Option<Self> {
        let mut named = items
            .iter()
            .enumerate()
            .filter(|(_, skill)| skill.name == name);
        let (index, skill) = named.next()?;
        if named.next().is_some() {
            return None;
        }
        let filter = Filter::of(skill.source);
        let selected = listed(&items, filter, "")
            .iter()
            .position(|listed| *listed == index)?;
        Some(Self {
            matches: listed(&items, Filter::All, ""),
            items,
            filter,
            selected,
            window_start: 0,
            origin: Origin::Command,
            target: None,
            searching: false,
        })
    }

    pub(crate) fn origin(&self) -> Origin {
        self.origin
    }

    /// Reads a list that landed after it opened, keeping its tab, search and
    /// mark -- the mark held to what is listed -- as upstream's menu reads the
    /// runtime's list each frame (`SkillMenuView`, over `app.skills.items`).
    pub(crate) fn replace_items(&mut self, items: Vec<Skill>, text: &str) {
        self.items = items;
        if !self.sync(text) {
            self.matches.clear();
        }
    }

    /// The `$` word a choice replaces, for a mention menu.
    pub(crate) fn target(&self) -> Option<Range<usize>> {
        self.target.clone()
    }

    /// Reads the composer again after an edit (`syncSkillsMenu`,
    /// `app_input_runtime.zig:2940-2958`): the whole of it is the search of a
    /// command menu; a mention menu follows its `$` word, and is over --
    /// `false` -- once the `$` it opened on is gone.
    pub(crate) fn sync(&mut self, text: &str) -> bool {
        if !self.origin.is_mention() {
            self.set_query(text);
            return true;
        }
        let Some(target) = self.target.clone() else {
            return false;
        };
        let bytes = text.as_bytes();
        if target.start >= bytes.len() || bytes[target.start] != b'$' {
            return false;
        }
        let end = word_end(bytes, target.start + 1);
        self.target = Some(target.start..end);
        self.set_query(&text[target.start + 1..end]);
        true
    }

    /// A new search: the mark stays where it was, held to what is listed
    /// (`setMenuQuery`, `:2601-2623`).
    fn set_query(&mut self, query: &str) {
        self.matches = listed(&self.items, Filter::All, query);
        self.searching = !query.is_empty();
        let count = self.count();
        if count == 0 {
            self.selected = 0;
            self.window_start = 0;
        } else if self.selected >= count {
            self.selected = count - 1;
        }
    }

    /// Whether the band shows it: always for a command menu, and for a mention
    /// menu only while some skill matches its word on any tab
    /// (`menuVisible`, `:2639-2644`).
    pub(crate) fn visible(&self) -> bool {
        !self.origin.is_mention() || !self.matches.is_empty()
    }

    fn count(&self) -> usize {
        self.on_tab().count()
    }

    /// Whether Tab goes to `filter`'s tab: `All` always, a source's when it has
    /// a skill (`skillMenuSourceFilterAvailable`).
    fn offers(&self, filter: Filter) -> bool {
        self.items.iter().any(|skill| filter.admits(skill.source)) || filter == Filter::All
    }

    /// What the hint row says while the menu is up, on a screen `cols` wide:
    /// only keys that do something, as `/model`'s.
    pub(crate) fn key_help(&self, cols: u16) -> &'static str {
        use super::model_menu::{CLOSE_HELP, USE_HELP};
        let elsewhere = FILTERS
            .iter()
            .any(|filter| *filter != self.filter && self.offers(*filter));
        let variants: &[&str] = match (self.count() > 0, elsewhere) {
            (true, true) => &KEY_HELP,
            (true, false) => &USE_HELP,
            (false, true) => &TAB_HELP,
            (false, false) => &CLOSE_HELP,
        };
        super::picker::keys_that_fit(variants, cols)
    }

    fn on_tab(&self) -> impl Iterator<Item = &Skill> {
        self.matches
            .iter()
            .map(|&i| &self.items[i])
            .filter(|skill| self.filter.admits(skill.source))
    }

    /// The mark `delta` skills on, stopping at either end, and the window
    /// scrolled only as far as keeps it in view of `visible` rows.
    pub(crate) fn step_by(&mut self, delta: i64, visible: u16) -> bool {
        let count = self.count();
        if count == 0 {
            return false;
        }
        let last = i64::try_from(count - 1).unwrap_or(i64::MAX);
        let current = i64::try_from(self.selected % count).unwrap_or(0);
        self.selected = usize::try_from(current.saturating_add(delta).clamp(0, last)).unwrap_or(0);
        self.window_start = edge_start(self.window_start, count, self.selected, visible.max(1));
        true
    }

    /// The next tab, or the previous one, wrapping; the mark back on the first
    /// skill (`advanceSourceFilter`, `:1512-1524`).
    pub(crate) fn cycle(&mut self, forward: bool) {
        let at = FILTERS
            .iter()
            .position(|filter| *filter == self.filter)
            .unwrap_or(0);
        for step in 1..FILTERS.len() {
            let offset = if forward { step } else { FILTERS.len() - step };
            let candidate = FILTERS[(at + offset) % FILTERS.len()];
            if self.offers(candidate) {
                self.filter = candidate;
                self.selected = 0;
                self.window_start = 0;
                break;
            }
        }
    }

    /// The marked skill, or `None` when nothing is listed
    /// (`selectedMenuSkill`, `:2625-2637`).
    pub(crate) fn selected(&self) -> Option<&Skill> {
        self.on_tab().nth(self.selected)
    }

    /// How many rows the band gives it on a screen `terminal_rows` tall whose
    /// composer is `input_extra` rows taller than one.
    pub(crate) fn height(&self, terminal_rows: u16, input_extra: u16) -> u16 {
        row_budget(terminal_rows, input_extra)
    }

    /// How many skills are in view in `max_rows` rows, never fewer than one:
    /// the window a move scrolls against.
    pub(crate) fn visible_items(&self, max_rows: u16) -> u16 {
        Layout::new(self.count(), self.selected, self.window_start, max_rows)
            .visible
            .max(1)
    }

    pub(crate) fn rows(&self, cols: u16, max_rows: u16, palette: Palette) -> Vec<String> {
        let items: Vec<_> = self.on_tab().collect();
        let empty_source;
        let empty = if self.items.is_empty() {
            ["no skills.", "add one to ~/.xfx/skills."]
        } else if self.searching {
            ["no matching skills.", ""]
        } else if self.filter == Filter::All {
            ["no skills.", ""]
        } else {
            empty_source = format!("no {} skills.", self.filter.label());
            [&empty_source, "press tab to change the source."]
        };
        Frame {
            title: "skills",
            tab: Some(self.filter.label()),
            layout: Layout::new(items.len(), self.selected, self.window_start, max_rows),
            selected: self.selected,
            flex_description: false,
            empty,
        }
        .paint(
            items.len(),
            |i| [&items[i].name, scope(items[i].source), ""],
            cols,
            palette,
        )
    }
}

/// Where a `$` word ends: letters, digits, `_ - . :` (`skillTokenEnd`,
/// `app_input_runtime.zig:2967-2975`).
pub(crate) fn word_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'-' | b'.' | b':'))
    {
        end += 1;
    }
    end
}

/// The rows a screen `terminal_rows` tall gives the menu when its composer is
/// `input_extra` rows taller than one (`inlinePickerRowBudgetCapped`,
/// `picker_presentation.zig:760-770`).
fn row_budget(terminal_rows: u16, input_extra: u16) -> u16 {
    terminal_rows
        .saturating_sub(FIXED_ROWS.saturating_add(input_extra))
        .saturating_sub(MINIMUM_TRANSCRIPT_ROWS)
        .clamp(1, MOST_ROWS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn skill(name: &str, source: Source) -> Skill {
        Skill {
            name: name.to_string(),
            description: format!("{name} description"),
            path: PathBuf::from(format!("/root/{name}")),
            source,
        }
    }

    /// The capture's workspace: `demo` in `.xfx/skills`, `release-notes` in
    /// `skills/`.
    fn captured() -> Vec<Skill> {
        vec![
            skill("demo", Source::WorkspaceXfx),
            skill("release-notes", Source::WorkspaceShared),
        ]
    }

    const PALETTE: Palette = Palette {
        mode: super::super::theme::Mode::Dark,
    };

    /// The text of each row with its colours taken out.
    fn plain(rows: Vec<String>) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let mut out = String::new();
                let mut rest = row.as_str();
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
            })
            .collect()
    }

    #[test]
    fn the_menu_is_upstreams_rows_with_xfxs_tabs() {
        let menu = SkillsMenu::open(captured(), Origin::Command, None, "");
        assert_eq!(menu.height(40, 0), 8);
        assert_eq!(
            plain(menu.rows(120, 4, PALETTE)),
            [
                "skills   < All >",
                "",
                "  demo               xfx \u{b7} Workspace",
                "  release-notes      xfx \u{b7} Workspace",
            ]
        );
        let painted = menu.rows(120, 4, PALETTE);
        assert!(painted[2].starts_with(&format!("{}  demo", PALETTE.subtitle())));
        assert!(painted[3].starts_with(&format!("{}  release-notes", PALETTE.dim())));
        assert_eq!(
            menu.key_help(120),
            "\u{2191}\u{2193} navigate     tab source     enter use     esc close"
        );
        // Only keys that do something, as `/model`'s (v0.0.21).
        let mut menu = SkillsMenu::open(captured(), Origin::Command, None, "");
        assert!(menu.sync("no-such-skill"));
        assert_eq!(menu.key_help(120), "tab source     esc close");
        let none = SkillsMenu::open(Vec::new(), Origin::Command, None, "");
        assert_eq!(none.key_help(120), "esc close");
    }

    #[test]
    fn managed_installs_list_first_and_a_search_narrows_by_name_first() {
        let mut items = captured();
        items.push(skill("foo", Source::Managed));
        let mut menu = SkillsMenu::open(items, Origin::Dollar, Some(0..1), "");
        assert!(menu.sync("$"));
        assert_eq!(menu.selected().unwrap().name, "foo");
        assert_eq!(
            plain(menu.rows(120, 8, PALETTE))[2],
            "  foo                xfx \u{b7} Global"
        );
        assert!(menu.sync("$dem"));
        assert_eq!(menu.selected().unwrap().name, "demo");
        assert_eq!(menu.target(), Some(0..4));
        assert!(menu.visible());
        assert!(menu.sync("$zzz"));
        assert!(
            !menu.visible(),
            "a word nothing matches hides a mention menu"
        );
        assert!(!menu.sync("dem"), "the `$` it opened on is gone");
    }

    #[test]
    fn show_opens_on_the_skills_own_tab_and_moves_stop_at_the_ends() {
        let menu = SkillsMenu::focused(captured(), "demo").unwrap();
        assert_eq!(plain(menu.rows(120, 8, PALETTE))[0], "skills   < xfx >");
        assert!(SkillsMenu::focused(captured(), "nope").is_none());

        let mut menu = SkillsMenu::open(captured(), Origin::Command, None, "");
        menu.step_by(-1, 6);
        assert_eq!(menu.selected().unwrap().name, "demo");
        menu.step_by(5, 6);
        assert_eq!(menu.selected().unwrap().name, "release-notes");
        menu.cycle(true);
        assert_eq!(menu.selected().unwrap().name, "demo");
        menu.cycle(true);
        assert_eq!(menu.selected().unwrap().name, "release-notes");
        menu.cycle(true);
        menu.cycle(false);
        assert_eq!(
            plain(menu.rows(120, 8, PALETTE))[0],
            "skills   < Workspace >"
        );
    }

    #[test]
    fn an_empty_list_says_why() {
        let menu = SkillsMenu::open(Vec::new(), Origin::Command, None, "");
        assert_eq!(
            plain(menu.rows(120, 8, PALETTE)),
            [
                "skills   < All >",
                "",
                "  no skills.",
                "  add one to ~/.xfx/skills.",
                "",
                "",
                "",
                "",
            ]
        );
        let mut menu = SkillsMenu::open(captured(), Origin::Command, None, "");
        menu.sync("zzz");
        assert_eq!(
            plain(menu.rows(120, 8, PALETTE))[2],
            "  no matching skills."
        );
        menu.cycle(true);
        assert_eq!(
            plain(menu.rows(120, 8, PALETTE))[2],
            "  no matching skills."
        );
    }

    #[test]
    fn p6_skills_filter_names_and_keep_a_fixed_height() {
        let mut menu = SkillsMenu::open(
            vec![skill("release-notes", Source::WorkspaceShared)],
            Origin::Command,
            None,
            "rln",
        );
        assert_eq!(
            menu.selected().map(|s| s.name.as_str()),
            Some("release-notes")
        );
        let rows = plain(menu.rows(100, 8, PALETTE));
        assert_eq!(rows[0], "skills   < All >");
        assert_eq!(rows.len(), 8);
        menu.cycle(true);
        assert_eq!(
            plain(menu.rows(100, 8, PALETTE))[0],
            "skills   < Workspace >"
        );
        menu.sync("zzz");
        assert_eq!(
            plain(menu.rows(100, 8, PALETTE))[2],
            "  no matching skills."
        );
        assert_eq!(menu.rows(0, 8, PALETTE), vec![""; 8]);
    }
}
