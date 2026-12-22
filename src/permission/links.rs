//! Whether a write lands where a protected entry's links lead.
//!
//! [`super::MutationPlan::sensitive_auto_write_target`] names a file auto does
//! not change by the components of its own path. A link defeats that: with
//! `~/.zshenv` a link to `~/dotfiles/zshenv`, or `~/.vim/pack/dev/start/x` a
//! link to a plugin under development, the written path names nothing
//! protected and the next shell or editor runs exactly the bytes written. So
//! auto also asks whether any protected entry *leads* to the target.
//!
//! # Identities, not spellings
//!
//! Two paths to one file need not be one string: a non-ASCII case variant or
//! a decomposed name on a volume that folds them, macOS's
//! `/System/Volumes/Data` spelling of the same directory, a bind mount. So
//! nothing here compares paths. What is compared is the object each path
//! opens -- its device and inode, as `stat` reports them, following links:
//!
//! - every protected entry below every base (the home directory, every
//!   authorized root, and `$XDG_CONFIG_HOME` / `$ZDOTDIR` when the front end
//!   names them) is opened and recorded by identity, and so is every file
//!   git's global configuration (`~/.gitconfig`, `~/.config/git/config`,
//!   `$XDG_CONFIG_HOME/git/config`) includes, recursively
//!   ([`super::gitconfig`]) -- an included file is that configuration, and a
//!   `filter.<driver>.clean` written there runs on the user's next `git
//!   status`;
//! - every protected entry that is a directory is listed, recursively, and
//!   every directory and every link target found in it is recorded too -- a
//!   link to a directory is listed in its turn, and a directory once;
//! - the write is held when the target, or any directory above it that
//!   exists, is one of the recorded objects.
//!
//! A protected path that is not there yet -- `~/.config/fish` with `~/.config`
//! a link to `repo/config`, or a link that dangles -- has no identity. It is
//! recorded as its nearest directory that exists, by identity, plus the names
//! still missing below it, and the write is held when it would create those
//! names in that directory. Only those names are compared as strings, folded
//! as a case-insensitive volume folds them ([`crate::workspace::fold_case`]),
//! and only when they are ASCII: a missing name with anything else in it
//! cannot be compared without the volume's own normalization, so the check
//! asks.
//!
//! A plain file found inside a protected directory is not recorded on its
//! own (its directory is): the write tools replace a file by renaming a new
//! one over it, so a write cannot reach a protected file through a hard link
//! to it, nor onto a file bind mount (the rename fails).
//!
//! # Failing closed
//!
//! Only a lookup that answers *not there* (`ENOENT`, or `ENOTDIR` below a
//! file) clears anything. A directory that cannot be searched or listed, a
//! link that cannot be read, a loop (`ELOOP`, or more than [`MAX_LINK_HOPS`]
//! dangling links in a row), more than [`MAX_WALK_ENTRIES`] entries listed in
//! one check, or a target whose own directories cannot be inspected: xfx
//! cannot say, and auto asks.
//!
//! # The bound, and why there is no cache
//!
//! The check runs when auto is about to admit the write, every time, so
//! nothing it finds can be stale. [`MAX_WALK_ENTRIES`] is per check, across
//! every base and entry: 65,536 directory entries, about a tenth of a second
//! to list on an APFS volume (53,000 entries measured at 80 ms). A home whose
//! protected directories hold more -- an Emacs with every package's checkout
//! under `~/.emacs.d` -- makes auto ask for every write, which is the safe
//! direction. A cache would be cheaper and would have to know when a link was
//! added below `~/.vim`, which no single `mtime` says.

use std::collections::{HashSet, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::authority::SENSITIVE_AUTO_WRITE_SEQUENCES;

/// The most directory entries one check lists before it gives up and asks.
pub(crate) const MAX_WALK_ENTRIES: usize = 65_536;

/// How many dangling links in a row one resolution follows; a chain that
/// resolves is followed by the kernel, which stops at its own bound (`ELOOP`).
pub(crate) const MAX_LINK_HOPS: u8 = 32;

/// Why auto holds a write to `target`, as a clause that finishes "because",
/// when the target is inside a git directory, when a protected entry or a
/// configuration file the user's git reads leads to it, or when xfx could
/// not tell; `None` when every one was looked at and none does.
pub(crate) fn link_hold(target: &Path, check: &LinkCheck) -> Option<String> {
    hold_within(target, check, MAX_WALK_ENTRIES)
}

/// Where a write is checked against: the bases protected entries are looked
/// for below, the authorized roots git is asked about, and what the user's
/// git is told about its configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkCheck {
    pub bases: Vec<Base>,
    pub roots: Vec<PathBuf>,
    pub git: super::GitEnvironment,
}

/// A directory protected entries are looked for below.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Base {
    /// The home directory: every entry, as listed, and what git's global
    /// configuration there (`.gitconfig`, `.config/git/config`) includes.
    Home(PathBuf),
    /// A root, or `$ZDOTDIR`: every entry, as listed.
    Root(PathBuf),
    /// A directory standing for `~/.config` -- `$XDG_CONFIG_HOME` -- where
    /// the entries under `.config` are found without that component, and
    /// what `git/config` there includes.
    Config(PathBuf),
}

impl Base {
    /// The bases the process's environment names besides the home
    /// directory: `$XDG_CONFIG_HOME`, which fish, git, neovim and tmux read in
    /// place of `~/.config`, and `$ZDOTDIR`, where zsh reads its startup files
    /// in place of `~`. Each only when it is an absolute path. For a front end
    /// to hand its tools ([`crate::tools::ToolContext::with_link_bases`]).
    ///
    /// And a relative `HOME`, which is no profile home
    /// (`crate::config::home_dir`) but is still what a command xfx runs is
    /// handed (`crate::permission::authority`'s environment): its shell, its
    /// git and the rest find their dotfiles under it, from their own folder.
    /// So it is a home base where xfx was started -- its entries, and what
    /// git's global configuration there includes -- as the profile home was
    /// before a relative `HOME` stopped being one. Upstream has no such check
    /// to copy: auto refuses by the written path's own components only
    /// (`pathContainsComponentSequence`, `tool_admission.zig:695-716`), and
    /// its `homeDir` gives a relative `HOME` to nobody.
    ///
    /// **Its limit: one folder.** The base is that `HOME` under the folder xfx
    /// was started in. A command run elsewhere -- in a terminal `cwd` the
    /// model names (`crate::tools::terminal`) -- finds the same `HOME` under
    /// its own folder, and a link there is not looked at: a shell reads
    /// `<folder>/<HOME>/.zshrc`, and a git the terminal runs there reads
    /// `<folder>/<HOME>/.gitconfig`, which the configuration walk does not
    /// seed (`super::gitconfig` asks git with this base's absolute `HOME`,
    /// and seeds `.gitconfig` from it alone). Not added per command: a write is
    /// checked before any command chooses its folder, and the folders a
    /// later command may name are every directory in scope, so a base per
    /// root would cover the roots and not their subdirectories while reading
    /// as complete. What it needs is a link already planted under such a
    /// folder's relative home, which only the person can plant: auto refuses
    /// a write to `.zshrc` and the rest by name (`super::authority`).
    pub fn from_environment() -> Vec<Self> {
        let absolute = |name: &str| {
            process_env!("permission::LinkBase::from_environment", var_os(name))
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let relative_home = process_env!("permission::LinkBase::from_environment", var_os("HOME"))
            .map(PathBuf::from)
            .filter(|home| !home.as_os_str().is_empty() && home.is_relative())
            .and_then(|home| std::env::current_dir().ok().map(|cwd| cwd.join(home)));
        absolute("XDG_CONFIG_HOME")
            .map(Self::Config)
            .into_iter()
            .chain(absolute("ZDOTDIR").map(Self::Root))
            .chain(relative_home.map(Self::Home))
            .collect()
    }

    /// Every protected entry below this base, and whether it is a `.git`.
    fn entries(&self) -> Vec<(PathBuf, bool)> {
        let (base, config) = match self {
            Self::Home(base) | Self::Root(base) => (base, false),
            Self::Config(base) => (base, true),
        };
        SENSITIVE_AUTO_WRITE_SEQUENCES
            .iter()
            .filter_map(|sequence| {
                let parts = if config {
                    sequence.strip_prefix(&[".config"][..])?
                } else {
                    sequence
                };
                Some((
                    parts
                        .iter()
                        .fold(base.clone(), |path, part| path.join(part)),
                    parts == [".git"],
                ))
            })
            .collect()
    }
}

/// What of the profile only the person changes, and what each holds: their
/// `AGENTS.md` is their own word to the model, which can allow a push. The
/// sessions, last, are a folder: a session's `permissions.json` and the
/// "always" answers in its log.
const PROFILE_CONTROL_FILES: &[(&str, &str)] = &[
    (
        "settings.json",
        "holds xfx's permission mode, rules and approvals",
    ),
    ("mcp.json", "names the MCP servers xfx starts"),
    ("AGENTS.md", "holds the user's own instructions"),
    (SESSIONS, "holds what each saved session was allowed"),
];
const SESSIONS: &str = "sessions";

/// The same, of a project: in any folder, since any folder can be the
/// workspace of a later run (`control_file_targets.zig:78-80@v0.0.21`).
const PROJECT_CONTROL_FILES: &[(&str, &str)] = &[
    (".mcp.json", "names the MCP servers xfx starts"),
    (".xfx.json", "holds a project's xfx settings"),
];

/// How many of an MCP call's arguments are looked up as paths before the call
/// is put to the person unread.
const MAX_ARGUMENT_PATHS: usize = 1024;

/// The files xfx keeps its own permissions and servers in, as the volume
/// names them: a file tool asks the person before it changes one, in every
/// mode (`classify`, `control_file_targets.zig:62-150@v0.0.21`).
///
/// A project's are known by name. All of them are known by where they lead --
/// the same objects and the same missing names the module's own check goes
/// by -- so a link, another case, `/private` or a hard link is no way past.
/// **What is not looked at is what runs**: a command, or a server's tool that
/// is not told the path, changes one unasked where the mode lets it run.
pub(crate) struct ControlFiles {
    homes: Vec<PathBuf>,
    leads: Vec<(Lead, String)>,
    /// Why one of them could not be looked at. It could then lead anywhere,
    /// so every change needs the person until it can be.
    unchecked: Option<String>,
}

impl ControlFiles {
    pub(crate) fn of(check: &LinkCheck) -> Self {
        let homes: Vec<PathBuf> = check
            .bases
            .iter()
            .filter_map(|base| match base {
                Base::Home(home) => Some(home.join(crate::config::PROFILE_DIR_NAME)),
                _ => None,
            })
            .collect();
        let named = |folders: &[PathBuf], files: &'static [(&str, &str)]| {
            folders
                .iter()
                .flat_map(|folder| {
                    files
                        .iter()
                        .map(|(name, holds)| (folder.join(name), *holds))
                })
                .collect::<Vec<_>>()
        };
        let mut found = Self {
            leads: Vec::new(),
            unchecked: None,
            homes,
        };
        for (path, holds) in named(&found.homes, PROFILE_CONTROL_FILES)
            .into_iter()
            .chain(named(&check.roots, PROJECT_CONTROL_FILES))
        {
            match resolve(&path, MAX_LINK_HOPS) {
                Ok(lead) => found
                    .leads
                    .push((lead, format!("`{}` {holds}", path.display()))),
                Err(why) => {
                    found.unchecked.get_or_insert(why);
                }
            }
        }
        found
    }

    /// Why a change to `target`, whose directories are real, is the person's
    /// to allow, as a clause.
    pub(crate) fn holding(&self, target: &Path) -> Option<String> {
        if let Some(because) = project_control_file(target) {
            return Some(because);
        }
        // By its place, whatever is there: what the file tools let past the
        // `.xfx` on its path is always asked about.
        if let Some(home) = self
            .homes
            .iter()
            .filter_map(|profile| profile.parent())
            .find(|home| is_profile_file(target, home))
        {
            return Some(format!(
                "`{}` is one of xfx's own files",
                home.join(crate::config::PROFILE_DIR_NAME)
                    .join(target.file_name()?)
                    .display()
            ));
        }
        let unchecked = |why: &str| {
            format!("xfx could not check whether this is one of its own permission files ({why})")
        };
        let chain = match Chain::of(target) {
            Ok(chain) => chain,
            Err(why) => return Some(unchecked(&why)),
        };
        self.leads
            .iter()
            .find(|(lead, _)| chain.reached_by(lead))
            .map(|(_, because)| because.clone())
            .or_else(|| self.unchecked.as_deref().map(unchecked))
    }

    /// Why an MCP call with `arguments` is the person's to allow: one of its
    /// strings, whole, is the path of a control file, of the profile folder,
    /// or a `file:` URL of either. What the server does with it is not known,
    /// so a call that would only read asks too. `anchored` is the absolute
    /// path a string names.
    pub(crate) fn named_in(
        &self,
        arguments: &Value,
        anchored: impl Fn(&str) -> PathBuf,
    ) -> Option<String> {
        let mut looked_up = 0;
        let mut left = vec![arguments];
        while let Some(value) = left.pop() {
            let strings: Vec<&str> = match value {
                Value::String(text) => vec![text],
                Value::Array(items) => {
                    left.extend(items);
                    continue;
                }
                Value::Object(fields) => {
                    left.extend(fields.values());
                    fields.keys().map(String::as_str).collect()
                }
                _ => continue,
            };
            for text in strings {
                let text = text.trim();
                if text.is_empty() || text.len() > 4096 || text.contains(['\n', '\0']) {
                    continue;
                }
                let url = reqwest::Url::parse(text)
                    .ok()
                    .filter(|url| url.scheme() == "file")
                    .and_then(|url| url.to_file_path().ok());
                let path = url.unwrap_or_else(|| anchored(text));
                if let Some(because) = named_as_profile(&path) {
                    return Some(because);
                }
                // A word that is no file here is a word.
                if !text.contains('/')
                    && project_control_file(&path).is_none()
                    && std::fs::symlink_metadata(&path).is_err()
                {
                    continue;
                }
                looked_up += 1;
                if looked_up > MAX_ARGUMENT_PATHS {
                    return Some(format!(
                        "xfx checks at most {MAX_ARGUMENT_PATHS} of a call's arguments for its own permission files"
                    ));
                }
                let real = crate::workspace::path::real_parent(&path);
                let same = |folder: &PathBuf| match (
                    std::fs::metadata(folder),
                    std::fs::metadata(&real),
                ) {
                    (Ok(folder), Ok(real)) => Identity::of(&folder) == Identity::of(&real),
                    _ => false,
                };
                if let Some(folder) = self.homes.iter().find(|folder| same(folder)) {
                    return Some(format!(
                        "`{}` holds xfx's own settings and the user's instructions",
                        folder.display()
                    ));
                }
                if let Some(because) = self.holding(&real) {
                    return Some(because);
                }
            }
        }
        None
    }
}

/// Whether `target` is `home`'s own `.xfx/settings.json`, `.xfx/mcp.json` or
/// `.xfx/AGENTS.md` by its place: the files under `.xfx` a file tool may change
/// once the person has said yes. Nothing else there is one, and no other
/// `.xfx` is.
pub(crate) fn is_profile_file(target: &Path, home: &Path) -> bool {
    let folded = |path: Option<&Path>| {
        path.and_then(Path::file_name)
            .map(|name| fold(&name.to_string_lossy()))
            .unwrap_or_default()
    };
    let profile = target.parent();
    let object = |path: &Path| std::fs::metadata(path).map(|found| Identity::of(&found));
    let name = folded(Some(target));
    PROFILE_CONTROL_FILES
        .iter()
        .any(|(file, _)| *file != SESSIONS && fold(file) == name)
        && folded(profile) == crate::config::PROFILE_DIR_NAME
        && profile
            .and_then(Path::parent)
            .is_some_and(|above| matches!((object(above), object(home)), (Ok(a), Ok(b)) if a == b))
}

/// The project control file `path` names, or passes through, as a clause.
fn project_control_file(path: &Path) -> Option<String> {
    let names: Vec<String> = path
        .iter()
        .map(|name| fold(&name.to_string_lossy()))
        .collect();
    PROJECT_CONTROL_FILES
        .iter()
        .find(|(file, _)| names.iter().any(|name| name == file))
        .map(|(file, holds)| format!("`{file}` {holds}"))
}

/// The profile folder, or a control file in it, that `path` names by its
/// spelling, whoever's home it is under.
fn named_as_profile(path: &Path) -> Option<String> {
    let names: Vec<String> = crate::workspace::path::folded(path)
        .iter()
        .map(|name| fold(&name.to_string_lossy()))
        .collect();
    let at = names
        .iter()
        .rposition(|name| name == crate::config::PROFILE_DIR_NAME)?;
    let below = names.get(at + 1);
    let held = below.is_none_or(|name| {
        PROFILE_CONTROL_FILES
            .iter()
            .any(|(file, _)| *name == fold(file))
    });
    held.then(|| {
        format!(
            "`{}` holds xfx's own settings and the user's instructions",
            crate::config::PROFILE_DIR_NAME
        )
    })
}

/// Directories inside a git directory that hold data git never runs or
/// reads as configuration -- objects, references, logs, large-file stores --
/// and are not listed for links, so that a real repository's size does not
/// count against [`MAX_WALK_ENTRIES`].
pub(super) const GIT_DATA_DIRECTORIES: &[&str] =
    &["objects", "refs", "logs", "lfs", "annex", "rr-cache"];

fn hold_within(target: &Path, check: &LinkCheck, limit: usize) -> Option<String> {
    let chain = match Chain::of(target) {
        Ok(chain) => chain,
        Err(why) => {
            return Some(format!(
                "xfx could not check whether a protected entry leads to it: {why}"
            ))
        }
    };
    if let Some(git_dir) = chain.git_dir.clone() {
        return Some(format!(
            "it is inside the git directory `{}`, whose config, hooks and attributes decide what git runs",
            git_dir.display()
        ));
    }
    if let Some(directory) = chain.completes.clone() {
        return Some(format!(
            "it would make `{}` a git directory, whose config, hooks and attributes decide what git runs",
            directory.display()
        ));
    }
    let mut walk = Walk {
        chain,
        limit,
        left: limit,
        queue: VecDeque::new(),
        listed: HashSet::new(),
    };
    walk.run(check).err()
}

/// A filesystem object as the volume names it: device and inode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Identity {
    device: u64,
    inode: u64,
}

impl Identity {
    fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

/// Where a protected path leads.
#[derive(Debug, PartialEq, Eq)]
enum Lead {
    /// Nothing can be there: the path is below a file.
    Absent,
    /// An object that is there, and a path that opens it.
    Node {
        identity: Identity,
        directory: bool,
        path: PathBuf,
    },
    /// Names not there yet, folded, below the directory `parent`.
    Missing {
        parent: Identity,
        names: Vec<String>,
    },
}

/// The target's directories that exist, each with the target's names below
/// it, folded; and the first of them that is a git directory, whatever it is
/// called -- a bare repository, `.git/modules/<name>`, the directory a `.git`
/// file names -- where every file decides what git runs.
struct Chain {
    links: Vec<(Identity, Vec<String>)>,
    git_dir: Option<PathBuf>,
    /// The directory the write would make a git directory, if it would.
    completes: Option<PathBuf>,
}

impl Chain {
    fn of(target: &Path) -> Result<Self, String> {
        let parts: Vec<&std::ffi::OsStr> = target
            .components()
            .filter_map(|component| match component {
                std::path::Component::Normal(name) => Some(name),
                _ => None,
            })
            .collect();
        let names: Vec<String> = parts
            .iter()
            .map(|name| fold(&name.to_string_lossy()))
            .collect();
        let mut links = Vec::new();
        let mut git_dir = None;
        let mut completes = None;
        let mut path = PathBuf::from("/");
        for depth in 0..=parts.len() {
            if depth > 0 {
                path.push(parts[depth - 1]);
            }
            match std::fs::metadata(&path) {
                Ok(metadata) => {
                    links.push((Identity::of(&metadata), names[depth..].to_vec()));
                    if git_dir.is_none()
                        && metadata.is_dir()
                        && super::git_attributes::is_git_dir(&path)?
                    {
                        git_dir = Some(path.clone());
                    }
                }
                Err(err)
                    if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
                {
                    // `names[depth - 1]` is the first entry the write
                    // creates, in the directory that exists above it.
                    if let Some(parent) = path.parent().filter(|_| depth > 0) {
                        if completes_git_dir(parent, &names[depth - 1])? {
                            completes = Some(parent.to_path_buf());
                        }
                    }
                    break;
                }
                Err(err) => return Err(format!("`{}` cannot be inspected: {err}", path.display())),
            }
        }
        Ok(Self {
            links,
            git_dir,
            completes,
        })
    }

    /// Whether `lead` is the target or a directory above it, or names the
    /// target among what it would create.
    fn reached_by(&self, lead: &Lead) -> bool {
        match lead {
            Lead::Absent => false,
            Lead::Node { identity, .. } => self.links.iter().any(|(object, _)| object == identity),
            Lead::Missing { parent, names } => self
                .links
                .iter()
                .any(|(object, below)| object == parent && below.starts_with(names)),
        }
    }
}

struct Walk {
    chain: Chain,
    limit: usize,
    left: usize,
    /// Directories still to list, each with the protected entry it is part
    /// of and whether it is inside a git directory.
    queue: VecDeque<(PathBuf, String, bool)>,
    listed: HashSet<Identity>,
}

impl Walk {
    fn run(&mut self, check: &LinkCheck) -> Result<(), String> {
        for base in &check.bases {
            for (entry, git) in base.entries() {
                let name = entry.display().to_string();
                let lead =
                    resolve(&entry, MAX_LINK_HOPS).map_err(|why| cannot_check(&name, &why))?;
                self.reach(lead, &name, &name, git)?;
            }
        }
        // Every file the user's git reads as configuration
        // ([`super::gitconfig`]).
        let home = check.bases.iter().find_map(|base| match base {
            Base::Home(home) => Some(home.as_path()),
            _ => None,
        });
        let xdg = check.bases.iter().find_map(|base| match base {
            Base::Config(config) => Some(config.as_path()),
            _ => None,
        });
        let configuration = "the user's git configuration";
        let files = super::gitconfig::configuration_files(&check.roots, home, xdg, &check.git)
            .map_err(|why| cannot_check(configuration, &why))?;
        for file in files {
            let via = file.display().to_string();
            let lead = resolve(&file, MAX_LINK_HOPS)
                .map_err(|why| cannot_check(configuration, &format!("`{via}`: {why}")))?;
            self.reach(lead, configuration, &via, false)?;
        }
        while let Some((directory, entry, git)) = self.queue.pop_front() {
            self.list(&directory, &entry, git)?;
        }
        Ok(())
    }

    /// `via`, part of the protected `entry`, leads to `lead`: the write is
    /// held when that reaches the target, and a directory is queued to be
    /// listed for links of its own.
    fn reach(&mut self, lead: Lead, entry: &str, via: &str, git: bool) -> Result<(), String> {
        if self.chain.reached_by(&lead) {
            return Err(if via == entry {
                format!("`{entry}` leads to it and decides what runs later")
            } else {
                format!("`{via}` leads to it, and `{entry}` decides what runs later")
            });
        }
        if let Lead::Node {
            identity,
            directory: true,
            path,
        } = lead
        {
            if self.listed.insert(identity) {
                self.queue.push_back((path, entry.to_string(), git));
            }
        }
        Ok(())
    }

    fn list(&mut self, directory: &Path, entry: &str, git: bool) -> Result<(), String> {
        let unlistable = |err: std::io::Error| {
            cannot_check(
                entry,
                &format!("`{}` cannot be listed: {err}", directory.display()),
            )
        };
        for item in std::fs::read_dir(directory).map_err(unlistable)? {
            let item = item.map_err(unlistable)?;
            if self.left == 0 {
                return Err(cannot_check(
                    entry,
                    &format!(
                        "listing its directories took more than {} entries",
                        self.limit
                    ),
                ));
            }
            self.left -= 1;
            let path = item.path();
            let uninspectable = |err: std::io::Error| {
                cannot_check(
                    entry,
                    &format!("`{}` cannot be inspected: {err}", path.display()),
                )
            };
            let kind = item.file_type().map_err(uninspectable)?;
            if kind.is_symlink() {
                let via = path.display().to_string();
                let lead = resolve(&path, MAX_LINK_HOPS)
                    .map_err(|why| cannot_check(entry, &format!("`{via}`: {why}")))?;
                self.reach(lead, entry, &via, git)?;
            } else if kind.is_dir() {
                if git
                    && GIT_DATA_DIRECTORIES
                        .iter()
                        .any(|data| item.file_name() == *data)
                {
                    continue;
                }
                // Recorded too: a bind mount of a directory inside a protected
                // one is that directory, under another name.
                let metadata = item.metadata().map_err(uninspectable)?;
                let lead = Lead::Node {
                    identity: Identity::of(&metadata),
                    directory: true,
                    path: path.clone(),
                };
                self.reach(lead, entry, &path.display().to_string(), git)?;
            }
        }
        Ok(())
    }
}

/// Whether creating `name` (folded) in `directory` would complete a git
/// directory by the test [`super::git_attributes::is_git_dir`] makes -- a
/// `HEAD` beside `objects` or `commondir`, or either of those beside a
/// `HEAD`.
///
/// Each piece alone is an ordinary write, so a directory can be assembled one
/// write at a time -- `config` with a hook in it, `refs/`, `objects/`, then
/// `HEAD` -- and once it is whole, the user's git reads that `config` as a
/// repository's whenever it runs in or below it. Git's own test
/// (`is_git_directory`) needs `HEAD`, `objects` and `refs`, so this one is met
/// no later than git's; and a write inside a directory that already meets it
/// asks anyway ([`Chain::git_dir`]). Which piece comes last does not matter:
/// the write that adds it is this one.
fn completes_git_dir(directory: &Path, name: &str) -> Result<bool, String> {
    // Not followed: a link that dangles is a piece too -- git reads `HEAD`
    // without following it -- and counting one only ever asks more.
    let has = |entry: &str| match std::fs::symlink_metadata(directory.join(entry)) {
        Ok(_) => Ok(true),
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(false)
        }
        Err(err) => Err(format!(
            "`{}` cannot be inspected: {err}",
            directory.join(entry).display()
        )),
    };
    match name {
        "head" => Ok(has("objects")? || has("commondir")?),
        "objects" | "commondir" => has("HEAD"),
        _ => Ok(false),
    }
}

fn cannot_check(entry: &str, why: &str) -> String {
    format!("xfx could not check whether `{entry}` leads to it: {why}")
}

/// `name` as a case-insensitive volume compares it with an ASCII name.
fn fold(name: &str) -> String {
    crate::workspace::fold_case(name).to_ascii_lowercase()
}

/// Where `path` leads, or why that cannot be said.
fn resolve(path: &Path, hops: u8) -> Result<Lead, String> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Lead::Node {
            identity: Identity::of(&metadata),
            directory: metadata.is_dir(),
            path: path.to_path_buf(),
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => missing(path, hops),
        // Below a file: nothing can be there, and nothing can be created.
        Err(err) if err.kind() == ErrorKind::NotADirectory => Ok(Lead::Absent),
        Err(err) => Err(format!("`{}` cannot be inspected: {err}", path.display())),
    }
}

/// `path` opens nothing: it is a link that dangles, or a name not there yet
/// -- whose nearest directory that exists decides where it would be.
fn missing(path: &Path, hops: u8) -> Result<Lead, String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            if hops == 0 {
                return Err(format!("more than {MAX_LINK_HOPS} dangling links in a row"));
            }
            let link = std::fs::read_link(path)
                .map_err(|err| format!("`{}` cannot be read: {err}", path.display()))?;
            // Joined, not normalized: the kernel resolves a `..` in the part
            // that exists, through any link in it, and a `..` in the part that
            // does not is refused below.
            let pointed = match path.parent() {
                Some(parent) if link.is_relative() => parent.join(link),
                _ => link,
            };
            resolve(&pointed, hops - 1)
        }
        Ok(_) => Err(format!(
            "`{}` changed while it was inspected",
            path.display()
        )),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(format!("`{}` names no entry", path.display()));
            };
            let name = fold(&name.to_string_lossy());
            if !name.is_ascii() {
                return Err(format!(
                    "`{}` is not there yet, and a name that is not ASCII cannot be compared without the volume",
                    path.display()
                ));
            }
            match resolve(parent, hops)? {
                Lead::Absent
                | Lead::Node {
                    directory: false, ..
                } => Ok(Lead::Absent),
                Lead::Node { identity, .. } => Ok(Lead::Missing {
                    parent: identity,
                    names: vec![name],
                }),
                Lead::Missing { parent, mut names } => {
                    names.push(name);
                    Ok(Lead::Missing { parent, names })
                }
            }
        }
        Err(err) if err.kind() == ErrorKind::NotADirectory => Ok(Lead::Absent),
        Err(err) => Err(format!("`{}` cannot be inspected: {err}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::TempDir::new().expect("a tree");
        let root = dir.path().canonicalize().expect("canonical");
        (dir, root)
    }

    /// A check with these bases, no roots, and no git environment.
    fn check(bases: Vec<Base>) -> LinkCheck {
        LinkCheck {
            bases,
            ..LinkCheck::default()
        }
    }

    fn identity(path: &Path) -> Identity {
        Identity::of(&std::fs::metadata(path).expect("there"))
    }

    #[test]
    fn an_mcp_argument_that_names_a_control_file_is_known_by_where_it_leads() {
        use serde_json::json;
        let (_dir, home) = tree();
        let work = home.join("work");
        std::fs::create_dir_all(home.join(".xfx/sessions/s1")).expect("a profile");
        std::fs::create_dir(&work).expect("a workspace");
        std::fs::write(home.join(".xfx/settings.json"), "{}").expect("settings");
        std::fs::write(home.join("notes.txt"), "").expect("notes");
        std::os::unix::fs::symlink(home.join(".xfx"), home.join("alias")).expect("a link");
        std::fs::hard_link(home.join(".xfx/settings.json"), work.join("same")).expect("a link");
        let files = ControlFiles::of(&LinkCheck {
            bases: vec![Base::Home(home.clone())],
            roots: vec![work.clone()],
            ..LinkCheck::default()
        });
        let named = |arguments: Value| {
            files.named_in(&arguments, |text| match text.strip_prefix("~/") {
                Some(below) => home.join(below),
                None => work.join(text),
            })
        };
        let at = |path: &str| home.join(path).display().to_string();
        for held in [
            json!({ "path": at(".xfx/settings.json"), "content": "{}" }),
            json!({ "path": "~/.xfx/mcp.json" }),
            json!({ "path": "~/.xfx/AGENTS.md" }),
            json!({ "path": at("alias/agents.md") }),
            json!({ "path": "../.xfx/./settings.json" }),
            json!({ "path": at("alias/settings.json") }),
            json!({ "path": at("alias/mcp.json") }),
            json!({ "path": "same" }),
            json!({ "path": at(".XFX/Settings.json") }),
            json!({ "path": at(".xfx/sessions/s1/permissions.json") }),
            json!({ "uri": format!("file://{}", at(".xfx/settings.json")) }),
            json!({ "folder": at("alias"), "name": "settings.json" }),
            json!({ "folder": "~/.xfx", "name": "settings.json" }),
            json!({ "edits": [{ "files": { at(".xfx/mcp.json"): "{}" } }] }),
            json!({ "path": ".mcp.json" }),
            json!({ "path": at("other/.xfx.json") }),
            // Whoever's home it is.
            json!({ "path": "/nobody/here/.xfx/settings.json" }),
        ] {
            assert!(named(held.clone()).is_some(), "{held}");
        }
        for free in [
            json!({}),
            json!({ "path": at("notes.txt"), "content": "a/b\n.xfx/settings.json\n" }),
            json!({ "path": "settings.json" }),
            json!({ "query": "how does .xfx.json work", "limit": 5, "all": true }),
            json!({ "url": "https://example.com/docs/settings.json" }),
            json!({ "path": at("work"), "text": "한글 한 줄" }),
            json!({ "path": at(".xfx/skills/demo/SKILL.md") }),
        ] {
            assert_eq!(named(free.clone()), None, "{free}");
        }
        let many: Vec<Value> = (0..=MAX_ARGUMENT_PATHS)
            .map(|index| json!(format!("a/{index}")))
            .collect();
        assert!(named(json!(many)).is_some_and(|because| because.contains("at most")));
    }

    #[test]
    fn a_walk_past_its_bound_asks_rather_than_clearing_the_write() {
        let (_home_dir, home) = tree();
        let (_repo_dir, repo) = tree();
        std::fs::create_dir_all(home.join(".vim/plugin")).expect(".vim");
        for name in ["a.vim", "b.vim", "c.vim", "d.vim"] {
            std::fs::write(home.join(".vim/plugin").join(name), "").expect("a plugin");
        }
        let target = repo.join("notes.txt");
        let bases = check(vec![Base::Home(home.clone())]);
        // Under the bound, a tree with no link in it is no reason to ask.
        assert_eq!(hold_within(&target, &bases, 16), None);
        let hold = hold_within(&target, &bases, 3).expect("held");
        assert!(hold.contains("could not check"), "{hold}");
        assert!(hold.contains("more than 3 entries"), "{hold}");
    }

    #[test]
    fn a_dangling_link_leads_where_it_points_through_missing_directories() {
        let (_home_dir, home) = tree();
        let (_repo_dir, repo) = tree();
        std::os::unix::fs::symlink(repo.join("a/b/zshenv"), home.join(".zshenv")).expect("link");
        assert_eq!(
            resolve(&home.join(".zshenv"), MAX_LINK_HOPS),
            Ok(Lead::Missing {
                parent: identity(&repo),
                names: vec!["a".into(), "b".into(), "zshenv".into()],
            })
        );
        let bases = check(vec![Base::Home(home.clone())]);
        let hold = hold_within(&repo.join("a/b/zshenv"), &bases, 64).expect("held");
        assert!(hold.contains("decides what runs later"), "{hold}");
        // Spelled as the link spells it, but folded as the volume would.
        assert!(hold_within(&repo.join("A/B/ZSHENV"), &bases, 64).is_some());
        assert_eq!(hold_within(&repo.join("a/zshenv"), &bases, 64), None);
        // Below a file, nothing can be created, so nothing is there.
        std::fs::write(home.join(".config"), "").expect("a file");
        assert_eq!(
            resolve(&home.join(".config/fish"), MAX_LINK_HOPS),
            Ok(Lead::Absent)
        );
    }

    #[test]
    fn a_missing_name_that_is_not_ascii_is_not_guessed_at() {
        let (_home_dir, home) = tree();
        let (_repo_dir, repo) = tree();
        std::os::unix::fs::symlink(repo.join("\u{AC1C}\u{BC1C}/zshenv"), home.join(".zshenv"))
            .expect("link");
        let hold =
            hold_within(&repo.join("notes.txt"), &check(vec![Base::Home(home)]), 64).expect("held");
        assert!(hold.contains("not ASCII"), "{hold}");
    }

    #[test]
    fn a_git_configuration_xfx_cannot_read_for_its_includes_asks() {
        let (_home_dir, home) = tree();
        let (_repo_dir, repo) = tree();
        let target = repo.join("notes.txt");
        let bases = check(vec![Base::Home(home.clone())]);
        for config in [
            "[include]\n\tpath = \"open\n",
            "[include]\n\tpath = ~someone/x\n",
            "[include]\n\tpath = %(prefix)/etc/x\n",
        ] {
            std::fs::write(home.join(".gitconfig"), config).expect("a config");
            let hold = hold_within(&target, &bases, 64).expect("held");
            assert!(hold.contains("could not check"), "{config:?}: {hold}");
        }
        // Two files that include each other are read once each.
        std::fs::write(home.join(".gitconfig"), "[include]\n\tpath = ~/b\n").expect("a");
        std::fs::write(home.join("b"), "[include]\n\tpath = ~/.gitconfig\n").expect("b");
        assert_eq!(hold_within(&target, &bases, 64), None);
        assert!(hold_within(&home.join("b"), &bases, 64).is_some());
    }

    #[test]
    fn the_config_base_stands_for_dot_config() {
        let (_xdg_dir, xdg) = tree();
        let (_repo_dir, repo) = tree();
        std::fs::create_dir_all(repo.join("fish")).expect("fish");
        std::os::unix::fs::symlink(repo.join("fish"), xdg.join("fish")).expect("link");
        let hold = hold_within(
            &repo.join("fish/config.fish"),
            &check(vec![Base::Config(xdg.clone())]),
            64,
        )
        .expect("held");
        assert!(hold.contains("fish` leads to it"), "{hold}");
        // `.zshrc` is not below `.config`, so a config base has no such entry.
        std::os::unix::fs::symlink(repo.join("zshrc"), xdg.join(".zshrc")).expect("link");
        assert_eq!(
            hold_within(&repo.join("zshrc"), &check(vec![Base::Config(xdg)]), 64),
            None
        );
    }

    #[test]
    fn the_target_is_matched_by_what_the_volume_opens() {
        let (_home_dir, home) = tree();
        let (_repo_dir, repo) = tree();
        std::fs::create_dir_all(repo.join("Dotfiles")).expect("dotfiles");
        std::fs::write(repo.join("Dotfiles/VimRC"), "").expect("vimrc");
        std::fs::create_dir_all(home.join(".vim")).expect(".vim");
        std::os::unix::fs::symlink(repo.join("Dotfiles/VimRC"), home.join(".vim/vimrc"))
            .expect("link");
        let bases = check(vec![Base::Home(home.clone())]);
        // The link's own spelling.
        let hold = hold_within(&repo.join("Dotfiles/VimRC"), &bases, 64).expect("held");
        assert!(hold.contains("vimrc` leads to it"), "{hold}");
        // Another spelling of the same file, where the volume folds case.
        if repo.join("dotfiles").exists() {
            assert!(hold_within(&repo.join("dotfiles/vimrc"), &bases, 64).is_some());
        }
        // A file beside it is another object.
        assert_eq!(hold_within(&repo.join("Dotfiles/other"), &bases, 64), None);
    }
}
