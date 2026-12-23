//! What a `theme` setting names, and the theme files a person keeps in
//! `~/.xfx/themes`.
//!
//! A theme file is input from outside: often one written for an editor and
//! downloaded. **Only colours come out of one.** Every value is parsed into
//! three channels and two switches ([`Style`]), and what the terminal is sent
//! is spelt from those by `super::theme`; no string of the file reaches a
//! sequence, a path or a command. The words of a file are only ever shown in
//! the sentence that says what is wrong with it, through [`terminal_safe`]
//! and cut short.
//!
//! The file itself is opened so that a wrong one costs nothing: by a name of
//! [`MAX_NAME`] letters, digits, `-`, `_` and `.`, inside the one folder,
//! never through a link, without waiting for a pipe's writer, and only if the
//! file that was opened is a regular one of at most [`MAX_FILE`] bytes.
//!
//! The formats are fx v0.0.21's, so a file made for one loads in the other
//! (`parseNative` and `parseVsCode`, `src/core/shared/theme.zig:1514-1859`;
//! `src/core/themes/source.zig`): fx's own, a few slots over its built-in
//! theme, and a VS Code colour theme. fx follows a link and xfx does not
//! (`docs/parity.md`).

use std::fmt;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as Json};

use super::sanitize::terminal_safe;
use super::theme::{Ink, Mode, Slot, Style, Theme};
use super::theme_colours::{shipped, SHIPPED};

/// The most a theme file may hold (`max_theme_bytes`).
const MAX_FILE: u64 = 1 << 20;
/// The most theme files the folder lists (`max_files_per_folder`,
/// `catalog.zig:117`), and the most of its entries that are looked at for
/// them.
const MOST_FILES: usize = 500;
const MOST_ENTRIES: usize = 5_000;
/// The most that is read to list them, on the thread that draws. A file past
/// it is listed by its name and read when it is picked.
const LIST_BUDGET: u64 = 8 << 20;
/// The longest name of one (`max_theme_name_bytes`).
const MAX_NAME: usize = 64;
/// The most of what a file got wrong that a sentence quotes.
const MAX_DETAIL: usize = 160;
/// The most names a sentence spells out (`max_listed_choices`).
const MOST_CHOICES: usize = 24;

/// The words that are values of the setting and so no file's name, in any
/// case.
const RESERVED: [&str; 4] = ["off", "fx", "light", "dark"];

/// What a `theme` setting, `XFX_THEME` or `/theme` says (`Value`,
/// `themes.zig:101-124`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    /// The terminal's own colours.
    Off,
    /// fx's own theme, following the terminal: the default.
    Own,
    /// fx's own theme for one mode, whatever the terminal is.
    Pinned(Mode),
    Named(String),
}

impl Value {
    /// `None` for an empty one, which leaves the theme as it is.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let word = RESERVED
            .into_iter()
            .find(|word| word.eq_ignore_ascii_case(text));
        Some(match word {
            Some("off") => Self::Off,
            Some("fx") => Self::Own,
            Some("light") => Self::Pinned(Mode::Light),
            Some(_) => Self::Pinned(Mode::Dark),
            None => Self::Named(text.to_string()),
        })
    }

    /// As it is saved: a reserved word in lower case, or the name.
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Off => "off",
            Self::Own => "fx",
            Self::Pinned(Mode::Light) => "light",
            Self::Pinned(Mode::Dark) => "dark",
            Self::Named(name) => name,
        }
    }
}

/// Why a file that is there is not a theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Problem {
    NotJson,
    NotATheme,
    TooLarge,
    NotAFile,
    Link,
    Unreadable,
    /// It is called `off`, `fx`, `light` or `dark`.
    Reserved,
    /// `/theme` takes no such name.
    BadName,
}

impl Problem {
    /// The end of a sentence that names the file.
    fn text(self) -> &'static str {
        match self {
            Self::NotJson => "is not valid JSON",
            Self::NotATheme => "is not a theme xfx can read",
            Self::TooLarge => "is over 1 MB",
            Self::NotAFile => "is not a file",
            Self::Link => "is a link, which xfx does not follow",
            Self::Unreadable => "can't be read",
            Self::Reserved => "has a name xfx keeps for its own values",
            Self::BadName => "has a name /theme can't take",
        }
    }
}

/// A theme file that does not load. Said as `~/.xfx/themes/mine.json is not a
/// theme xfx can read (colors.dim "red" is not a color: …)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Broken {
    /// Its name without `.json`, safe to show.
    file: String,
    problem: Problem,
    /// The first thing wrong in it, safe to show.
    detail: Option<String>,
}

impl fmt::Display for Broken {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "~/.xfx/themes/{}.json {}",
            self.file,
            self.problem.text()
        )?;
        match &self.detail {
            Some(detail) => write!(out, " ({detail})"),
            None => Ok(()),
        }
    }
}

/// What a name gives a terminal of one mode (`Resolved`, `source.zig:168-186`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Found {
    Theme(Box<Theme>),
    /// It is for the other mode alone, so fx's own colours stand in for it.
    OtherMode,
    Missing,
    Broken(Broken),
}

/// One row of `/theme`'s list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// What `/theme` takes, or a name it cannot, safe to show.
    pub(crate) name: String,
    pub(crate) about: String,
    /// Why it cannot be picked.
    pub(crate) broken: Option<Broken>,
}

/// What a file was when it was looked at: another inode, length or time is
/// another content (`filesStamp`, `source.zig:297-333`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    inode: u64,
    size: u64,
    changed: [i64; 4],
}

impl Stamp {
    /// `path`'s; `None` for one that is not there.
    pub(crate) fn of(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let file = std::fs::metadata(path).ok()?;
        Some(Self {
            inode: file.ino(),
            size: file.size(),
            changed: [
                file.mtime(),
                file.mtime_nsec(),
                file.ctime(),
                file.ctime_nsec(),
            ],
        })
    }
}

/// `~/.xfx/themes`, whether or not it is there. Nothing here creates it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Folder(Option<PathBuf>);

impl Folder {
    pub(crate) fn of(profile: Option<&Path>) -> Self {
        Self(profile.map(|profile| profile.join("themes")))
    }

    fn path(&self, name: &str) -> Option<PathBuf> {
        valid_name(name).then_some(())?;
        Some(self.0.as_ref()?.join(format!("{name}.json")))
    }

    /// The theme `name` on a terminal of `mode`: a person's file, or its
    /// sibling when it is for the other mode, before the one xfx ships
    /// (`resolveFromDir` and `resolveShipped`, `source.zig:470-600`).
    pub(crate) fn find(&self, name: &str, mode: Mode) -> Found {
        let Some(own) = self.read(name) else {
            return shipped(name, mode).map_or(Found::Missing, |theme| Found::Theme(theme.into()));
        };
        let own = match own {
            Ok(theme) if theme.mode == mode => return Found::Theme(theme.into()),
            Ok(theme) => theme,
            Err(broken) => return Found::Broken(broken),
        };
        match sibling(name, mode).and_then(|name| self.read(&name)) {
            Some(Ok(theme)) if theme.mode == mode => return Found::Theme(theme.into()),
            Some(Err(broken)) => return Found::Broken(broken),
            // None, or one that says it is for the same mode as this.
            _ => {}
        }
        // One that sets its own background reads the same on either terminal.
        if own.background.is_some() {
            return Found::Theme(own.into());
        }
        Found::OtherMode
    }

    /// The files `name` loads from, as they are now: its own and its siblings.
    pub(crate) fn stamp(&self, name: &str) -> [Option<Stamp>; 3] {
        let of = |name: Option<String>| Stamp::of(&self.path(&name?)?);
        [
            of(Some(name.to_string())),
            of(sibling(name, Mode::Dark)),
            of(sibling(name, Mode::Light)),
        ]
    }

    /// `name`'s own file; `None` where there is none.
    fn read(&self, name: &str) -> Option<Result<Theme, Broken>> {
        let path = self.path(name)?;
        std::fs::symlink_metadata(&path).ok()?;
        Some(read(&path).map_err(|(problem, detail)| Broken {
            file: terminal_safe(name),
            problem,
            detail: detail.map(|detail| shortened(&terminal_safe(&detail))),
        }))
    }

    /// Every theme there is, as `/theme` lists them: `off` and `fx`, the ones
    /// xfx ships, the files by name, and the files that do not load last
    /// (`scan` and `menuOrder`, `catalog.zig:121-148,460-473`).
    pub(crate) fn list(&self) -> Vec<Entry> {
        let (mut files, broken): (Vec<_>, Vec<_>) = self
            .files()
            .into_iter()
            .partition(|entry| entry.broken.is_none());
        let plain = |(name, about): (&str, &str)| Entry {
            name: name.to_string(),
            about: about.to_string(),
            broken: None,
        };
        let mut all: Vec<Entry> = [
            ("off", "the terminal's own colors"),
            ("fx", "fx's own colors, the default"),
        ]
        .into_iter()
        .map(plain)
        .collect();
        // A file of a shipped one's name is the person's own version of it.
        let taken = |name: &str| files.iter().chain(&broken).any(|file| file.name == name);
        all.extend(
            SHIPPED
                .into_iter()
                .filter(|(name, _)| !taken(name))
                .map(plain),
        );
        all.append(&mut files);
        all.extend(broken);
        all
    }

    fn files(&self) -> Vec<Entry> {
        let Some(entries) = self.0.as_ref().and_then(|dir| std::fs::read_dir(dir).ok()) else {
            return Vec::new();
        };
        let mut stems: Vec<String> = entries
            .take(MOST_ENTRIES)
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().to_string_lossy().into_owned();
                let stem = name.strip_suffix(".json").filter(|stem| !stem.is_empty());
                stem.map(str::to_string)
            })
            .take(MOST_FILES)
            .collect();
        stems.sort_by_key(|stem| stem.to_ascii_lowercase());
        let mut left = LIST_BUDGET;
        stems
            .iter()
            .map(|stem| self.entry(stem, &mut left))
            .collect()
    }

    fn entry(&self, stem: &str, left: &mut u64) -> Entry {
        let refused = |problem| Broken {
            file: terminal_safe(stem),
            problem,
            detail: None,
        };
        let read = if !valid_name(stem) {
            Err(refused(Problem::BadName))
        } else if Value::parse(stem) != Some(Value::Named(stem.to_string())) {
            Err(refused(Problem::Reserved))
        } else {
            let size = self
                .path(stem)
                .and_then(|path| Stamp::of(&path))
                .map_or(0, |stamp| stamp.size.min(MAX_FILE + 1));
            match left.checked_sub(size) {
                None => Ok(None),
                Some(rest) => {
                    *left = rest;
                    match self.read(stem) {
                        Some(read) => read.map(|theme| Some(theme.mode)),
                        // Gone since the folder was read.
                        None => Err(refused(Problem::Unreadable)),
                    }
                }
            }
        };
        let (about, broken) = match read {
            Ok(None) => ("your file".to_string(), None),
            Ok(Some(mode)) => (format!("your file, {}", mode_text(mode)), None),
            Err(broken) => (format!("your file {}", broken.problem.text()), Some(broken)),
        };
        Entry {
            name: terminal_safe(stem),
            about,
            broken,
        }
    }
}

pub(crate) fn mode_text(mode: Mode) -> &'static str {
    match mode {
        Mode::Dark => "dark",
        Mode::Light => "light",
    }
}

/// `off, fx, light, dark, geist, …, or beige`: every value that can be picked
/// (`writeChoices`, `themes.zig:75-99`).
pub(crate) fn choices(list: &[Entry]) -> String {
    let named = list
        .iter()
        .filter(|entry| entry.broken.is_none())
        .map(|entry| entry.name.as_str())
        .filter(|name| !RESERVED.contains(name));
    let all: Vec<&str> = RESERVED.into_iter().chain(named).collect();
    if all.len() > MOST_CHOICES {
        let more = all.len() - MOST_CHOICES;
        return format!(
            "{}, or one of {more} more that /theme lists",
            all[..MOST_CHOICES].join(", ")
        );
    }
    let (last, rest) = all.split_last().expect("the reserved words");
    format!("{}, or {last}", rest.join(", "))
}

/// Whether a theme file can be called `name` (`validThemeName`,
/// `source.zig:721-728`): so it names no other folder.
fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        && !matches!(name, "." | "..")
}

/// The name of `name`'s variant for `mode`, by the ending themes are shared
/// under: `github-dark` and `github-light` (`siblingName`, `source.zig:23-43`).
fn sibling(name: &str, mode: Mode) -> Option<String> {
    let (ending, other) = [("dark", Mode::Dark), ("light", Mode::Light)]
        .into_iter()
        .find(|(ending, _)| {
            name.len() > ending.len() + 1
                && name.is_char_boundary(name.len() - ending.len())
                && name[name.len() - ending.len()..].eq_ignore_ascii_case(ending)
                && name[..name.len() - ending.len()].ends_with(['-', '_'])
        })?;
    if other == mode {
        return None;
    }
    let (base, was) = name.split_at(name.len() - ending.len());
    let mut wanted = mode_text(mode).to_string();
    if was.starts_with(|first: char| first.is_ascii_uppercase()) {
        wanted[..1].make_ascii_uppercase();
    }
    Some(format!("{base}{wanted}"))
}

/// `text` cut to what a sentence has room for, at a character's start.
fn shortened(text: &str) -> String {
    match text.char_indices().find(|(at, _)| *at >= MAX_DETAIL) {
        Some((at, _)) => format!("{}\u{2026}", &text[..at]),
        None => text.to_string(),
    }
}

/// Why a file did not load, and the first thing wrong in it as it wrote it.
type Refusal = (Problem, Option<String>);

/// The theme in the file at `path`.
fn read(path: &Path) -> Result<Theme, Refusal> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .read(true)
        // A link is refused rather than followed, a pipe with no writer opens
        // at once, and a terminal does not become this process's.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .map_err(|err| match err.raw_os_error() {
            Some(libc::ELOOP) => (Problem::Link, None),
            _ => (Problem::Unreadable, None),
        })?;
    // Judged by the file that was opened, not by its name.
    let opened = file.metadata().map_err(|_| (Problem::Unreadable, None))?;
    if !opened.is_file() {
        return Err((Problem::NotAFile, None));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| (Problem::Unreadable, None))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err((Problem::TooLarge, None));
    }
    parse(&bytes)
}

/// A theme document, in fx's own format or VS Code's (`parse`,
/// `theme.zig:1358-1378`).
fn parse(bytes: &[u8]) -> Result<Theme, Refusal> {
    let root: Json = serde_json::from_slice(bytes).map_err(|_| (Problem::NotJson, None))?;
    let parsed = match root.as_object() {
        None => Err("is not a JSON object".to_string()),
        Some(root) if of_an_editor(root) => vs_code(root),
        Some(root) => native(root),
    };
    parsed.map_err(|wrong| (Problem::NotATheme, Some(wrong)))
}

type Rgb = [u8; 3];

/// `#RGB`, `#RRGGBB` or `#RRGGBBAA` (`parseHexColor`, `theme.zig:786-809`).
fn hex(text: &str) -> Option<(Rgb, u8)> {
    let digits: Vec<u8> = text
        .strip_prefix('#')?
        .bytes()
        .map(|digit| char::from(digit).to_digit(16).map(|digit| digit as u8))
        .collect::<Option<_>>()?;
    match *digits.as_slice() {
        [r, g, b] => Some(([r * 17, g * 17, b * 17], 0xff)),
        [a, b, c, d, e, f] => Some(([a * 16 + b, c * 16 + d, e * 16 + f], 0xff)),
        [a, b, c, d, e, f, g, h] => Some(([a * 16 + b, c * 16 + d, e * 16 + f], g * 16 + h)),
        _ => None,
    }
}

/// A colour of fx's own format, which has no transparency.
fn colour(text: &str, at: &str, expected: &str) -> Result<Rgb, String> {
    match hex(text) {
        Some((rgb, 0xff)) => Ok(rgb),
        Some(_) => Err(format!(
            "{at} \"{text}\" has an alpha part, which this format does not take"
        )),
        None => Err(format!("{at} \"{text}\" is not a color: use {expected}")),
    }
}

const PLAIN_COLOUR: &str = "\"#RGB\" or \"#RRGGBB\"";
const ANY_COLOUR: &str = "\"#RGB\", \"#RRGGBB\", or {\"fg\", \"bg\", \"bold\", \"italic\"}";

/// A slot's value: a colour, or an object of `fg`, `bg`, `bold` and `italic`
/// (`parseSlotSpec`, `theme.zig:1424-1471`). A key it does not know is left
/// for a build that does.
fn style(value: &Json, at: &str) -> Result<Style, String> {
    let ink = |[r, g, b]: Rgb| Ink::Rgb(r, g, b);
    let object = match value {
        Json::String(text) => return Ok(Style::ink(ink(colour(text, at, ANY_COLOUR)?))),
        Json::Object(object) => object,
        _ => return Err(format!("{at} is not a color: use {ANY_COLOUR}")),
    };
    let mut style = Style::default();
    for (key, value) in object {
        let at = format!("{at}.{key}");
        let wrong =
            || format!("{at} must be a color for fg and bg, and true or false for bold and italic");
        match key.as_str() {
            "fg" | "bg" => {
                let text = value.as_str().ok_or_else(wrong)?;
                let ink = Some(ink(colour(text, &at, ANY_COLOUR)?));
                if key == "fg" {
                    style.fg = ink;
                } else {
                    style.bg = ink;
                }
            }
            "bold" => style.bold = value.as_bool().ok_or_else(wrong)?,
            "italic" => style.italic = value.as_bool().ok_or_else(wrong)?,
            _ => {}
        }
    }
    if style.fg.is_none() && style.bg.is_none() {
        return Err(format!("{at} needs \"fg\" or \"bg\""));
    }
    Ok(style)
}

/// The slot a file calls `key`, in its section.
fn slot(key: &str, syntax: bool) -> Option<Slot> {
    Slot::ALL
        .iter()
        .copied()
        .find(|slot| !key.is_empty() && slot.key() == key && slot.is_syntax() == syntax)
}

/// fx's own format: a few slots over its theme for one mode (`parseNative`,
/// `theme.zig:1514-1564`).
fn native(root: &Map<String, Json>) -> Result<Theme, String> {
    let mode = match root.get("type") {
        None => Mode::Dark,
        Some(value) => match value.as_str() {
            Some(text) if text.eq_ignore_ascii_case("dark") => Mode::Dark,
            Some(text) if text.eq_ignore_ascii_case("light") => Mode::Light,
            Some(text) => return Err(format!("type \"{text}\" must be \"dark\" or \"light\"")),
            None => return Err("type must be \"dark\" or \"light\"".to_string()),
        },
    };
    let mut theme = Theme::own(mode);
    match root.get("name") {
        Some(name) if name.as_str().is_none_or(str::is_empty) => {
            return Err("name must be a string that is not empty".to_string());
        }
        _ => {}
    }
    if let Some(value) = root.get("background") {
        let text = value
            .as_str()
            .ok_or_else(|| format!("background is not a color: use {PLAIN_COLOUR}"))?;
        theme.background = Some(colour(text, "background", PLAIN_COLOUR)?);
    }
    if let Some(value) = root.get("colors") {
        let colours = value
            .as_object()
            .ok_or("colors must be an object of slots")?;
        for (key, value) in colours {
            let at = format!("colors.{key}");
            let named = slot(key, false);
            if named.is_none() && key != "foreground" {
                continue;
            }
            let style = style(value, &at)?;
            // The terminal's own text, and a sign, take one colour alone.
            let marker = matches!(
                named,
                Some(Slot::DiffAddedMarker | Slot::DiffRemovedMarker) | None
            );
            let alone = style.fg.filter(|&fg| style == Style::ink(fg));
            if marker && alone.is_none() {
                return Err(format!("{at} takes one color and no other style"));
            }
            match (named, alone) {
                (Some(slot), _) => theme.set(slot, style),
                (None, Some(Ink::Rgb(r, g, b))) => theme.foreground = Some([r, g, b]),
                (None, _) => {}
            }
        }
        // A file written before `accent` coloured the activity's mark through
        // `permission_auto`.
        if !colours.contains_key("accent") && colours.contains_key("permission_auto") {
            follow(&mut theme, Slot::Accent, Slot::PermissionAuto);
        }
    }
    match root.get("syntax") {
        None => {}
        Some(Json::Bool(on)) => theme.highlight = *on,
        Some(Json::Object(syntax)) => {
            for (key, value) in syntax {
                if let Some(slot) = slot(key, true) {
                    theme.set(slot, style(value, &format!("syntax.{key}"))?);
                }
            }
            if !syntax.contains_key("constant") {
                follow_number(&mut theme);
            }
        }
        Some(_) => {
            return Err("syntax must be an object of code slots, or false".to_string());
        }
    }
    Ok(theme)
}

fn follow(theme: &mut Theme, slot: Slot, other: Slot) {
    if let Some(style) = theme.get(other) {
        theme.set(slot, style);
    }
}

/// A literal took the number's colour before it had one of its own
/// (`followSyntaxSlots`, `theme.zig:1620-1628`). That a call takes the
/// function's is `super::theme::Look`'s to say.
fn follow_number(theme: &mut Theme) {
    if theme.get(Slot::Number) != Theme::own(theme.mode).get(Slot::Number) {
        follow(theme, Slot::Constant, Slot::Number);
    }
}

/// Whether a document is an editor's theme: it has `tokenColors`, or a colour
/// whose name has a dot (`looksLikeVsCode`, `theme.zig:1380-1393`).
fn of_an_editor(root: &Map<String, Json>) -> bool {
    let dotted = |colours: &Map<String, Json>| colours.keys().any(|key| key.contains('.'));
    root.get("tokenColors").is_some_and(Json::is_array)
        || root
            .get("colors")
            .and_then(Json::as_object)
            .is_some_and(dotted)
}

/// A slot, the editor's colours it is written in -- the first the file has --
/// the ones behind it, and whether it is bold (`vscode_slot_map`,
/// `theme.zig:1641-1680`).
type Mapped = (Slot, &'static [&'static str], &'static [&'static str], bool);

const TEXT: &[&str] = &["editor.foreground", "foreground"];
const ADDED: &[&str] = &["editorGutter.addedBackground", "terminal.ansiGreen"];
const DELETED: &[&str] = &["editorGutter.deletedBackground", "terminal.ansiRed"];

const EDITOR: &[Mapped] = &[
    (
        Slot::Divider,
        &["editorLineNumber.foreground", "panel.border"],
        &[],
        false,
    ),
    (Slot::Hint, TEXT, &[], false),
    (
        Slot::Statusline,
        &["statusBar.foreground", "editor.foreground", "foreground"],
        &[],
        false,
    ),
    (Slot::Tag, TEXT, &[], true),
    (Slot::Subtitle, TEXT, &[], true),
    (Slot::NoticeLabel, TEXT, &[], true),
    (Slot::NoticeText, TEXT, &[], false),
    (
        Slot::Dim,
        &[
            "editorLineNumber.foreground",
            "editor.foreground",
            "foreground",
        ],
        &[],
        false,
    ),
    // Nothing to fall back on: a link in the text's colour is no link.
    (Slot::Link, &["textLink.foreground"], &[], false),
    (
        Slot::Warning,
        &["editorWarning.foreground", "terminal.ansiYellow"],
        &[],
        false,
    ),
    (Slot::Green, &["terminal.ansiGreen"], &[], false),
    (Slot::Red, &["terminal.ansiRed"], &[], false),
    (Slot::DiffAdded, ADDED, &[], false),
    (Slot::DiffRemoved, DELETED, &[], false),
    (Slot::DiffAddedMarker, ADDED, &[], false),
    (Slot::DiffRemovedMarker, DELETED, &[], false),
    (Slot::Bar, TEXT, &["editor.lineHighlightBackground"], false),
    (Slot::Selected, TEXT, &[], true),
    (Slot::PermissionAuto, TEXT, &[], false),
    (Slot::CardMarker, TEXT, &[], false),
    (Slot::CardAccent, TEXT, &[], false),
    (
        Slot::InlineCode,
        &["terminal.ansiCyan", "editor.foreground", "foreground"],
        &[],
        false,
    ),
    (
        Slot::TaskCompleted,
        &["terminal.ansiGreen", "editor.foreground", "foreground"],
        &[],
        false,
    ),
    (
        Slot::ToolStdout,
        &["terminal.foreground", "editor.foreground", "foreground"],
        &[],
        false,
    ),
    (
        Slot::ToolStderr,
        &[
            "editorWarning.foreground",
            "terminal.foreground",
            "editor.foreground",
        ],
        &[],
        false,
    ),
    (
        Slot::Accent,
        &["focusBorder", "button.background"],
        &[],
        false,
    ),
    (
        Slot::DiffAddedWord,
        &[],
        &[
            "diffEditor.insertedTextBackground",
            "diffEditor.insertedLineBackground",
        ],
        false,
    ),
    (
        Slot::DiffRemovedWord,
        &[],
        &[
            "diffEditor.removedTextBackground",
            "diffEditor.removedLineBackground",
        ],
        false,
    ),
    (Slot::Agent1, &["terminal.ansiBlue"], &[], false),
    (Slot::Agent2, &["terminal.ansiMagenta"], &[], false),
    (Slot::Agent3, &["terminal.ansiCyan"], &[], false),
    (Slot::Agent4, &["terminal.ansiYellow"], &[], false),
    (Slot::Agent5, &["terminal.ansiGreen"], &[], false),
    (Slot::Agent6, &["terminal.ansiRed"], &[], false),
];

/// The scope each slot of code and of Markdown takes its colour from
/// (`vscode_syntax_scopes` and `vscode_markdown_scopes`, `:1682-1702`).
const SCOPES: &[(Slot, &str)] = &[
    (Slot::Keyword, "keyword"),
    (Slot::Text, "string"),
    (Slot::Number, "constant.numeric"),
    (Slot::Comment, "comment"),
    (Slot::Function, "entity.name.function"),
    (Slot::Variable, "variable"),
    (Slot::Operator, "keyword.operator"),
    (Slot::Constant, "constant.language"),
    (Slot::Type, "entity.name.type"),
    (Slot::Punctuation, "punctuation"),
    (Slot::Heading, "markup.heading"),
    (Slot::Quote, "markup.quote"),
    (Slot::ListMarker, "punctuation.definition.list"),
];

/// A VS Code colour theme (`parseVsCode`, `theme.zig:1774-1859`). A colour
/// that is not one is left out, as an editor leaves it out.
fn vs_code(root: &Map<String, Json>) -> Result<Theme, String> {
    let empty = Map::new();
    let colours = root
        .get("colors")
        .and_then(Json::as_object)
        .unwrap_or(&empty);
    let first = |names: &[&str], over: Rgb| {
        names
            .iter()
            .find_map(|name| hex(colours.get(*name)?.as_str()?))
            .map(|(rgb, alpha)| blended(rgb, alpha, over))
    };
    let background = first(&["editor.background"], [0; 3]);
    let mode = match root.get("type") {
        Some(value) => {
            let is = |words: [&str; 2]| {
                value
                    .as_str()
                    .is_some_and(|text| words.iter().any(|word| word.eq_ignore_ascii_case(text)))
            };
            if is(["light", "hc-light"]) {
                Mode::Light
            } else if is(["dark", "hc"]) {
                Mode::Dark
            } else {
                let said = value.as_str().map(|text| format!(" \"{text}\""));
                return Err(format!(
                    "type{} must be \"dark\" or \"light\"",
                    said.unwrap_or_default()
                ));
            }
        }
        // By how bright its background is.
        None => match background {
            Some([r, g, b])
                if (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000 >= 128 =>
            {
                Mode::Light
            }
            _ => Mode::Dark,
        },
    };
    // What a transparent colour is seen over.
    let over = background.unwrap_or(match mode {
        Mode::Light => [0xff; 3],
        Mode::Dark => [0; 3],
    });
    let ink = |[r, g, b]: Rgb| Ink::Rgb(r, g, b);
    let mut theme = Theme::own(mode);
    for (slot, fg, bg, bold) in EDITOR {
        let style = Style {
            fg: first(fg, over).map(ink),
            bg: first(bg, over).map(ink),
            bold: *bold,
            ..Style::default()
        };
        // A sign takes one colour alone, which these two always are.
        if style.fg.is_some() || style.bg.is_some() {
            theme.set(*slot, style);
        }
    }
    let base = Theme::own(mode);
    if let Some(rules) = root.get("tokenColors").and_then(Json::as_array) {
        for (slot, scope) in SCOPES {
            if let Some((rgb, bold, italic)) = scoped(rules, scope, over) {
                let style = Style {
                    bold,
                    italic,
                    ..Style::ink(ink(rgb))
                };
                theme.set(*slot, style);
            }
        }
        if theme.get(Slot::Constant) == base.get(Slot::Constant) {
            follow_number(&mut theme);
        }
    }
    let same = |slot| theme.get(slot) == base.get(slot);
    if same(Slot::Accent) && !same(Slot::PermissionAuto) {
        follow(&mut theme, Slot::Accent, Slot::PermissionAuto);
    }
    Ok(theme)
}

/// `rgb` as it is seen over `under` (`blendOver`, `theme.zig:813-822`).
fn blended(rgb: Rgb, alpha: u8, under: Rgb) -> Rgb {
    let alpha = u32::from(alpha);
    std::array::from_fn(|at| {
        let sum = u32::from(rgb[at]) * alpha + u32::from(under[at]) * (255 - alpha);
        ((sum + 127) / 255) as u8
    })
}

/// The rule that colours `want` best: one for that very scope before one for
/// a narrower one, and the later of two alike (`tokenColorMatch`,
/// `theme.zig:1716-1757`).
fn scoped(rules: &[Json], want: &str, over: Rgb) -> Option<(Rgb, bool, bool)> {
    let score = |scopes: &str| {
        scopes
            .split(',')
            .map(|scope| scope.trim_matches([' ', '\t']))
            .map(|scope| match scope.strip_prefix(want) {
                Some("") => 2,
                Some(rest) if rest.starts_with('.') && !scope.contains(' ') => 1,
                _ => 0,
            })
            .max()
            .unwrap_or(0)
    };
    let mut best = (0, None);
    for rule in rules {
        let Some(settings) = rule.get("settings") else {
            continue;
        };
        let foreground = settings.get("foreground").and_then(Json::as_str);
        let Some((rgb, alpha)) = foreground.and_then(hex) else {
            continue;
        };
        let score = match rule.get("scope") {
            Some(Json::String(scopes)) => score(scopes),
            Some(Json::Array(scopes)) => scopes
                .iter()
                .filter_map(Json::as_str)
                .map(score)
                .max()
                .unwrap_or(0),
            _ => 0,
        };
        if score == 0 || score < best.0 {
            continue;
        }
        let font = settings
            .get("fontStyle")
            .and_then(Json::as_str)
            .unwrap_or("");
        let style = (
            blended(rgb, alpha, over),
            font.contains("bold"),
            font.contains("italic"),
        );
        best = (score, Some(style));
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A themes folder of these files.
    fn folder(files: &[(&str, &str)]) -> (tempfile::TempDir, Folder) {
        let home = tempfile::tempdir().expect("a home");
        let dir = home.path().join("themes");
        std::fs::create_dir(&dir).expect("a folder");
        for (name, text) in files {
            std::fs::write(dir.join(name), text).expect("a file");
        }
        let folder = Folder::of(Some(home.path()));
        (home, folder)
    }

    fn theme(folder: &Folder, name: &str, mode: Mode) -> Theme {
        match folder.find(name, mode) {
            Found::Theme(theme) => *theme,
            other => panic!("{name} on {mode:?}: {other:?}"),
        }
    }

    fn rgb(r: u8, g: u8, b: u8) -> Option<Style> {
        Some(Style::ink(Ink::Rgb(r, g, b)))
    }

    #[test]
    fn a_setting_is_one_of_four_words_in_any_case_or_a_name() {
        assert_eq!(Value::parse(""), None);
        for (text, value, saved) in [
            ("OFF", Value::Off, "off"),
            ("fx", Value::Own, "fx"),
            ("Light", Value::Pinned(Mode::Light), "light"),
            ("dark", Value::Pinned(Mode::Dark), "dark"),
            ("Geist", Value::Named("Geist".into()), "Geist"),
        ] {
            assert_eq!(Value::parse(text), Some(value.clone()));
            assert_eq!(value.text(), saved);
        }
    }

    #[test]
    fn a_file_sets_a_few_slots_over_fxs_own_theme() {
        let (_home, folder) = folder(&[(
            "mine.json",
            r##"{"type": "dark", "name": "Mine", "background": "#101112",
                "colors": {"dim": "#abc", "foreground": "#FFFFFF", "later": 7,
                    "tag": {"fg": "#010203", "bg": "#040506", "bold": true, "italic": true, "x": 1},
                    "permission_auto": "#070809"},
                "syntax": {"number": "#0a0b0c"}, "$schema": "x"}"##,
        )]);
        let mine = theme(&folder, "mine", Mode::Dark);
        let own = Theme::own(Mode::Dark);
        assert_eq!(mine.get(Slot::Dim), rgb(0xaa, 0xbb, 0xcc));
        assert_eq!(
            mine.get(Slot::Tag),
            Some(Style {
                fg: Some(Ink::Rgb(1, 2, 3)),
                bg: Some(Ink::Rgb(4, 5, 6)),
                bold: true,
                italic: true,
                reverse: false,
            })
        );
        assert_eq!(mine.get(Slot::Hint), own.get(Slot::Hint));
        assert_eq!(mine.background, Some([0x10, 0x11, 0x12]));
        assert_eq!(mine.foreground, Some([0xff; 3]));
        // The activity's mark and a literal follow what they were drawn in
        // before they had a slot.
        assert_eq!(mine.get(Slot::Accent), rgb(7, 8, 9));
        assert_eq!(mine.get(Slot::Constant), rgb(10, 11, 12));
        assert!(mine.highlight);
    }

    #[test]
    fn code_can_be_left_without_colours() {
        let (_home, folder) = folder(&[("flat.json", r#"{"syntax": false}"#)]);
        assert!(!theme(&folder, "flat", Mode::Dark).highlight);
    }

    #[test]
    fn only_colours_come_out_of_a_file() {
        // Whatever a file holds, a slot is three channels and two switches: a
        // sequence, a path or a command in one is a file that does not load,
        // or a key nobody reads.
        let evil = "\\u001b]52;c;aGk=\\u0007";
        for text in [
            format!(r#"{{"colors": {{"dim": "{evil}"}}}}"#),
            format!(r##"{{"colors": {{"dim": "#abc{evil}"}}}}"##),
            r##"{"colors": {"dim": "38;2;1;2;3m"}}"##.to_string(),
            r##"{"colors": {"dim": {"fg": "#fff", "bold": "1m\u001b[2J"}}}"##.to_string(),
            r##"{"colors": {"dim": ["#fff"]}}"##.to_string(),
        ] {
            let (_home, folder) = folder(&[("evil.json", &text)]);
            let Found::Broken(broken) = folder.find("evil", Mode::Dark) else {
                panic!("{text} loaded");
            };
            let said = broken.to_string();
            assert!(
                said.starts_with("~/.xfx/themes/evil.json is not a theme xfx can read (colors.dim"),
                "{said:?}"
            );
            assert!(!said.chars().any(char::is_control), "{said:?}");
        }
        let (_home, folder) = folder(&[(
            "keys.json",
            &format!(r##"{{"command": "rm", "path": "/etc", "colors": {{"{evil}": "#fff"}}}}"##),
        )]);
        assert_eq!(theme(&folder, "keys", Mode::Dark), Theme::own(Mode::Dark));
    }

    #[test]
    fn a_bad_file_says_the_first_thing_wrong_in_it() {
        for (text, wrong) in [
            ("{", "is not valid JSON"),
            ("[]", "is not a theme xfx can read (is not a JSON object)"),
            (
                r#"{"type": "blue"}"#,
                "is not a theme xfx can read (type \"blue\" must be \"dark\" or \"light\")",
            ),
            (
                r#"{"colors": {"divider": "red", "dim": "blue"}}"#,
                "is not a theme xfx can read (colors.divider \"red\" is not a color: use \"#RGB\", \
                 \"#RRGGBB\", or {\"fg\", \"bg\", \"bold\", \"italic\"})",
            ),
            (
                r##"{"colors": {"dim": "#11223344"}}"##,
                "is not a theme xfx can read (colors.dim \"#11223344\" has an alpha part, which \
                 this format does not take)",
            ),
            (
                r##"{"colors": {"diff_added_marker": {"fg": "#fff", "bold": true}}}"##,
                "is not a theme xfx can read (colors.diff_added_marker takes one color and no \
                 other style)",
            ),
            (
                r#"{"syntax": 3}"#,
                "is not a theme xfx can read (syntax must be an object of code slots, or false)",
            ),
        ] {
            let (_home, folder) = folder(&[("x.json", text)]);
            let Found::Broken(broken) = folder.find("x", Mode::Dark) else {
                panic!("{text} loaded");
            };
            assert_eq!(broken.to_string(), format!("~/.xfx/themes/x.json {wrong}"));
        }
        // And only as much of it as a sentence has room for.
        let long = format!(r#"{{"colors": {{"dim": "{}"}}}}"#, "é".repeat(4000));
        let (_home, folder) = folder(&[("x.json", &long)]);
        let Found::Broken(broken) = folder.find("x", Mode::Dark) else {
            panic!("it loaded");
        };
        assert!(broken.to_string().len() < 260, "{broken}");
        assert!(broken.to_string().ends_with("\u{2026})"), "{broken}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_a_pipe_a_folder_and_a_large_file_are_refused_at_once() {
        let (home, folder) = folder(&[("good.json", "{}")]);
        let dir = home.path().join("themes");
        let secret = home.path().join("secret");
        std::fs::write(&secret, r#"{"type": "dark"}"#).expect("a file");
        std::os::unix::fs::symlink(&secret, dir.join("link.json")).expect("a link");
        std::os::unix::fs::symlink(dir.join("gone"), dir.join("lost.json")).expect("a link");
        std::fs::create_dir(dir.join("dir.json")).expect("a folder");
        // A pipe nobody writes to: opening it must not wait.
        let pipe = dir.join("pipe.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        // Over the limit by one byte, and exactly at it.
        let pad = |len: u64| format!("{{}}{}", " ".repeat(len as usize - 2));
        std::fs::write(dir.join("large.json"), pad(MAX_FILE + 1)).expect("a file");
        std::fs::write(dir.join("full.json"), pad(MAX_FILE)).expect("a file");
        for (name, problem) in [
            ("link", Problem::Link),
            ("lost", Problem::Link),
            ("dir", Problem::NotAFile),
            ("pipe", Problem::NotAFile),
            ("large", Problem::TooLarge),
        ] {
            let Found::Broken(broken) = folder.find(name, Mode::Dark) else {
                panic!("{name} loaded");
            };
            assert_eq!(broken.problem, problem, "{name}");
        }
        assert_eq!(theme(&folder, "full", Mode::Dark), Theme::own(Mode::Dark));
        // Each is a row that says so, under the ones that load.
        let rows = folder.list();
        let files: Vec<&str> = rows[6..].iter().map(|row| row.name.as_str()).collect();
        assert_eq!(
            files,
            ["full", "good", "dir", "large", "link", "lost", "pipe"]
        );
        assert_eq!(rows[7].about, "your file, dark");
        assert_eq!(
            rows[10].about,
            "your file is a link, which xfx does not follow"
        );
    }

    #[test]
    fn a_name_is_a_file_of_the_folder_and_nothing_else() {
        let (home, folder) = folder(&[("ok-1_a.b.json", "{}")]);
        std::fs::write(home.path().join("out.json"), "{}").expect("a file");
        theme(&folder, "ok-1_a.b", Mode::Dark);
        let long = "n".repeat(MAX_NAME + 1);
        for name in ["../out", "/out", ".", "..", "", "a b", "a\0b", "é", &long] {
            assert_eq!(folder.find(name, Mode::Dark), Found::Missing, "{name:?}");
        }
    }

    #[test]
    fn a_theme_for_the_other_mode_gives_way_to_its_sibling() {
        let light = r##"{"type": "light", "colors": {"dim": "#010101"}}"##;
        let dark = r##"{"type": "dark", "colors": {"dim": "#020202"}}"##;
        let (_home, folder) = folder(&[
            ("pair-dark.json", dark),
            ("pair-light.json", light),
            ("Big_Dark.json", dark),
            ("Big_Light.json", light),
            ("solo.json", dark),
            ("same-dark.json", dark),
            ("same-light.json", dark),
            ("half-dark.json", dark),
            ("half-light.json", "{"),
            ("own.json", r##"{"type": "dark", "background": "#000000"}"##),
        ]);
        for name in ["pair-dark", "pair-light", "Big_Dark", "Big_Light"] {
            for (mode, dim) in [(Mode::Light, 1), (Mode::Dark, 2)] {
                assert_eq!(
                    theme(&folder, name, mode).get(Slot::Dim),
                    rgb(dim, dim, dim),
                    "{name} {mode:?}"
                );
            }
        }
        assert_eq!(folder.find("solo", Mode::Light), Found::OtherMode);
        assert_eq!(folder.find("same-dark", Mode::Light), Found::OtherMode);
        // The sibling that would be read is the one that is broken.
        let Found::Broken(broken) = folder.find("half-dark", Mode::Light) else {
            panic!("it loaded");
        };
        assert_eq!(
            broken.to_string(),
            "~/.xfx/themes/half-light.json is not valid JSON"
        );
        // One that brings its background reads the same on either.
        assert_eq!(theme(&folder, "own", Mode::Light).mode, Mode::Dark);
        assert_eq!(sibling("dark", Mode::Light), None);
        assert_eq!(sibling("-dark", Mode::Light), None);
        assert_eq!(
            sibling("ünï-dark", Mode::Light).as_deref(),
            Some("ünï-light")
        );
    }

    #[test]
    fn a_shipped_theme_is_found_after_the_persons_file_of_its_name() {
        let (_home, folder) = folder(&[]);
        assert_eq!(
            folder.find("geist", Mode::Light),
            Found::Theme(shipped("geist", Mode::Light).expect("it ships").into())
        );
        assert_eq!(folder.find("nosuch", Mode::Light), Found::Missing);
        assert!(matches!(
            Folder::default().find("beige", Mode::Dark),
            Found::Theme(_)
        ));
        let (_home, folder) = self::folder(&[("geist.json", "{}")]);
        assert_eq!(theme(&folder, "geist", Mode::Dark), Theme::own(Mode::Dark));
        let names: Vec<String> = folder.list().into_iter().map(|row| row.name).collect();
        assert_eq!(
            names,
            ["off", "fx", "breadbin", "dotmatrix", "beige", "geist"]
        );
    }

    #[test]
    fn the_list_is_bounded_and_every_name_in_it_is_safe_to_show() {
        let (home, folder) = folder(&[("Dark.json", "{}"), ("a b.json", "{}"), ("n.txt", "{}")]);
        let dir = home.path().join("themes");
        let rows = folder.list();
        assert_eq!(rows[6].name, "a b");
        assert_eq!(rows[6].about, "your file has a name /theme can't take");
        assert_eq!(
            rows[7].about,
            "your file has a name xfx keeps for its own values"
        );
        assert_eq!(rows.len(), 8);
        let hostile = "x\u{1b}[2J\u{202e}.json";
        std::fs::write(dir.join(hostile), "{}").expect("a file");
        for row in folder.list() {
            assert!(!row.name.contains(['\u{1b}', '\u{202e}']), "{:?}", row.name);
        }
        for index in 0..MOST_FILES + 20 {
            std::fs::write(dir.join(format!("t{index}.json")), "{}").expect("a file");
        }
        assert_eq!(folder.list().len(), 6 + MOST_FILES);
        // What it would have to read is bounded too: past that, a file is
        // listed by its name.
        let entry = |left: &mut u64| folder.entry("t1", left).about;
        assert_eq!(entry(&mut 2), "your file, dark");
        assert_eq!(entry(&mut 1), "your file");
    }

    #[test]
    fn the_choices_are_every_value_that_loads() {
        let (home, folder) = folder(&[("mine.json", "{}"), ("bad.json", "")]);
        assert_eq!(
            choices(&folder.list()),
            "off, fx, light, dark, geist, breadbin, dotmatrix, beige, or mine"
        );
        for index in 0..30 {
            let path = home.path().join(format!("themes/t{index}.json"));
            std::fs::write(path, "{}").expect("a file");
        }
        assert!(choices(&folder.list()).ends_with(", or one of 15 more that /theme lists"));
    }

    #[test]
    fn an_editors_theme_is_read_through_its_own_names() {
        // The rules of `parseVsCode` and `tokenColorMatch`,
        // `theme.zig:1716-1859`.
        let (_home, folder) = folder(&[(
            "editor.json",
            r##"{"colors": {"editor.background": "#ffffff", "editor.foreground": "#111111",
                    "editorLineNumber.foreground": "#00000080", "terminal.ansiGreen": "#00ff00",
                    "terminal.ansiRed": "nothing", "editor.lineHighlightBackground": "#eeeeee"},
                "tokenColors": [
                    {"scope": "comment, string.quoted", "settings": {"foreground": "#010101"}},
                    {"scope": ["string"], "settings": {"foreground": "#020202", "fontStyle": "italic bold"}},
                    {"scope": "string.other", "settings": {"foreground": "#030303"}},
                    {"scope": "source keyword", "settings": {"foreground": "#040404"}},
                    {"scope": "constant.numeric", "settings": {"foreground": "#050505"}},
                    {"scope": "markup.heading", "settings": {"foreground": "#060606"}}]}"##,
        )]);
        // Light by its background, which says no type.
        let editor = theme(&folder, "editor", Mode::Light);
        let own = Theme::own(Mode::Light);
        assert_eq!(editor.get(Slot::Hint), rgb(0x11, 0x11, 0x11));
        // A transparent colour as it is seen over that background.
        assert_eq!(editor.get(Slot::Dim), rgb(0x7f, 0x7f, 0x7f));
        assert_eq!(editor.get(Slot::Red), own.get(Slot::Red));
        assert_eq!(
            editor.get(Slot::Bar),
            Some(Style {
                bg: Some(Ink::Rgb(0xee, 0xee, 0xee)),
                ..Style::ink(Ink::Rgb(0x11, 0x11, 0x11))
            })
        );
        assert_eq!(editor.get(Slot::Comment), rgb(1, 1, 1));
        assert_eq!(
            editor.get(Slot::Text),
            Some(Style {
                italic: true,
                ..Style::strong(Ink::Rgb(2, 2, 2))
            })
        );
        assert_eq!(editor.get(Slot::Keyword), own.get(Slot::Keyword));
        assert_eq!(editor.get(Slot::Constant), rgb(5, 5, 5));
        assert_eq!(editor.get(Slot::Heading), rgb(6, 6, 6));
        // No accent of its own: the mark is the text's colour.
        assert_eq!(editor.get(Slot::Accent), rgb(0x11, 0x11, 0x11));
    }
}
