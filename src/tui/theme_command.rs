//! The theme a session is in: what decides it, what `/theme` changes, shows
//! and saves, and what follows the files.
//!
//! `XFX_THEME`, else the profile's `theme`, else fx's own theme following the
//! terminal ([`Themes::launch`]). `/theme` with nothing after it completes to
//! a list under the argument ([`super::mcp_args::McpArgs::themes`]), and the
//! theme the list marks is **shown while it is marked** and by nothing else:
//! every tick asks the list which one that is ([`Themes::preview`]), so
//! however the list goes away -- Escape, Ctrl-C, an edit, a question, another
//! screen, a resume -- the theme in use is back with it. Enter runs
//! `/theme <name>`, which is what changes the theme and saves it
//! ([`Themes::choose`]).
//!
//! A running session looks at the settings and at its theme's files every
//! [`CHECK`] ([`Themes::follow`]), and a change that does not load leaves the
//! last theme that did, said once.
//!
//! fx v0.0.21's behaviour (`src/core/app/app_theme_runtime.zig`,
//! `app_theme_preview_runtime.zig`, `app_commands.zig:2768-2912`,
//! `src/core/themes/themes.zig`), except where `docs/parity.md` says.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::config::{RuntimeConfig, THEME_KEY};

use super::legible::{legible, Ground};
use super::notice::Notice;
use super::sanitize::terminal_safe;
use super::theme::{colours_on, Look, Mode, Theme};
use super::theme_files::{choices, mode_text, Broken, Entry, Folder, Found, Stamp, Value};

/// How often the settings and the theme's files are looked at
/// (`check_interval_ms`, `app_theme_runtime.zig:20`).
const CHECK: Duration = Duration::from_secs(2);

const TOPIC: &str = "theme";

/// Where a theme's name came from (`Origin`, `themes.zig:216`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Settings,
    Environment,
}

/// What stands for the theme's name on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// The theme itself.
    Shown,
    /// fx's own colours: it has none for this terminal's mode.
    OtherMode,
    /// fx's own colours: nothing by its name loads.
    Fallback,
}

/// What `/theme` has to say: notices for the document, in order, and a note
/// for the status line.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Said {
    pub(crate) notices: Vec<Notice>,
    pub(crate) note: Option<Notice>,
}

impl Said {
    fn one(notice: Notice) -> Self {
        Self {
            notices: vec![notice],
            note: None,
        }
    }
}

/// The session's theme.
#[derive(Debug)]
pub(crate) struct Themes {
    folder: Folder,
    /// The settings file, and the workspace whose entry in it counts.
    settings: Option<(PathBuf, PathBuf)>,
    /// `XFX_THEME`, which the setting does not beat.
    pinned: Option<String>,
    value: Value,
    standing: Standing,
    theme: Theme,
    /// What the terminal said it is, once something did.
    terminal: Option<Mode>,
    /// The background it answered the launch with, while it is that mode's.
    reported: Option<[u8; 3]>,
    truecolor: bool,
    /// The session is in tmux, which takes a pane's mode from the pane's
    /// background: while that is a theme's, what it reports is the theme's
    /// echo (`reportIsOwnEcho`, `theme_monitor.zig:279-281@v0.0.21`).
    pub(crate) tmux: bool,
    /// The theme the list marks, and what it loads as.
    preview: Option<(String, Option<Theme>)>,
    list: Vec<Entry>,
    next_check: Option<Instant>,
    settings_seen: Option<Stamp>,
    files_seen: [Option<Stamp>; 3],
}

impl Themes {
    /// fx's own theme on a terminal of `mode`, with no file to read and none
    /// to write: what a session starts from, and all of a test's that says no
    /// more. `locked` is a theme the user fixed.
    pub(crate) fn plain(mode: Mode, locked: bool) -> Self {
        let value = if locked {
            Value::Pinned(mode)
        } else {
            Value::Own
        };
        Self {
            folder: Folder::default(),
            settings: None,
            pinned: None,
            value,
            standing: Standing::Shown,
            theme: Theme::own(mode),
            terminal: Some(mode),
            reported: None,
            truecolor: true,
            tmux: false,
            preview: None,
            list: Vec::new(),
            next_check: None,
            settings_seen: None,
            files_seen: [None; 3],
        }
    }

    /// The theme a launch is in: `variable` (`XFX_THEME`) before the profile's
    /// setting, on a terminal that said its mode and its background; and what to say
    /// when the one that was named does not load, which leaves fx's own
    /// colours (`writeFallbackNotice`, `themes.zig:265-299`).
    pub(crate) fn launch(
        config: &RuntimeConfig,
        variable: Option<&str>,
        (terminal, reported): (Option<Mode>, Option<[u8; 3]>),
        truecolor: bool,
    ) -> (Self, Option<Notice>) {
        let pinned = named_by(variable).map(str::to_string);
        let origin = if pinned.is_some() {
            Origin::Environment
        } else {
            Origin::Settings
        };
        let value = pinned
            .as_deref()
            .or(config.theme.as_deref())
            .and_then(Value::parse)
            .unwrap_or(Value::Own);
        let settings = config
            .user_settings_path
            .clone()
            .map(|path| (path, config.workspace_root.clone()));
        let mut themes = Self {
            folder: Folder::of(config.profile_dir.as_deref()),
            settings_seen: settings.as_ref().and_then(|(path, _)| Stamp::of(path)),
            settings,
            pinned,
            terminal,
            reported,
            truecolor,
            ..Self::plain(Mode::Dark, false)
        };
        let refused = themes.put_on(value);
        let said = refused.map(|found| themes.fell_back(origin, themes.value.text(), &found));
        (themes, said)
    }

    /// Whether a launch that names these has decided the mode itself, so the
    /// terminal is not asked.
    pub(crate) fn decided(config: &RuntimeConfig, variable: Option<&str>) -> bool {
        let value = named_by(variable).or(config.theme.as_deref());
        matches!(value.and_then(Value::parse), Some(Value::Pinned(_)))
    }

    /// Whether the theme is fixed whatever the terminal says.
    pub(crate) fn locked(&self) -> bool {
        matches!(self.value, Value::Pinned(_))
    }

    /// Whether the theme needs to know the terminal's mode and does not.
    pub(crate) fn unsure(&self) -> bool {
        !self.locked() && self.terminal.is_none()
    }

    /// The mode of the background the rows are on: the theme's own where it
    /// sets one (`noteShownBackground`), else the terminal's.
    pub(crate) fn background(&self) -> Option<Mode> {
        let shown = self.shown();
        match shown.background {
            Some(_) => Some(shown.mode),
            None if self.locked() => None,
            None => self.terminal,
        }
    }

    /// The mode the rows are painted for.
    pub(crate) fn mode(&self) -> Mode {
        self.shown().mode
    }

    fn shown(&self) -> &Theme {
        match &self.preview {
            Some((_, Some(theme))) => theme,
            _ => &self.theme,
        }
    }

    /// How the rows are written now.
    pub(crate) fn look(&self) -> Look {
        let picked = self.value != Value::Own;
        match &self.preview {
            Some((_, Some(theme))) if *theme != self.theme => {
                Look::over(&self.theme, picked, theme, self.truecolor)
            }
            _ => Look::of(&self.theme, picked, self.truecolor),
        }
    }

    /// The mode a theme that follows the terminal is asked for.
    fn terminal_mode(&self) -> Mode {
        self.terminal.unwrap_or(Mode::Dark)
    }

    /// The theme `name` as this terminal can show it: every word of it over the
    /// floor, on the background it is drawn on (`super::legible`). The one way
    /// a theme with a name gets into the session.
    fn find(&self, name: &str) -> Found {
        let mode = self.terminal_mode();
        match self.folder.find(name, mode) {
            Found::Theme(theme) => {
                let ground = Ground::of(mode, self.reported, self.truecolor);
                Found::Theme(legible(*theme, &ground).into())
            }
            found => found,
        }
    }

    /// Takes the terminal's word for what it is, and says what is wrong with
    /// the theme's file for that mode where the theme changes with it.
    pub(crate) fn terminal_is(&mut self, mode: Mode) -> Option<Notice> {
        if self.terminal.replace(mode) == Some(mode) {
            return None;
        }
        // It says which way round it is now, and not in what colour.
        self.reported = None;
        if self.locked() {
            return None;
        }
        self.preview = None;
        let refused = self.put_on(self.value.clone())?;
        Some(self.fell_back(self.origin(), self.value.text(), &refused))
    }

    fn origin(&self) -> Origin {
        match self.pinned {
            Some(_) => Origin::Environment,
            None => Origin::Settings,
        }
    }

    /// Puts `value` on, and answers with why where nothing by its name loads.
    fn put_on(&mut self, value: Value) -> Option<Found> {
        self.files_seen = self.files(&value);
        let own = Theme::own(self.terminal_mode());
        let (theme, standing, refused) = match &value {
            Value::Off => (Theme::off(own.mode), Standing::Shown, None),
            Value::Own => (own, Standing::Shown, None),
            Value::Pinned(mode) => (Theme::own(*mode), Standing::Shown, None),
            Value::Named(name) => match self.find(name) {
                Found::Theme(theme) => (*theme, Standing::Shown, None),
                Found::OtherMode => (own, Standing::OtherMode, None),
                refused => (own, Standing::Fallback, Some(refused)),
            },
        };
        self.value = value;
        self.theme = theme;
        self.standing = standing;
        refused
    }

    fn files(&self, value: &Value) -> [Option<Stamp>; 3] {
        match value {
            Value::Named(name) => self.folder.stamp(name),
            _ => [None; 3],
        }
    }

    // -----------------------------------------------------------------------
    // the list
    // -----------------------------------------------------------------------

    /// The list's lines for `query`, each with what the theme looks like, and
    /// the line it starts on until the arrows move: the theme in use, or fx's
    /// own where that has no row, and the first match of a query
    /// (`slashCompletionIndex`, `input_completion_runtime.zig:213-231`). The
    /// folder is read again for a list that `opens`.
    pub(crate) fn rows(&mut self, query: &str, opens: bool) -> (Vec<(String, String)>, usize) {
        if opens || self.list.is_empty() {
            self.list = self.folder.list();
        }
        let current = match self.standing {
            Standing::Shown => self.value.text(),
            _ => "",
        };
        let rows: Vec<(String, String)> = self
            .list
            .iter()
            .filter(|entry| {
                let head = entry.name.get(..query.len());
                head.is_some_and(|head| head.eq_ignore_ascii_case(query))
            })
            .map(|entry| {
                let mark = if entry.broken.is_none() && entry.name == current {
                    " \u{b7} current"
                } else {
                    ""
                };
                (entry.name.clone(), format!("{}{mark}", entry.about))
            })
            .collect();
        let at = |name: &str| rows.iter().position(|(row, _)| row == name);
        let start = if query.is_empty() {
            at(current).or_else(|| at("fx")).unwrap_or(0)
        } else {
            0
        };
        (rows, start)
    }

    /// Shows the theme the list marks in place of the one in use, or that one
    /// again for `None`. Without colours every theme looks the same.
    pub(crate) fn preview(&mut self, marked: Option<&str>) {
        let marked = marked.filter(|_| colours_on());
        let shown = self.preview.as_ref().map(|(name, _)| name.as_str());
        if marked == shown {
            return;
        }
        self.preview = marked.map(|name| (name.to_string(), self.loaded(name)));
    }

    /// What `name` would put on; `None` for one that would leave the theme in
    /// use.
    fn loaded(&self, name: &str) -> Option<Theme> {
        let mode = self.terminal_mode();
        match Value::parse(name)? {
            Value::Off => Some(Theme::off(mode)),
            Value::Own => Some(Theme::own(mode)),
            Value::Pinned(mode) => Some(Theme::own(mode)),
            Value::Named(name) => match self.find(&name) {
                Found::Theme(theme) => Some(*theme),
                Found::OtherMode => Some(Theme::own(mode)),
                Found::Missing | Found::Broken(_) => None,
            },
        }
    }

    // -----------------------------------------------------------------------
    // the command
    // -----------------------------------------------------------------------

    /// `/theme <argument>`: puts the theme on and saves it, or says why not,
    /// which leaves the one in use. Bare, the theme in use and the choices.
    pub(crate) fn choose(&mut self, argument: &str) -> Said {
        self.preview = None;
        let argument = argument.trim_matches([' ', '\t']);
        let Some(value) = Value::parse(argument) else {
            return Said::one(Notice::neutral(TOPIC, self.now()));
        };
        if let Value::Named(name) = &value {
            if let Some(refusal) = self.refusal(name) {
                return Said::one(Notice::error("", refusal));
            }
        }
        self.put_on(value);
        let mut notices = Vec::new();
        notices.extend(self.save().err().map(|reason| {
            let body = crate::interactive::statusline_not_saved(&reason);
            Notice::warning(TOPIC, body)
        }));
        if !colours_on() {
            notices.push(Notice::warning(
                TOPIC,
                "NO_COLOR is set, so xfx shows no colors until it is unset",
            ));
        }
        if let Some(pinned) = &self.pinned {
            notices.push(Notice::warning(
                TOPIC,
                format!(
                    "XFX_THEME={} is set, so xfx starts with it instead of this setting",
                    terminal_safe(pinned)
                ),
            ));
        }
        let name = terminal_safe(self.value.text());
        let mut note = None;
        if self.standing == Standing::OtherMode {
            let mode = mode_text(self.theme.mode);
            notices.push(Notice::warning(
                TOPIC,
                format!(
                    "{name} \u{b7} not a {mode} theme, so xfx shows its own colors in this {mode} \
                     terminal"
                ),
            ));
        } else {
            note = Some(Notice::neutral(TOPIC, name));
        }
        Said { notices, note }
    }

    /// `fx (follows the terminal) · choose off, fx, …`.
    fn now(&mut self) -> String {
        self.list = self.folder.list();
        let name = terminal_safe(self.value.text());
        let now = match (self.standing, &self.value) {
            (Standing::Fallback, _) => {
                format!("{name} does not load, so xfx uses its own colors")
            }
            (_, Value::Own) => format!("{name} (follows the terminal)"),
            _ => name,
        };
        let off = if colours_on() {
            ""
        } else {
            " \u{b7} NO_COLOR is set, so xfx shows no colors"
        };
        format!("{now} \u{b7} choose {}{off}", choices(&self.list))
    }

    /// Why `/theme name` changes nothing, if it does not load.
    fn refusal(&mut self, name: &str) -> Option<String> {
        let broken = match self.find(name) {
            Found::Theme(_) | Found::OtherMode => return None,
            Found::Broken(broken) => Some(broken),
            Found::Missing => None,
        };
        self.list = self.folder.list();
        // The list has the files whose name `/theme` cannot take as well.
        let name = terminal_safe(name);
        let broken = broken.or_else(|| {
            let entry = self.list.iter().find(|entry| entry.name == name)?;
            entry.broken.clone()
        });
        Some(match broken {
            Some(broken) => format!(
                "{broken}, so {} \u{b7} fix the file, or pick another with /theme",
                self.kept()
            ),
            None => format!("no theme named {name}; choose {}", choices(&self.list)),
        })
    }

    /// What shows when a theme that was asked for does not (`writeOutcome`,
    /// `themes.zig:302-305`).
    fn kept(&self) -> String {
        match self.standing {
            Standing::Fallback => "xfx uses its own colors".to_string(),
            _ => format!("xfx keeps {}", terminal_safe(self.value.text())),
        }
    }

    /// Keeps the theme in the profile.
    fn save(&mut self) -> Result<(), String> {
        let Some((path, _)) = &self.settings else {
            return Err("no home directory is set".to_string());
        };
        let value = serde_json::Value::String(self.value.text().to_string());
        crate::provider::profile::write_preference(path, &[THEME_KEY], value)
            .map_err(|err| err.to_string())
    }

    /// The sentence for a theme that `origin` names and `found` is not one.
    fn fell_back(&self, origin: Origin, name: &str, found: &Found) -> Notice {
        let (named, fix_file, fix_name) = match origin {
            Origin::Settings => (
                "settings.json",
                "fix the file, or pick another with /theme",
                "pick one with /theme",
            ),
            Origin::Environment => (
                "XFX_THEME",
                "fix the file, or unset XFX_THEME",
                "unset XFX_THEME, or set it to a theme /theme lists",
            ),
        };
        let (name, kept) = (terminal_safe(name), self.kept());
        let body = match found {
            Found::Broken(broken) => {
                format!("{named} names {name}, but {broken}, so {kept} \u{b7} {fix_file}")
            }
            _ => format!(
                "{named} names {name}, which this xfx doesn't have, so {kept} \u{b7} {fix_name}"
            ),
        };
        Notice::warning(TOPIC, body)
    }

    // -----------------------------------------------------------------------
    // the files
    // -----------------------------------------------------------------------

    /// Follows the settings and the theme's files, at most every [`CHECK`]:
    /// a stat of each, and a read of one that changed.
    pub(crate) fn follow(&mut self, now: Instant) -> Vec<Notice> {
        if self.next_check.is_some_and(|next| now < next) {
            return Vec::new();
        }
        let first = self.next_check.is_none();
        self.next_check = Some(now + CHECK);
        if first {
            return Vec::new();
        }
        let mut said = Vec::new();
        said.extend(self.follow_settings());
        said.extend(self.follow_files());
        said
    }

    /// Puts on the theme another surface saved (`followSettings`,
    /// `app_theme_runtime.zig:101-140`). A file that does not read says
    /// nothing of the theme.
    fn follow_settings(&mut self) -> Option<Notice> {
        if self.pinned.is_some() {
            return None;
        }
        let (path, workspace) = self.settings.as_ref()?;
        // Before the read, so a write between the two is a change next time.
        let stamp = Stamp::of(path);
        if stamp == self.settings_seen {
            return None;
        }
        self.settings_seen = stamp;
        let saved = saved(path, workspace)?;
        if saved == self.value {
            return None;
        }
        if let Value::Named(name) = &saved {
            let found = self.find(name);
            if matches!(found, Found::Missing | Found::Broken(_)) {
                return Some(self.fell_back(Origin::Settings, name, &found));
            }
        }
        self.put_on(saved);
        let name = terminal_safe(self.value.text());
        Some(Notice::neutral(
            TOPIC,
            format!("{name} \u{b7} from settings.json"),
        ))
    }

    /// Puts the theme on again when one of its files changed, or keeps the
    /// colours it has and says why (`followActiveFiles`, `:163-187`).
    fn follow_files(&mut self) -> Option<Notice> {
        let Value::Named(name) = &self.value else {
            return None;
        };
        let seen = self.files(&self.value);
        if seen == self.files_seen {
            return None;
        }
        self.files_seen = seen;
        let broken = match self.find(name) {
            Found::Theme(_) | Found::OtherMode => {
                self.preview = None;
                self.put_on(self.value.clone());
                return None;
            }
            Found::Broken(broken) => Some(broken),
            Found::Missing => None,
        };
        Some(self.keeps(broken.as_ref()))
    }

    fn keeps(&self, broken: Option<&Broken>) -> Notice {
        let name = terminal_safe(self.value.text());
        let why = match broken {
            Some(broken) => broken.to_string(),
            None => format!("{name}'s file is gone"),
        };
        let kept = match self.standing {
            Standing::Fallback => self.kept(),
            _ => format!("xfx keeps {name}'s colors"),
        };
        Notice::warning(
            TOPIC,
            format!("{why}, so {kept} \u{b7} fix the file, or pick another with /theme"),
        )
    }
}

/// `XFX_THEME` as it counts: trimmed, and a blank one as none
/// (`envOverride`, `themes.zig:133-135`).
fn named_by(variable: Option<&str>) -> Option<&str> {
    variable
        .map(|value| value.trim_matches([' ', '\t', '\r', '\n']))
        .filter(|value| !value.is_empty())
}

/// The theme the settings at `path` name now, fx's own where they name none.
/// `None` for a file that is there and does not read.
fn saved(path: &Path, workspace: &Path) -> Option<Value> {
    let named = crate::config::saved_theme(path, workspace)?;
    Some(
        named
            .as_deref()
            .and_then(Value::parse)
            .unwrap_or(Value::Own),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::notice::Tone;
    use crate::tui::theme::{Ink, Slot, Style};

    /// A profile, its settings and its themes, and a session over it.
    struct Home {
        _dir: tempfile::TempDir,
        config: RuntimeConfig,
    }

    impl Home {
        fn new(settings: &str, files: &[(&str, &str)]) -> Self {
            let dir = tempfile::tempdir().expect("a home");
            let profile = dir.path().join(".xfx");
            std::fs::create_dir_all(profile.join("themes")).expect("a profile");
            use std::os::unix::fs::PermissionsExt as _;
            let private = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(&profile, private).expect("a private one");
            std::fs::write(profile.join("settings.json"), settings).expect("settings");
            for (name, text) in files {
                std::fs::write(profile.join("themes").join(name), text).expect("a theme");
            }
            let config = RuntimeConfig::load_with(
                &crate::config::Environment::new(
                    Some(dir.path().to_path_buf()),
                    std::collections::BTreeMap::new(),
                ),
                dir.path(),
            )
            .expect("a configuration");
            Self { _dir: dir, config }
        }

        fn launch(&self, variable: Option<&str>) -> (Themes, Option<Notice>) {
            Themes::launch(&self.config, variable, (Some(Mode::Dark), None), true)
        }

        fn path(&self, name: &str) -> PathBuf {
            let profile = self.config.profile_dir.as_ref().expect("a profile");
            profile.join(name)
        }

        /// Writes a file as an editor saves it, so that it is another file
        /// whatever the clock's grain is.
        fn write(&self, name: &str, text: &str) {
            let path = self.path(name);
            let beside = path.with_extension("tmp");
            std::fs::write(&beside, text).expect("a file");
            std::fs::rename(beside, path).expect("a rename");
        }
    }

    const RED: &str = r##"{"colors": {"dim": "#ff0000"}}"##;
    const BLUE: &str = r##"{"colors": {"dim": "#8080ff"}}"##;

    fn dim(themes: &Themes) -> Option<crate::tui::theme::Style> {
        themes.shown().get(crate::tui::theme::Slot::Dim)
    }

    /// What two checks, a period apart, say.
    fn checked(themes: &mut Themes, now: &mut Instant) -> Vec<String> {
        *now += CHECK;
        let said = themes.follow(*now);
        said.into_iter().map(|notice| notice.text()).collect()
    }

    #[test]
    fn a_word_a_file_would_hide_in_its_own_background_is_black_or_white() {
        // Against the slot's own background, else the theme's; and a slot
        // with no colour of its own as the default text, which is white here.
        let file = r##"{"background": "#202020", "colors": {
            "dim": "#202020", "hint": "#a0a0a0", "divider": "#202020",
            "statusline": {"bg": "#f0f0f0"},
            "selected_completion": {"fg": "#ffffff", "bg": "#fefefe", "bold": true}}}"##;
        let home = Home::new(r#"{"theme": "mine"}"#, &[("mine.json", file)]);
        let (themes, said) = home.launch(None);
        assert_eq!(said, None);
        let shown = |slot: Slot| themes.shown().get(slot).expect("a style");
        let (white, black) = (Ink::Rgb(255, 255, 255), Ink::Rgb(0, 0, 0));
        assert_eq!(shown(Slot::Dim), Style::ink(white));
        assert_eq!(shown(Slot::Hint), Style::ink(Ink::Rgb(0xa0, 0xa0, 0xa0)));
        assert_eq!(shown(Slot::Statusline).fg, Some(black));
        let marked = shown(Slot::Selected);
        assert_eq!((marked.fg, marked.bold), (Some(black), true));
        assert_eq!(marked.bg, Some(Ink::Rgb(0xfe, 0xfe, 0xfe)));
        // A rule is no word.
        assert_eq!(shown(Slot::Divider), Style::ink(Ink::Rgb(0x20, 0x20, 0x20)));
    }

    #[test]
    fn the_variable_is_before_the_setting_and_the_setting_before_fxs_own() {
        let home = Home::new(r#"{"theme": "geist"}"#, &[]);
        let value = |variable| home.launch(variable).0.value;
        assert_eq!(value(None), Value::Named("geist".into()));
        assert_eq!(value(Some(" \t")), Value::Named("geist".into()));
        assert_eq!(value(Some(" LIGHT ")), Value::Pinned(Mode::Light));
        assert_eq!(value(Some("off")), Value::Off);
        assert_eq!(Home::new("{}", &[]).launch(None).0.value, Value::Own);
        // Only a mode the user fixed spares the terminal the question.
        assert!(Themes::decided(&home.config, Some("dark")));
        assert!(!Themes::decided(&home.config, None));
        assert!(Themes::decided(
            &Home::new(r#"{"theme": "light"}"#, &[]).config,
            None
        ));
    }

    #[test]
    fn a_launch_whose_theme_does_not_load_says_why_and_is_in_fxs_own() {
        let home = Home::new(r#"{"theme": "bad"}"#, &[("bad.json", "{")]);
        let (themes, said) = home.launch(None);
        assert_eq!(themes.theme, Theme::own(Mode::Dark));
        assert_eq!(
            said.expect("a notice"),
            Notice::warning(
                "theme",
                "settings.json names bad, but ~/.xfx/themes/bad.json is not valid JSON, so xfx \
                 uses its own colors \u{b7} fix the file, or pick another with /theme"
            )
        );
        let (_, said) = home.launch(Some("n\u{1b}[2Jo"));
        assert_eq!(
            said.expect("a notice").text(),
            "! theme: XFX_THEME names n\\x1b[2Jo, which this xfx doesn't have, so xfx uses its \
             own colors \u{b7} unset XFX_THEME, or set it to a theme /theme lists"
        );
        assert_eq!(home.launch(Some("beige")).1, None);
    }

    #[test]
    fn choosing_a_theme_puts_it_on_saves_it_and_answers_in_the_status_line() {
        let home = Home::new(r#"{"model": "a/b"}"#, &[("mine.json", RED)]);
        let (mut themes, _) = home.launch(None);
        let said = themes.choose(" mine ");
        assert_eq!(said.notices, []);
        assert_eq!(said.note, Some(Notice::neutral("theme", "mine")));
        assert_ne!(
            dim(&themes),
            Theme::own(Mode::Dark).get(crate::tui::theme::Slot::Dim)
        );
        let saved = std::fs::read_to_string(home.path("settings.json")).expect("settings");
        let saved: serde_json::Value = serde_json::from_str(&saved).expect("json");
        assert_eq!(saved, serde_json::json!({"model": "a/b", "theme": "mine"}));
        // A word in the case it is saved in.
        assert_eq!(
            themes.choose("OFF").note,
            Some(Notice::neutral("theme", "off"))
        );
        // Its own write is no other surface's.
        let mut now = Instant::now();
        themes.follow(now);
        assert_eq!(checked(&mut themes, &mut now), [""; 0]);
    }

    #[test]
    fn a_name_that_does_not_load_changes_nothing() {
        let home = Home::new(
            r#"{"theme": "geist"}"#,
            &[("bad.json", "[]"), ("a b.json", "{}")],
        );
        let (mut themes, _) = home.launch(None);
        let was = themes.look();
        for (name, body) in [
            (
                "nosuch",
                "no theme named nosuch; choose off, fx, light, dark, geist, breadbin, dotmatrix, \
                 or beige",
            ),
            (
                "bad",
                "~/.xfx/themes/bad.json is not a theme xfx can read (is not a JSON object), so \
                 xfx keeps geist \u{b7} fix the file, or pick another with /theme",
            ),
            (
                "a b",
                "~/.xfx/themes/a b.json has a name /theme can't take, so xfx keeps geist \u{b7} \
                 fix the file, or pick another with /theme",
            ),
        ] {
            let said = themes.choose(name);
            assert_eq!(said.notices, [Notice::error("", body)], "{name}");
            assert_eq!(said.note, None);
            assert_eq!(themes.look(), was);
        }
        let saved = std::fs::read_to_string(home.path("settings.json")).expect("settings");
        assert_eq!(saved, r#"{"theme": "geist"}"#, "a refusal was saved");
    }

    #[test]
    fn bare_it_says_the_theme_and_the_choices() {
        let home = Home::new("{}", &[]);
        let choices = "choose off, fx, light, dark, geist, breadbin, dotmatrix, or beige";
        for (setting, now) in [
            (None, "fx (follows the terminal)"),
            (Some("geist"), "geist"),
            (
                Some("nosuch"),
                "nosuch does not load, so xfx uses its own colors",
            ),
        ] {
            let said = home.launch(setting).0.choose("");
            assert_eq!(
                said.notices,
                [Notice::neutral("theme", format!("{now} \u{b7} {choices}"))]
            );
        }
    }

    #[test]
    fn a_theme_for_the_other_terminal_shows_fxs_own_and_says_so() {
        let home = Home::new("{}", &[("day.json", r#"{"type": "light"}"#)]);
        let (mut themes, _) = home.launch(None);
        let said = themes.choose("day");
        assert_eq!(said.note, None);
        assert_eq!(said.notices[0].tone, Tone::Warning);
        assert_eq!(
            said.notices[0].body,
            "day \u{b7} not a dark theme, so xfx shows its own colors in this dark terminal"
        );
        assert_eq!(themes.theme, Theme::own(Mode::Dark));
        // No row is the theme in use then, so the list starts on fx's own.
        let (rows, start) = themes.rows("", true);
        assert_eq!(rows[start].0, "fx");
        assert!(!rows.iter().any(|(_, about)| about.ends_with("current")));
        // And the terminal's turn is the theme's.
        assert_eq!(themes.terminal_is(Mode::Light), None);
        assert_eq!(themes.standing, Standing::Shown);
        assert_eq!(themes.mode(), Mode::Light);
    }

    #[test]
    fn a_pinned_mode_ignores_the_terminal_until_it_is_let_go() {
        let home = Home::new(r#"{"theme": "light"}"#, &[]);
        let (mut themes, _) = Themes::launch(&home.config, None, (None, None), true);
        assert!(themes.locked() && !themes.unsure());
        assert_eq!(themes.mode(), Mode::Light);
        assert_eq!(themes.background(), None, "nobody said what it is on");
        themes.choose("fx");
        assert!(themes.unsure(), "the terminal was never asked");
        themes.terminal_is(Mode::Light);
        assert!(!themes.unsure());
        assert_eq!(themes.mode(), Mode::Light);
        assert_eq!(themes.background(), Some(Mode::Light));
    }

    #[test]
    fn the_list_starts_on_the_theme_in_use_and_a_query_on_its_first_match() {
        let home = Home::new(
            r#"{"theme": "beige"}"#,
            &[("bee.json", RED), ("b.json", "")],
        );
        let (mut themes, _) = home.launch(None);
        let (rows, start) = themes.rows("", true);
        let names: Vec<&str> = rows.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "off",
                "fx",
                "geist",
                "breadbin",
                "dotmatrix",
                "beige",
                "bee",
                "b"
            ]
        );
        assert_eq!(rows[start].0, "beige");
        assert_eq!(rows[0].1, "the terminal's own colors");
        assert_eq!(
            rows[5].1,
            "cream, brown, and olive, like a beige PC \u{b7} current"
        );
        assert_eq!(rows[6].1, "your file, dark");
        assert_eq!(rows[7].1, "your file is not valid JSON");
        let (rows, start) = themes.rows("BE", false);
        assert_eq!((rows.len(), start), (2, 0));
        assert!(themes.rows("nosuch", false).0.is_empty());
    }

    #[test]
    fn a_preview_shows_a_theme_and_changes_none() {
        let home = Home::new(
            r#"{"theme": "mine"}"#,
            &[("mine.json", RED), ("bad.json", "")],
        );
        let (mut themes, _) = home.launch(None);
        let was = themes.look();
        themes.preview(Some("geist"));
        assert_ne!(themes.look(), was);
        assert_eq!(themes.value, Value::Named("mine".into()));
        // One that does not load would leave the theme in use, and so does
        // its preview; and nothing marked is that theme again.
        themes.preview(Some("bad"));
        assert_eq!(themes.look(), was);
        themes.preview(Some("beige"));
        themes.preview(None);
        assert_eq!(themes.look(), was);
        let saved = std::fs::read_to_string(home.path("settings.json")).expect("settings");
        assert_eq!(saved, r#"{"theme": "mine"}"#);
    }

    #[test]
    fn a_slot_the_theme_in_use_leaves_out_stays_out_in_a_preview() {
        use crate::tui::theme::{drawn, show, Slot};
        let home = Home::new("{}", &[]);
        let (mut themes, _) = home.launch(None);
        let of = |themes: &Themes, slot: Slot| {
            show(themes.look());
            drawn(slot.tag())
        };
        themes.preview(Some("geist"));
        assert_eq!(of(&themes, Slot::Rule), "");
        assert_eq!(of(&themes, Slot::Dim), "\u{1b}[38;2;161;161;161m");
        themes.choose("geist");
        assert_eq!(of(&themes, Slot::Rule), "\u{1b}[38;2;135;135;135m");
    }

    #[test]
    fn a_changed_file_is_followed_and_a_bad_edit_keeps_the_last_good_theme() {
        let home = Home::new(r#"{"theme": "mine"}"#, &[("mine.json", RED)]);
        let (mut themes, _) = home.launch(None);
        let mut now = Instant::now();
        assert_eq!(themes.follow(now), []);
        let red = dim(&themes);
        home.write("themes/mine.json", BLUE);
        // Not before the period is over.
        assert_eq!(themes.follow(now + CHECK / 2), []);
        assert_eq!(dim(&themes), red);
        assert_eq!(checked(&mut themes, &mut now), [""; 0]);
        let blue = dim(&themes);
        assert_ne!(blue, red);

        home.write("themes/mine.json", "{\"colors\": {\"dim\": \"blue\"}}");
        let said = checked(&mut themes, &mut now);
        assert_eq!(
            said,
            ["! theme: ~/.xfx/themes/mine.json is not a theme xfx can read (colors.dim \"blue\" \
              is not a color: use \"#RGB\", \"#RRGGBB\", or {\"fg\", \"bg\", \"bold\", \
              \"italic\"}), so xfx keeps mine's colors \u{b7} fix the file, or pick another with \
              /theme"]
        );
        assert_eq!(dim(&themes), blue);
        // Once for each edit, not once for each look.
        assert_eq!(checked(&mut themes, &mut now), [""; 0]);
        std::fs::remove_file(home.path("themes/mine.json")).expect("gone");
        assert!(checked(&mut themes, &mut now)[0].contains("mine's file is gone"));
        assert_eq!(dim(&themes), blue);
        home.write("themes/mine.json", RED);
        assert_eq!(checked(&mut themes, &mut now), [""; 0]);
        assert_eq!(dim(&themes), red);
    }

    #[test]
    fn a_theme_saved_elsewhere_is_put_on_unless_the_variable_names_one() {
        let home = Home::new(r#"{"theme": "geist"}"#, &[]);
        let (mut themes, _) = home.launch(None);
        let (mut pinned, _) = home.launch(Some("off"));
        let mut now = Instant::now();
        themes.follow(now);
        pinned.follow(now);
        home.write("settings.json", r#"{"theme": "Off", "fast_mode": true}"#);
        let at = now;
        assert_eq!(
            checked(&mut themes, &mut now),
            ["\u{bb} theme: off \u{b7} from settings.json"]
        );
        assert_eq!(themes.value, Value::Off);
        assert_eq!(pinned.follow(at + CHECK), []);
        // One nobody has is said once and changes nothing; a file that does
        // not read says nothing of the theme; and none is fx's own.
        home.write("settings.json", r#"{"theme": "nosuch"}"#);
        let said = checked(&mut themes, &mut now);
        assert!(said[0].contains("names nosuch, which this xfx doesn't have, so xfx keeps off"));
        assert_eq!(checked(&mut themes, &mut now), [""; 0]);
        home.write("settings.json", r#"{"theme": "gei"#);
        assert_eq!(checked(&mut themes, &mut now), [""; 0]);
        assert_eq!(themes.value, Value::Off);
        home.write("settings.json", "{}");
        assert_eq!(
            checked(&mut themes, &mut now),
            ["\u{bb} theme: fx \u{b7} from settings.json"]
        );
        // Another key's change is not the theme's.
        home.write("settings.json", r#"{"fast_mode": true}"#);
        assert_eq!(checked(&mut themes, &mut now), [""; 0]);
    }
}
