//! Proofs, plans, and the one-use authorities that let one of them run.
//!
//! Every mutating tool call passes through the same five stages, and each stage
//! can only refuse or hand a *more specific* value to the next one:
//!
//! ```text
//! decode/validate -> prepare -> policy -> mint -> revalidate -> execute
//! ```
//!
//! **Prepare** is where an ambiguous request ("edit `notes.md`") becomes an
//! unambiguous fact: one canonical target, the identity and digest of exactly
//! the bytes that are there now, and exactly the bytes that would replace them.
//! Preparation writes nothing. That is the load-bearing property behind
//! "a decision cannot mutate its own target": by the time policy runs, the plan
//! is a value, and by the time execution runs, the plan is the only thing that
//! can be executed.
//!
//! **Mint** turns an allowed plan into an [`ExecutionAuthority`] carrying a
//! [`Nonce`] the session has never issued before. **Execution** consumes the
//! nonce first and revalidates second, so any outcome -- success, a stale
//! preimage, an I/O failure -- burns the authority. A retry has to go back
//! through policy rather than reusing an answer the user gave about a world that
//! has since changed
//! (`vercel-labs/fx@580a0c5d src/core/permissions/command_admission.zig:18-97`).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::tools::ToolLimits;
use crate::workspace::AccessScope;

use super::command::{classify, CommandEffect, DeniedEffect};

/// The most bytes a prepared command may contain
/// (`vercel-labs/fx@580a0c5d src/core/terminal/contracts.zig:8` is 64 KiB; xfx
/// uses upstream's *planning* bound instead, `command_effect.zig:5`).
const MAX_COMMAND_BYTES: usize = 8 * 1024;

// ---------------------------------------------------------------------------
// digests and identities
// ---------------------------------------------------------------------------

/// A SHA-256 digest of some bytes.
///
/// Content identity is what makes a preimage a proof. `st_mtime` is coarse on
/// some filesystems and forgeable on all of them, so it is corroborating
/// evidence rather than the check
/// (`vercel-labs/fx@580a0c5d src/core/workspace/read_tracker.zig:63-67`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// The digest of `bytes`.
    pub fn of(bytes: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        Self(hasher.finalize().into())
    }

    /// Lowercase hex, for a message a human reads.
    pub fn hex(&self) -> String {
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    /// The first 12 hex characters: enough to tell two files apart in a
    /// sentence, short enough to read.
    pub fn short(&self) -> String {
        self.hex()[..12].to_string()
    }

    fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContentHash({})", self.short())
    }
}

/// Who a filesystem object is, as opposed to what it is called.
///
/// A name can be re-pointed at a different object between two syscalls; a
/// device/inode pair cannot. Size and modification time are carried too, so a
/// mismatch can say *which* fact changed rather than only that something did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
    /// The permission bits, preserved across a replacement.
    pub mode: u32,
    pub size: u64,
    pub mtime_ns: i128,
}

impl FileIdentity {
    /// Reads the identity of whatever `metadata` describes.
    pub fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                device: metadata.dev(),
                inode: metadata.ino(),
                mode: metadata.mode() & 0o7777,
                size: metadata.size(),
                mtime_ns: i128::from(metadata.mtime()) * 1_000_000_000
                    + i128::from(metadata.mtime_nsec()),
            }
        }
        #[cfg(not(unix))]
        {
            // Without `st_dev`/`st_ino` the identity degrades to size and
            // modification time. That is weaker, and the platform note in
            // `mutate.rs` says so rather than implying parity.
            let mtime_ns = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|delta| delta.as_nanos() as i128)
                .unwrap_or(0);
            Self {
                device: 0,
                inode: 0,
                mode: 0o644,
                size: metadata.len(),
                mtime_ns,
            }
        }
    }

    /// Whether two identities name the same object with the same contents-shape.
    ///
    /// Deliberately strict: a same-inode file whose size or mtime moved is a
    /// file someone else wrote to, and the caller's preimage no longer describes
    /// it.
    pub fn matches(&self, other: &Self) -> bool {
        self == other
    }

    fn absorb(&self, hasher: &mut Sha256) {
        hasher.update(self.device.to_le_bytes());
        hasher.update(self.inode.to_le_bytes());
        hasher.update(self.mode.to_le_bytes());
        hasher.update(self.size.to_le_bytes());
        hasher.update(self.mtime_ns.to_le_bytes());
    }
}

// ---------------------------------------------------------------------------
// read proofs
// ---------------------------------------------------------------------------

/// What one successful `read_file` established about a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadRecord {
    pub identity: FileIdentity,
    /// The digest of the whole file on disk at read time.
    pub hash: ContentHash,
    /// Whether the *model* saw the whole file, as opposed to xfx having hashed
    /// it. A windowed or clipped read hashes the whole file but shows part of
    /// it, and only the second fact can authorize a rewrite.
    pub complete_view: bool,
    /// The file is not text `read_file` shows, so the model saw none of it: no
    /// read of it is ever complete. An edit can still rest on this one, because
    /// the text it replaces has to stand in the file exactly once.
    pub unshown: bool,
}

/// Which files this session has read, and what they looked like.
///
/// Session-scoped and in memory. Nothing here is persisted: a proof is about
/// this process's view of the filesystem, and a proof reloaded from disk would
/// be a claim rather than an observation
/// (`vercel-labs/fx@580a0c5d src/core/workspace/read_tracker.zig:24-60`).
#[derive(Debug, Default)]
pub struct ReadTracker {
    entries: HashMap<PathBuf, ReadRecord>,
}

impl ReadTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the latest read of `path`, replacing any earlier one.
    pub fn record(&mut self, path: impl Into<PathBuf>, record: ReadRecord) {
        self.entries.insert(path.into(), record);
    }

    /// What this session knows about `path`, if anything.
    pub fn proof(&self, path: &Path) -> Option<&ReadRecord> {
        self.entries.get(path)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

// ---------------------------------------------------------------------------
// nonces
// ---------------------------------------------------------------------------

/// A value issued at most once in this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Nonce(u64);

impl Nonce {
    /// The next unused value.
    ///
    /// Process-wide rather than session-wide so that an authority minted by one
    /// session can never be mistaken for a different session's authority with
    /// the same number; presenting it elsewhere is [`AuthorityError::Unknown`],
    /// not an accidental match.
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Why an authority could not be spent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorityError {
    /// This session never issued it.
    Unknown,
    /// It has already been spent, successfully or not.
    Consumed,
}

impl fmt::Display for AuthorityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => write!(f, "this session did not issue that authority"),
            Self::Consumed => write!(f, "that authority has already been used once"),
        }
    }
}

impl std::error::Error for AuthorityError {}

/// Which authorities a session has issued, and which are already spent.
#[derive(Debug, Default)]
pub struct AuthorityLedger {
    issued: HashSet<Nonce>,
    consumed: HashSet<Nonce>,
}

impl AuthorityLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a freshly minted authority and returns its nonce.
    fn issue(&mut self) -> Nonce {
        let nonce = Nonce::next();
        self.issued.insert(nonce);
        nonce
    }

    /// Spends `nonce`, or says why it cannot be spent.
    pub fn consume(&mut self, nonce: Nonce) -> Result<(), AuthorityError> {
        if !self.issued.contains(&nonce) {
            return Err(AuthorityError::Unknown);
        }
        if !self.consumed.insert(nonce) {
            return Err(AuthorityError::Consumed);
        }
        Ok(())
    }

    pub fn issued_count(&self) -> usize {
        self.issued.len()
    }

    pub fn consumed_count(&self) -> usize {
        self.consumed.len()
    }
}

// ---------------------------------------------------------------------------
// mutation plans
// ---------------------------------------------------------------------------

/// Which mutating tool produced a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationKind {
    Write,
    Edit,
    CreateFolder,
}

impl MutationKind {
    /// The advertised tool name, which is also the name a rule or grant uses.
    pub fn tool(self) -> &'static str {
        match self {
            Self::Write => "write_file",
            Self::Edit => "edit_file",
            Self::CreateFolder => "create_folder",
        }
    }
}

/// Which authorized root a target sits under.
///
/// **Both are written to alike.** An added root -- `ask --add-dir`, or one
/// `/workspace add` saved -- is a root the user put the session in, and
/// upstream admits a write contained in one exactly as it admits one in the
/// primary: containment is what makes a target "reversible", and a contained
/// target bypasses review in auto (`vercel-labs/fx@c1db9191
/// src/core/tooling/tool_admission.zig:665-679`; the e2e `write_trusted_added`
/// and "captured commands write through an active added root",
/// `tests/e2e/file-tool-paths.test.ts:912-951`, `:1170-1179`). What auto does
/// *not* write, in either, is [`MutationPlan::sensitive_auto_write_target`].
/// The distinction is kept because it is a fact about the plan a reader may
/// want, and because the fingerprint already commits to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetScope {
    PrimaryWorkspace,
    AdditionalRoot,
    /// In no root: a path full access alone opens
    /// ([`crate::workspace::Reach`]), which policy refuses in any other mode.
    Outside,
}

/// The component runs auto will not write without the user, wherever they sit:
/// upstream's thirteen first (`sensitiveAutoWriteTarget`, `vercel-labs/fx@c1db9191
/// src/core/tooling/tool_admission.zig:679-693`), in its order, so the first
/// match still names the most specific run; then the rest of the same kind,
/// which upstream's list misses.
///
/// Upstream's three `.git` runs -- `.git/hooks`, `.git/config`,
/// `.git/config.worktree` -- are one here, `.git`, at any depth, a file or a
/// directory: a run has to be consecutive, so they miss
/// `.git/modules/<name>/config`, `.git/modules/<name>/hooks/*`,
/// `.git/worktrees/<name>/config.worktree` and `.git/info/attributes`, and the
/// `.git` *file* of a submodule's work tree (`gitdir: ...`) names the
/// directory that submodule's git reads. No write inside `.git` is one auto
/// has a reason to make. A git directory by another name -- a bare
/// repository, the target of a `gitdir:` file -- has no component to match,
/// and is found by what is in it instead ([`super::links`]).
///
/// Each is a file that decides what runs later with the user's authority -- a
/// login shell's startup file, a launch agent, an SSH trust list, a git hook
/// or git's own configuration -- so a write there is not "reversible" in the
/// sense the rest of a root is: by the time anybody reverses it, it has run.
/// Upstream sends these to its classifier; xfx's auto has no reviewer to send
/// them to, so it asks the person, and refuses them with nobody to ask.
///
/// The additions, and what each one runs:
///
/// - the rest of the startup files of the shells upstream names: zsh reads
///   `.zshenv` for *every* zsh, `-c` included, and `.zprofile`, `.zlogin`,
///   `.zlogout` around a login (upstream's own shell snapshot names the first
///   three as zsh's user files, `src/core/terminal/shell_snapshot.zig:95`);
///   bash reads `.bash_login` when there is no `.bash_profile`, and
///   `.bash_logout` on the way out;
/// - all of `.config/fish`: fish sources every `conf.d/*.fish` and autoloads
///   `functions/`, not only `config.fish`;
/// - all of `.ssh`: sshd runs `rc` at every login, reads `environment` where
///   `PermitUserEnvironment` allows, and trusts `authorized_keys2` as well as
///   `authorized_keys` by default; `ssh` runs a `ProxyCommand` or a
///   `Match exec` from any file `config` includes;
/// - git's global configuration, `.gitconfig` and `.config/git`: the same
///   executable input `.git/config` is, and closer to hand -- a
///   `filter.<driver>.clean` there is a shell command that auto's own
///   `git diff` runs for every file a `.gitattributes` selects (auto's own
///   git selects none, [`GIT_CONFIG_OVERRIDES`]; the user's git does);
/// - `.config/systemd`: a user unit is Linux's launch agent;
/// - `.xfx`: xfx's profile home -- its permission mode, its rules and its
///   `mcp.json` -- when a root is at or inside it, so that the protected
///   component below a root ([`crate::workspace::PROTECTED_WRITE_DIRECTORY_NAMES`])
///   does not see it;
/// - `.mcp.json`: the commands a project's MCP servers start;
/// - the editors' and the multiplexer's startup files, each able to run a
///   command on the next start: vim's `.vimrc` and `.vim/` (`plugin/`,
///   `autoload/` load by themselves; `:!` runs a shell), neovim's
///   `.config/nvim/` (`init.lua` is Lua), emacs's `.emacs`, `.emacs.d/` and
///   `.config/emacs/` (`init.el` is Lisp, `shell-command` included), tmux's
///   `.tmux.conf` and `.config/tmux/` (`run-shell` at server start).
///   `Library/LaunchAgents` and `.config/autostart` are upstream's already;
/// - the command hooks other tools run on their next start, with no build or
///   action of the user's in between: the AWS CLI's `.aws/config`
///   (`credential_process`), kubectl's `.kube/config` (an `exec` credential
///   plugin), and Claude Code's `.claude/settings.json` and
///   `.claude/settings.local.json` (`hooks`). Not `.cargo/config.toml`: a
///   project's cargo configuration is project content, like its `build.rs`,
///   and runs only when the user builds -- auto never does.
pub(super) const SENSITIVE_AUTO_WRITE_SEQUENCES: &[&[&str]] = &[
    &[".git"],
    &[".ssh", "authorized_keys"],
    &[".ssh", "config"],
    &["Library", "LaunchAgents"],
    &["Library", "LaunchDaemons"],
    &[".config", "autostart"],
    &[".config", "fish", "config.fish"],
    &[".zshrc"],
    &[".bashrc"],
    &[".bash_profile"],
    &[".profile"],
    &[".zshenv"],
    &[".zprofile"],
    &[".zlogin"],
    &[".zlogout"],
    &[".bash_login"],
    &[".bash_logout"],
    &[".config", "fish"],
    &[".ssh"],
    &[".gitconfig"],
    &[".config", "git"],
    &[".config", "systemd"],
    &[".xfx"],
    &[".mcp.json"],
    &[".vimrc"],
    &[".vim"],
    &[".config", "nvim"],
    &[".emacs"],
    &[".emacs.d"],
    &[".config", "emacs"],
    &[".tmux.conf"],
    &[".config", "tmux"],
    &[".aws", "config"],
    &[".kube", "config"],
    &[".claude", "settings.json"],
    &[".claude", "settings.local.json"],
];

/// The first of [`SENSITIVE_AUTO_WRITE_SEQUENCES`] that appears in `path` as
/// consecutive components, joined with `/` for a sentence.
///
/// Upstream's scan (`pathContainsComponentSequence`, `tool_admission.zig:695-716`):
/// one pass over the components, a run restarted at the first element when a
/// component breaks it. **Folded** where upstream's is exact, as a
/// case-insensitive volume folds a name ([`crate::workspace::fold_case`]): there
/// `.ZSHRC` and `.zſhrc` are `.zshrc`, and the exact comparison would be a check
/// a path could spell its way around. It refuses more, never less.
///
/// `path` is the canonical target: the executor resolves it from a canonical
/// root without following a link and refuses `..`, so the components here are
/// the ones the write reaches.
fn sensitive_sequence(path: &Path) -> Option<String> {
    let components = folded_components(path);
    SENSITIVE_AUTO_WRITE_SEQUENCES
        .iter()
        .find(|expected| {
            let mut matched = 0;
            for component in &components {
                if component.eq_ignore_ascii_case(expected[matched]) {
                    matched += 1;
                    if matched == expected.len() {
                        return true;
                    }
                } else {
                    matched = usize::from(component.eq_ignore_ascii_case(expected[0]));
                }
            }
            false
        })
        .map(|expected| expected.join("/"))
}

/// `path`'s normal components, each folded ([`crate::workspace::fold_case`]).
fn folded_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(name) => {
                Some(crate::workspace::fold_case(&name.to_string_lossy()))
            }
            _ => None,
        })
        .collect()
}

/// What was at the target when the plan was prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preimage {
    /// Nothing was there, and nothing may be there at execution time either.
    Absent,
    Present {
        identity: FileIdentity,
        hash: ContentHash,
    },
}

impl Preimage {
    fn absorb(&self, hasher: &mut Sha256) {
        match self {
            Self::Absent => hasher.update([0u8]),
            Self::Present { identity, hash } => {
                hasher.update([1u8]);
                identity.absorb(hasher);
                hasher.update(hash.bytes());
            }
        }
    }
}

/// The largest excerpt or preview a prompt will show of one side of a change.
///
/// Long enough that a human can recognize what is being replaced, short enough
/// that a hostile model cannot use the approval prompt as a place to print a
/// screenful of text designed to be scrolled past.
pub const MAX_EXCERPT_BYTES: usize = 160;

/// What a change replaces, and with what, rendered for a human.
///
/// Only `edit_file` produces one: `write_file` replaces everything, so its
/// "before" is the whole previous file and the digest is the honest summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationExcerpt {
    pub before: String,
    pub after: String,
}

/// The largest one side of a screen-reviewed change may be, **after escaping**.
///
/// A question therefore carries at most twice this, and the number is a literal
/// rather than a function of the terminal: what it bounds is a payload on a
/// channel, and the channel is sized before anybody knows how tall the screen
/// is. Large enough that a real edit arrives whole -- upstream's own review
/// surface shows a file, not a sentence -- and small enough that a hostile model
/// cannot make one approval cost megabytes of queue.
pub const MAX_APPROVAL_DIFF_SIDE_BYTES: usize = 64 * 1024;

/// The mark a bounded rendering ends with when it had to stop early.
///
/// A rendering that stopped mid-word without saying so would read as the whole
/// of what xfx was about to do.
const CLIPPED: char = '\u{2026}';

/// A character named by its code point, the way source writes one: `\u{001B}`.
///
/// **The representation of a character that may not reach a terminal**, and it
/// is shared rather than invented per surface: the permission boundary spends
/// it on a control (`bounded_diff_side`, `bounded_excerpt`) and the review
/// screen spends it on a control *or* a bidirectional override
/// (`crate::tui::approval_screen`), and a reader who has learned to read one
/// has learned to read the other.
///
/// Three properties, and each is why it is this spelling rather than a symbol:
///
/// 1. **Injective.** One token per code point, so two characters a payload
///    could swap are never one string. A single replacement character for all
///    of them says "something was here" and hides *what*, which is the whole
///    question a review is asked.
/// 2. **Terminal-safe.** Every byte of it is printable ASCII, so what stands in
///    for a character a terminal would obey is itself nothing a terminal obeys.
/// 3. **Unambiguous next to the payload.** It begins with a backslash, and the
///    renderings that spend it escape a payload's own backslash, so text that
///    merely *spells* a code point is never read as one.
///
/// Four hex digits, upper case, because every scalar `char::is_control` admits
/// is at most `U+009F` -- and the width is fixed by the format rather than by
/// that fact, so a wider one would still be whole.
pub fn scalar_token(character: char) -> String {
    format!("\\u{{{:04X}}}", character as u32)
}

/// A byte that is not UTF-8, spelled as upstream's diff spells it
/// (`dupeValidUtf8`, `src/core/shared/text_utils.zig:611` at v0.0.21).
fn byte_token(byte: u8) -> String {
    format!("\\x{byte:02x}")
}

/// What one character of foreign text becomes when a prompt quotes it.
///
/// One answer for both bounded renderings, so the band's summary and the
/// screen's diff cannot escape by two different sets of rules. And it is a
/// *value* rather than a `push` because the cost has to be knowable **before**
/// it is spent: that is what lets [`bounded_diff_side`] cut between tokens
/// instead of at a byte index.
enum Escaped {
    /// A control character with a name, written the way source writes it.
    Token(&'static str),
    /// A control character with no name, written as its **code point**
    /// ([`scalar_token`]).
    Scalar(char),
    /// A byte that is no part of a character, as `\xNN`.
    Byte(u8),
    /// Everything else: the character itself.
    Char(char),
}

/// What a real line break becomes in a bounded rendering.
///
/// The one thing the two renderings disagree about, and they disagree because
/// their readers do. A rendering quoted **inside a sentence** cannot contain a
/// line break: the band's panel and the line shell's prompt both place it in
/// the middle of a row, and one arriving there would move the cursor in the
/// middle of a layout measured in cells. A rendering read by a surface that
/// **places rows** must keep it: a break is where a line ends, and a review
/// screen that lost them would show a file as one long run
/// (`super::super::tui::approval_screen`'s `safe_rows`, which splits on real
/// breaks before it escapes anything else and so never lets one reach a row).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Breaks {
    /// Named on the line, as `\n`.
    Named,
    /// Kept, as the break it is.
    Kept,
}

impl Escaped {
    fn of(character: char, breaks: Breaks) -> Self {
        match character {
            // **First, and it is what makes the rendering injective.** Every
            // other arm below spends a backslash, so a payload that already
            // contains one has to spend two -- otherwise a file whose lines
            // really end and a file that merely contains the two characters `\`
            // and `n` render as the same string, and a reviewer is shown a
            // change of every line in a file as a change of nothing.
            '\\' => Self::Token("\\\\"),
            '\n' if breaks == Breaks::Kept => Self::Char('\n'),
            '\n' => Self::Token("\\n"),
            // Named on both, because a CR is a cursor move rather than a line:
            // a reader is owed the fact that the file carries one, and a
            // surface that split on it would turn a CRLF into a blank row.
            '\r' => Self::Token("\\r"),
            '\t' => Self::Token("\\t"),
            // Everything else the terminal would act on rather than draw: `ESC`
            // and `BEL`, and the C1 range where a single scalar *is* a `CSI` or
            // an `OSC` on a terminal that decodes it.
            //
            // **Named by its code point, not blanked to one replacement
            // character.** One symbol for all sixty-two of them is the same
            // defect the escaped backslash above exists to prevent, one level
            // down: a file of `ESC` and a file of `BEL` are two different
            // files, and a review that showed them as one string would let a
            // model swap one for the other and have the screen call it a no-op.
            // A reader is owed *which* byte was there, not only that one was.
            other if other.is_control() => Self::Scalar(other),
            other => Self::Char(other),
        }
    }

    /// How many bytes this costs, asked before it is spent.
    ///
    /// Derived rather than remembered, including for [`Self::Scalar`], whose
    /// token is built to be measured: the bound is a promise about the bytes
    /// that leave, and a cost guessed here would be a bound measured against a
    /// number nothing produced.
    fn len(&self) -> usize {
        match self {
            Self::Token(token) => token.len(),
            Self::Scalar(character) => scalar_token(*character).len(),
            Self::Byte(byte) => byte_token(*byte).len(),
            Self::Char(character) => character.len_utf8(),
        }
    }

    fn push_onto(&self, out: &mut String) {
        match self {
            Self::Token(token) => out.push_str(token),
            Self::Scalar(character) => out.push_str(&scalar_token(*character)),
            Self::Byte(byte) => out.push_str(&byte_token(*byte)),
            Self::Char(character) => out.push(*character),
        }
    }
}

/// Renders `text` on one line, bounded, with the clipping made visible.
///
/// Newlines and other control characters are escaped rather than printed: an
/// approval prompt that a payload can reflow is an approval prompt a payload can
/// disguise. **One line** is the whole difference from [`bounded_diff_side`]:
/// this is quoted inside a sentence, by the band's panel and by the line
/// shell's prompt, and a break arriving in the middle of a row measured in
/// cells would move the cursor there.
///
/// It is injective for the same reason that one is: the backslash it spends on
/// a name is itself escaped, so a payload that already contains `\n` as two
/// characters is not quoted as though its lines ended.
pub fn bounded_excerpt(text: &str) -> String {
    let mut out = String::new();
    let mut clipped = false;
    for character in text.chars() {
        if out.len() >= MAX_EXCERPT_BYTES {
            clipped = true;
            break;
        }
        Escaped::of(character, Breaks::Named).push_onto(&mut out);
    }
    if clipped {
        out.push(CLIPPED);
    }
    out
}

/// One side of a change, escaped **and then** cut to
/// [`MAX_APPROVAL_DIFF_SIDE_BYTES`], with its line structure kept.
///
/// The order is the guarantee. Cutting the raw text first and escaping the
/// remainder would measure a bound against bytes that do not exist yet: a
/// payload of control characters costs **eight bytes each** on the way out
/// ([`scalar_token`]), so 64 KiB of input would leave here as half a megabyte
/// on a channel sized for 64 KiB.
///
/// # A line break is structure, and it is kept
///
/// This side is read by a surface that **places rows**
/// (`crate::tui::approval_screen`), and on that surface a line break is where a
/// line ends. Named as `\n` it would be a file shown as one long wrapped run,
/// which is the shape a reviewer cannot read a change out of; kept, the review
/// reads as the file does. It is safe to keep for the same reason it is worth
/// keeping: that surface splits on real breaks **before** it paints anything,
/// so one never reaches a row it did not end -- and the channel between here
/// and there preserves it deliberately (`crate::tui::bridge`'s `inert`, which
/// exempts `\n` and `\r` and nothing else). Every other control is still named
/// or replaced, so nothing here can command a terminal.
///
/// # And the rendering is injective
///
/// Two rules make it so, and each was a collision before it was a rule.
///
/// Every arm that names a character spends a **backslash**, so a payload that
/// already contains one has to spend two ([`Escaped::of`]). Without that, a file
/// whose lines really end and a file that merely contains the two characters
/// `\` and `n` render as the same string -- and the screen that exists to show
/// a change would show a hundred-line file being replaced by one line of
/// literal escapes as a change of nothing at all.
///
/// And a control with no name is written as its **code point** rather than as
/// one symbol standing in for all of them ([`scalar_token`]). Without that, a
/// file of `ESC` and a file of `BEL` -- or the two C1 scalars that *are* a
/// `CSI` and an `OSC` on a terminal that decodes eight-bit controls -- render
/// as the same string, and the same no-op is shown for a change that swapped
/// every byte in the file. Sixty-five scalars are in that domain and the test
/// walks all of them rather than the pairs somebody thought of.
///
/// Three properties follow from cutting between [`Escaped`] tokens rather than
/// at a byte index, and all three are user-visible:
///
/// 1. The cut is on a character boundary, so a four-byte scalar cannot be halved
///    -- which a `String` cannot even represent.
/// 2. It is on a *token* boundary, so `\t` -- or the escaped backslash itself --
///    cannot be halved either. Half of one is a lone backslash, which reads as
///    an escape of whatever follows it.
/// 3. The mark is paid for **inside** the bound rather than appended after it,
///    which is why the room for it is remembered as the loop goes: only the loop
///    knows where the boundaries were.
///
/// Text or a file's own bytes ([`byte_token`]).
pub fn bounded_diff_side(text: &(impl AsRef<[u8]> + ?Sized)) -> String {
    let mut out = String::new();
    // The longest prefix, at a token boundary, that still leaves room for the
    // mark.
    let mut with_room_to_mark = 0usize;
    let escaped = text.as_ref().utf8_chunks().flat_map(|chunk| {
        let text = chunk
            .valid()
            .chars()
            .map(|character| Escaped::of(character, Breaks::Kept));
        text.chain(chunk.invalid().iter().copied().map(Escaped::Byte))
    });
    for escaped in escaped {
        if out.len() + escaped.len() > MAX_APPROVAL_DIFF_SIDE_BYTES {
            out.truncate(with_room_to_mark);
            out.push(CLIPPED);
            return out;
        }
        escaped.push_onto(&mut out);
        if out.len() + CLIPPED.len_utf8() <= MAX_APPROVAL_DIFF_SIDE_BYTES {
            with_room_to_mark = out.len();
        }
    }
    out
}

/// What a prompt says about bytes it cannot show as text.
///
/// **A fact, not a rendering.** Bytes that are not UTF-8 have no text form, and
/// the two ways of pretending otherwise are both worse than saying so: dropping
/// them shows a file shorter than it is, and replacing each of them shows a
/// file whose contents are question marks. Either would put a reviewer in front
/// of a "before" that is not what is there.
///
/// One sentence for every surface that needs it -- the band's one-line preview
/// of the bytes a write would put down ([`MutationPlan::preview`]) and the
/// review screen's "before" for the file it would replace -- so a reader who
/// has learned what it means has learned it once.
pub fn non_text_summary(len: usize) -> String {
    format!("<{len} bytes of non-UTF-8 data>")
}

/// What a change replaces and with what, bounded for review on a screen.
///
/// Beside [`MutationExcerpt`] rather than in place of it, because they answer
/// two different questions. The excerpt is a sentence's worth of each side, and
/// it is what the one-line summary quotes (the line shell's prompt); this is the
/// part of the file the change touches -- for both an edit and a write, the
/// changed lines and up to [`APPROVAL_DIFF_CONTEXT_LINES`] unchanged ones either
/// side, and where they sit in the file ([`Self::around_change`]) -- up to
/// [`MAX_APPROVAL_DIFF_SIDE_BYTES`] a side, and it exists because the risk of an
/// edit lives in bytes the sentence had to leave out.
///
/// Both fields are already escaped and already bounded: the payload is made
/// inert at the permission boundary, where the change is known, rather than at
/// whichever surface happens to render it. A second surface added later
/// inherits the property by using this type.
///
/// **Inert is not the same as flat.** Real line breaks survive in both fields,
/// because they are the change's own structure and the surface that renders
/// this places rows; every other control is named or replaced, and the
/// rendering is injective, so two payloads that differ never arrive here as one
/// ([`bounded_diff_side`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalDiff {
    pub before: String,
    pub after: String,
    /// The file's line number, one-based, of the first line of both sides.
    pub first_line: usize,
    /// How many unchanged lines of the file follow the last line of both sides.
    pub lines_below: usize,
}

/// How many unchanged lines a review carries on either side of a change
/// (`vercel-labs/fx@c1db919 src/core/output/diff.zig:497`,
/// `review_context_lines`).
pub const APPROVAL_DIFF_CONTEXT_LINES: usize = 5;

impl ApprovalDiff {
    /// The two sides whole, each escaped and bounded, starting at the file's
    /// first line.
    pub fn of(before: &str, after: &str) -> Self {
        Self {
            before: bounded_diff_side(before),
            after: bounded_diff_side(after),
            first_line: 1,
            lines_below: 0,
        }
    }

    /// The part of a file a change touches: the lines that differ, up to
    /// [`APPROVAL_DIFF_CONTEXT_LINES`] unchanged ones either side, and where
    /// that window sits in the file.
    ///
    /// **A window rather than the file**, and the bound is why. A review numbers
    /// its lines, so it needs the text around a change and not only the change;
    /// but a side is cut at [`MAX_APPROVAL_DIFF_SIDE_BYTES`], and a file bigger
    /// than that cut at its end would put the change -- anywhere past the first
    /// 64 KiB -- out of the review altogether, and make the two cut ends read as
    /// a change that is not being made. The lines the window leaves out are
    /// unchanged by construction and counted ([`Self::first_line`],
    /// [`Self::lines_below`]), so a review can say how many there are.
    ///
    /// The changed region is the span between the longest common run of lines
    /// at the start and at the end, which is exactly the change for an edit --
    /// it replaces the one place its `old_string` matched -- and the smallest
    /// span holding every change for a write.
    pub fn around_change<Text: AsRef<[u8]> + ?Sized>(before: &Text, after: &Text) -> Self {
        let lines = |byte: &u8| *byte == b'\n';
        let old: Vec<&[u8]> = before.as_ref().split_inclusive(lines).collect();
        let new: Vec<&[u8]> = after.as_ref().split_inclusive(lines).collect();
        let prefix = old
            .iter()
            .zip(&new)
            .take_while(|(was, is)| was == is)
            .count();
        let room = old.len().min(new.len()) - prefix;
        let suffix = old
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take(room)
            .take_while(|(was, is)| was == is)
            .count();
        let start = prefix.saturating_sub(APPROVAL_DIFF_CONTEXT_LINES);
        let kept = suffix.min(APPROVAL_DIFF_CONTEXT_LINES);
        Self {
            before: bounded_diff_side(&old[start..old.len() - suffix + kept].concat()),
            after: bounded_diff_side(&new[start..new.len() - suffix + kept].concat()),
            first_line: start + 1,
            lines_below: suffix - kept,
        }
    }
}

/// One exact filesystem change, decided and not yet made.
///
/// Every field is fixed at preparation time and none is public: a caller cannot
/// retarget a plan after policy has judged it, because there is no way to write
/// to one.
#[derive(Debug)]
pub struct MutationPlan {
    kind: MutationKind,
    target: PathBuf,
    display: String,
    scope: TargetScope,
    preimage: Preimage,
    /// The exact bytes that will replace the preimage. Empty for a directory.
    after: Vec<u8>,
    /// What an approval prompt shows. Derived from data the fingerprint already
    /// covers, so it is deliberately not part of the fingerprint itself.
    excerpt: Option<MutationExcerpt>,
    /// The same, for a review that has a screen rather than two rows. Held
    /// beside the excerpt rather than replacing it: the band still asks its
    /// one-line question whichever surface reviews the change.
    diff: Option<ApprovalDiff>,
    /// What a configured rule is matched against, in upstream's order: the
    /// target, its parent, then every other directory this change creates,
    /// deepest first (`assembleFileTargetDrafts`, `permissions.zig:738-801`),
    /// each canonical and workspace-relative ([`super::rules::rule_path`]).
    ///
    /// Set by the executor that resolved the path, because only it knows which
    /// directories exist and how the filesystem spells them. Not part of the
    /// fingerprint: it is a reading of the same target, for policy.
    rule_targets: Option<Vec<Vec<u8>>>,
    /// What a saved-session rule's key binds besides the plan's own fields:
    /// the call's typed input and the identity of the directory the change is
    /// made in ([`super::policy::ProposedAction::state_key`]). Set by the
    /// executor; a plan without it matches no saved rule.
    state_binding: Option<Vec<u8>>,
    /// The directories a protected entry is looked for below when auto asks
    /// whether a link leads here -- the home directory and every root
    /// ([`super::links`]). Set by the executor, which knows them; not part of
    /// the fingerprint, as it is a reading of the same target, for policy.
    link_check: Option<super::LinkCheck>,
    /// Why the change is the person's to allow in every mode, when the target
    /// is, or leads to, one of xfx's control files ([`super::links::ControlFiles`]).
    /// Set by the executor, which looked; for policy, like the fields above.
    control_file: Option<String>,
    fingerprint: ContentHash,
}

impl MutationPlan {
    /// Builds a plan. Only the mutation executors call this, and only after the
    /// target has been resolved and its preimage read.
    pub fn new(
        kind: MutationKind,
        target: PathBuf,
        display: String,
        scope: TargetScope,
        preimage: Preimage,
        after: Vec<u8>,
    ) -> Self {
        let mut hasher = Sha256::new();
        hasher.update([match kind {
            MutationKind::Write => 1u8,
            MutationKind::Edit => 2,
            MutationKind::CreateFolder => 3,
        }]);
        hasher.update(target.as_os_str().as_encoded_bytes());
        hasher.update([match scope {
            TargetScope::PrimaryWorkspace => 1u8,
            TargetScope::AdditionalRoot => 2,
            TargetScope::Outside => 3,
        }]);
        preimage.absorb(&mut hasher);
        hasher.update((after.len() as u64).to_le_bytes());
        hasher.update(&after);
        let fingerprint = ContentHash(hasher.finalize().into());
        Self {
            kind,
            target,
            display,
            scope,
            preimage,
            after,
            excerpt: None,
            diff: None,
            rule_targets: None,
            state_binding: None,
            link_check: None,
            control_file: None,
            fingerprint,
        }
    }

    /// The same plan, checked for protected links below `bases`
    /// ([`Self::sensitive_auto_write_target`]), and for being one of xfx's
    /// own control files ([`Self::control_file`]).
    pub fn with_link_check(mut self, check: super::LinkCheck) -> Self {
        self.control_file = super::links::ControlFiles::of(&check).holding(&self.target);
        self.link_check = Some(check);
        self
    }

    /// Why only the person may allow this change, in every mode, as a clause:
    /// the target holds xfx's permissions, approvals or MCP servers.
    pub fn control_file(&self) -> Option<&str> {
        self.control_file.as_deref()
    }

    /// The same plan, bound to `binding` for a saved-session rule's key
    /// ([`Self::state_binding`]).
    pub fn with_state_binding(mut self, binding: Vec<u8>) -> Self {
        self.state_binding = Some(binding);
        self
    }

    /// The call's typed input and its directory's identity, as the executor
    /// bound them, or `None`.
    pub fn state_binding(&self) -> Option<&[u8]> {
        self.state_binding.as_deref()
    }

    /// The same plan, judged by rules against `targets`
    /// ([`Self::rule_targets`]).
    pub fn with_rule_targets(mut self, targets: Vec<Vec<u8>>) -> Self {
        self.rule_targets = Some(targets);
        self
    }

    /// Every path a configured rule is matched against for this change, as
    /// the executor resolved them -- or `None` for a plan built without them,
    /// which policy refuses to judge against a table rather than guess at
    /// from the display name: a spelling is not a file.
    pub fn rule_targets(&self) -> Option<&[Vec<u8>]> {
        self.rule_targets.as_deref()
    }

    /// The same plan, carrying the before/after a prompt will show.
    pub fn with_excerpt(mut self, excerpt: MutationExcerpt) -> Self {
        self.excerpt = Some(excerpt);
        self
    }

    /// The same plan, carrying the bounded diff a screen review would show.
    ///
    /// Not part of the fingerprint, for the reason the excerpt is not: it is a
    /// *rendering* of bytes the fingerprint already covers, and a plan whose
    /// identity moved when somebody changed how it is displayed would be a plan
    /// an authority could no longer be matched to.
    pub fn with_diff(mut self, diff: ApprovalDiff) -> Self {
        self.diff = Some(diff);
        self
    }

    /// What this change replaces and with what, when the tool could say.
    pub fn excerpt(&self) -> Option<&MutationExcerpt> {
        self.excerpt.as_ref()
    }

    /// The whole of both sides, bounded, when the tool could say.
    ///
    /// The two content mutations both can: an edit's pair is the strings the
    /// model sent, and a write's is the file it is replacing and the text
    /// replacing it -- which the executor has read, and holds a complete read
    /// proof for, before it plans anything. `create_folder` changes no content
    /// at all and is the one mutation with no pair a diff surface could show.
    pub fn diff(&self) -> Option<&ApprovalDiff> {
        self.diff.as_ref()
    }

    /// A bounded, escaped preview of the bytes that will be written.
    pub fn preview(&self) -> String {
        match std::str::from_utf8(&self.after) {
            Ok(text) => bounded_excerpt(text),
            Err(_) => non_text_summary(self.after.len()),
        }
    }

    /// The digest of the bytes that will be written.
    pub fn after_hash(&self) -> ContentHash {
        ContentHash::of(&self.after)
    }

    pub fn kind(&self) -> MutationKind {
        self.kind
    }

    /// The exact path that will change.
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// How the target is named to the model and the user.
    pub fn display(&self) -> &str {
        &self.display
    }

    pub fn scope(&self) -> TargetScope {
        self.scope
    }

    /// Why auto does not change this target on its own, as a clause that
    /// finishes "because", or `None` for an ordinary file: the components that
    /// make it a file deciding what runs later -- `.zshrc`, `.git` --
    /// or a protected entry that leads to it through a link, or the entry xfx
    /// could not check for one ([`super::links`]). Judged on the canonical
    /// target, in whichever root it is ([`TargetScope`]).
    ///
    /// **Reads the filesystem** for the links, so only auto asks it, at the
    /// moment it would admit the write.
    pub fn sensitive_auto_write_target(&self) -> Option<String> {
        if let Some(sequence) = sensitive_sequence(&self.target) {
            return Some(format!("`{sequence}` decides what runs later"));
        }
        let check = self.link_check.as_ref()?;
        super::links::link_hold(&self.target, check)
    }

    pub fn preimage(&self) -> &Preimage {
        &self.preimage
    }

    /// The bytes staged for the target.
    pub fn staged_bytes(&self) -> &[u8] {
        &self.after
    }

    /// A digest over the whole plan: target, scope, preimage, and staged bytes.
    pub fn fingerprint(&self) -> ContentHash {
        self.fingerprint
    }

    /// Whether the plan would leave the file exactly as it found it.
    pub fn is_noop(&self) -> bool {
        match &self.preimage {
            Preimage::Absent => false,
            Preimage::Present { hash, .. } => *hash == ContentHash::of(&self.after),
        }
    }
}

/// A [`MutationPlan`] that has been authorized exactly once.
#[derive(Debug)]
pub struct PreparedMutation {
    plan: MutationPlan,
    nonce: Nonce,
    source: AllowSourceTag,
}

impl PreparedMutation {
    pub fn plan(&self) -> &MutationPlan {
        &self.plan
    }

    pub fn nonce(&self) -> Nonce {
        self.nonce
    }
}

// ---------------------------------------------------------------------------
// command plans
// ---------------------------------------------------------------------------

/// How an admitted command reaches the operating system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandRoute {
    /// An exact argument vector, executed with no shell at all. Nothing in the
    /// command text can be re-interpreted, because nothing re-reads it.
    Direct { argv: Vec<String> },
    /// The one shell every other command runs in ([`platform_shell`]), its
    /// `options`, `-c`, and the exact command text. Only reachable after a
    /// human approval or an explicit rule.
    Shell {
        program: PathBuf,
        options: &'static [&'static str],
    },
}

/// One exact command, decided and not yet run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPlan {
    command: String,
    cwd: PathBuf,
    display_cwd: String,
    environment: Vec<(String, String)>,
    effect: CommandEffect,
    route: CommandRoute,
    fingerprint: ContentHash,
}

impl CommandPlan {
    /// Resolves and classifies one command without running anything.
    ///
    /// `cwd` is resolved against the scope, so a command cannot run outside the
    /// roots the user authorized even before its own text is considered.
    pub fn prepare(
        command: &str,
        scope: &AccessScope,
        cwd: Option<&str>,
        limits: &ToolLimits,
    ) -> Result<Self, String> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err("terminal exec requires a non-empty `command`".to_string());
        }
        if trimmed.len() > MAX_COMMAND_BYTES {
            return Err(format!(
                "terminal exec refuses a command of {} bytes; the bound is {MAX_COMMAND_BYTES}",
                trimmed.len()
            ));
        }

        let resolved_cwd = match cwd {
            None => scope.primary().to_path_buf(),
            Some(requested) => {
                let resolved = scope
                    .resolve_existing(requested)
                    .map_err(|err| format!("terminal exec cannot use that cwd: {err}"))?;
                if !resolved.absolute().is_dir() {
                    return Err(format!(
                        "terminal exec cwd `{requested}` is not a directory"
                    ));
                }
                resolved.absolute().to_path_buf()
            }
        };
        let display_cwd = scope.display_path(&resolved_cwd);

        // The text classifier already refused absolute operands and `..`
        // components. What it could not know is where a *relative* name
        // actually points: `notes.md` may be a symbolic link out of the
        // workspace, and a direct `cat` would follow it. That question needs
        // the scope, so it is answered here.
        let effect = match classify(trimmed) {
            CommandEffect::DirectReadOnly { argv } => {
                match escaping_operand(&argv, scope, &resolved_cwd) {
                    None => CommandEffect::DirectReadOnly { argv },
                    Some(_) => CommandEffect::Denied(DeniedEffect::OperandOutsideWorkspace),
                }
            }
            denied => denied,
        };
        // The one attribute source the hardened argv cannot switch off
        // ([`super::git_attributes`]), and the hooks no option does
        // ([`super::gitconfig::configured_hooks`]): either makes auto ask.
        let effect = match effect {
            CommandEffect::DirectReadOnly { argv }
                if argv.first().map(String::as_str) == Some("git") =>
            {
                if super::git_attributes::driver_hold(&resolved_cwd, &git_environment()).is_some() {
                    CommandEffect::Denied(DeniedEffect::RepositoryAttributes)
                } else if super::gitconfig::configured_hooks(&resolved_cwd, &git_environment())
                    .unwrap_or(true)
                {
                    CommandEffect::Denied(DeniedEffect::ConfiguredHooks)
                } else {
                    CommandEffect::DirectReadOnly { argv }
                }
            }
            other => other,
        };
        let route = match &effect {
            CommandEffect::DirectReadOnly { argv } => CommandRoute::Direct {
                argv: hardened(argv),
            },
            CommandEffect::Denied(_) => platform_shell(),
        };

        let environment = match &route {
            CommandRoute::Direct { argv } if argv.first().map(String::as_str) == Some("git") => {
                git_environment()
            }
            _ => minimal_environment(),
        };
        // In a unit test with no home of its own, a git the command runs reads
        // no global configuration (`crate::test_env`); a build is unchanged.
        #[cfg(test)]
        let environment = crate::test_env::without_a_global_git_configuration(environment);
        let mut hasher = Sha256::new();
        hasher.update(trimmed.as_bytes());
        hasher.update([0u8]);
        hasher.update(resolved_cwd.as_os_str().as_encoded_bytes());
        hasher.update([0u8]);
        for (name, value) in &environment {
            hasher.update(name.as_bytes());
            hasher.update(*b"=");
            hasher.update(value.as_bytes());
            hasher.update([0u8]);
        }
        match &route {
            CommandRoute::Direct { argv } => {
                hasher.update([1u8]);
                for word in argv {
                    hasher.update(word.as_bytes());
                    hasher.update([0u8]);
                }
            }
            CommandRoute::Shell { program, options } => {
                hasher.update([2u8]);
                hasher.update(program.as_os_str().as_encoded_bytes());
                hasher.update([0u8]);
                for option in *options {
                    hasher.update(option.as_bytes());
                    hasher.update([0u8]);
                }
            }
        }
        let fingerprint = ContentHash(hasher.finalize().into());

        // `limits` bounds output and wall clock at execution time; nothing about
        // the plan depends on it, so it is read there rather than copied here.
        let _ = limits;

        Ok(Self {
            command: trimmed.to_string(),
            cwd: resolved_cwd,
            display_cwd,
            environment,
            effect,
            route,
            fingerprint,
        })
    }

    /// The command exactly as the model wrote it, trimmed.
    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn display_cwd(&self) -> &str {
        &self.display_cwd
    }

    /// The environment the child will see. Nothing is inherited, and what
    /// starts it adds one name, `COLORFGBG`, when the terminal said whether it
    /// is light ([`crate::process`]).
    pub fn environment(&self) -> &[(String, String)] {
        &self.environment
    }

    pub fn effect(&self) -> &CommandEffect {
        &self.effect
    }

    pub fn route(&self) -> &CommandRoute {
        &self.route
    }

    /// The shell the command runs in, or `None` for one that runs in none.
    pub fn shell(&self) -> Option<std::borrow::Cow<'_, str>> {
        match &self.route {
            CommandRoute::Direct { .. } => None,
            CommandRoute::Shell { program, .. } => Some(program.to_string_lossy()),
        }
    }

    /// That shell and the options it is started with: what an approval of this
    /// plan is kept under, beside the command and its directory
    /// ([`super::ProposedAction::target`]).
    pub(crate) fn shell_line(&self) -> Option<String> {
        match &self.route {
            CommandRoute::Direct { .. } => None,
            CommandRoute::Shell { options, .. } => {
                let mut words = vec![self.shell()?.into_owned()];
                words.extend(options.iter().map(|option| option.to_string()));
                Some(words.join(" "))
            }
        }
    }

    /// A digest over the command text, the working directory, the environment,
    /// and the route. Any change to any of them is a different plan.
    pub fn fingerprint(&self) -> ContentHash {
        self.fingerprint
    }
}

/// A [`CommandPlan`] that has been authorized exactly once.
#[derive(Debug)]
pub struct PreparedCommand {
    plan: CommandPlan,
    nonce: Nonce,
    source: AllowSourceTag,
}

impl PreparedCommand {
    pub fn plan(&self) -> &CommandPlan {
        &self.plan
    }

    pub fn nonce(&self) -> Nonce {
        self.nonce
    }
}

/// Overrides prepended to an admitted `git`, before its subcommand.
///
/// Each switches off a command git would otherwise run from configuration --
/// and git's configuration is not only the files the protected list names: a
/// `[include] path = ~/.gitconfig.local` in the user's own `~/.gitconfig`
/// makes any file auto can write part of it.
///
/// - `core.fsmonitor` names a command git runs through a shell on `status` and
///   on anything else that refreshes the index. `false` disables both the
///   built-in monitor and the hook form.
/// - `--attr-source=<the empty tree>` reads `.gitattributes` from a tree with
///   none in it rather than from the work tree, and `core.attributesFile`
///   pointed at `/dev/null` drops the global attributes file: with no
///   attribute, no `filter`, `diff` or `merge` driver is selected, so a
///   `filter.<driver>.clean` configured anywhere is never run -- and `git diff`
///   and `git status` run one on any work-tree file an attribute selects.
///   The system attributes file is dropped by `GIT_ATTR_NOSYSTEM` in the
///   plan's environment. `$GIT_DIR/info/attributes` is still read, and no
///   option skips it: a repository whose file selects a driver is not run in
///   auto at all ([`super::git_attributes`]).
/// - `log.showSignature` makes `log` and `show` run `gpg.program` on every
///   signed commit.
/// - `diff.submodule=short` names a submodule's commits and does not run
///   `git diff` in it, which would run the `diff.external` configured there
///   whatever [`GIT_DIFF_SAFETY`] says here.
/// - `core.hooksPath=/dev/null` leaves no hook file to run: `git diff` and
///   `git describe --dirty` write the index even with optional locks off, and
///   a `post-index-change` hook in `.git/hooks` runs on that write (measured
///   on git 2.54). A hook defined in configuration (`hook.<name>.command`,
///   git-hook(1)) is not switched off by it; a plan whose git would read one
///   is not admitted at all (`DeniedEffect::ConfiguredHooks`).
///
/// `-c` outranks every configuration file, include or not, for every key but
/// one family: `trace2.*` is read from the system and global files only and
/// is not honoured from `-c`, and its targets are paths git appends to. The
/// plan's environment sets `GIT_TRACE2`, `GIT_TRACE2_PERF` and
/// `GIT_TRACE2_EVENT` to `0`, which outrank that configuration
/// ([`minimal_environment`]).
///
/// # Git older than 2.40
///
/// It does not know `--attr-source`: it refuses the option with its usage
/// error (129) and runs nothing. So on such a git every command the grammar
/// recognizes fails, in every mode, because the argv is the same in each.
/// That is deliberate and fails closed -- the other way to fail would be to
/// run it without the option. A command the grammar does not recognize still
/// runs, unhardened, through the reviewed shell after an approval. A SHA-256
/// repository has no object by the empty tree's SHA-1 name, and git refuses
/// that the same way.
const GIT_CONFIG_OVERRIDES: &[&str] = &[
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.attributesFile=/dev/null",
    "-c",
    "log.showSignature=false",
    "-c",
    "diff.submodule=short",
    "-c",
    "core.hooksPath=/dev/null",
    "--attr-source=4b825dc642cb6eb9a060e54bf8d69288fbee4904",
];

/// Options inserted directly after a `git` subcommand that accepts them.
///
/// `--no-ext-diff` disables `diff.external`; `--no-textconv` disables the
/// `diff.<driver>.textconv` a `.gitattributes` entry can select. Both are
/// commands run through a shell, and both are configured *inside the
/// repository*, which is exactly the kind of pre-existing state a read-only
/// route must not execute.
const GIT_DIFF_SAFETY: &[&str] = &["--no-ext-diff", "--no-textconv"];

/// The `git` subcommands that accept [`GIT_DIFF_SAFETY`].
const GIT_DIFF_SUBCOMMANDS: &[&str] = &["diff", "log", "show"];

/// The argv a direct plan really executes.
///
/// Only `git` is rewritten, and only by adding options that *remove* behaviour.
/// The command text the model wrote is untouched -- it is what a rule or a grant
/// is keyed on, and what the user is shown -- so this changes what runs, not
/// what was agreed.
///
/// A `filter.<driver>.clean` is selected by an attribute and configured
/// anywhere git reads configuration, includes included; with no attribute
/// read ([`GIT_CONFIG_OVERRIDES`]) none is selected, so none runs.
fn hardened(argv: &[String]) -> Vec<String> {
    if argv.first().map(String::as_str) != Some("git") {
        return argv.to_vec();
    }
    let mut out: Vec<String> = Vec::with_capacity(argv.len() + 4);
    out.push(argv[0].clone());
    out.extend(GIT_CONFIG_OVERRIDES.iter().map(|word| word.to_string()));
    if let Some(subcommand) = argv.get(1) {
        out.push(subcommand.clone());
        if GIT_DIFF_SUBCOMMANDS.contains(&subcommand.as_str()) {
            out.extend(GIT_DIFF_SAFETY.iter().map(|word| word.to_string()));
        }
        out.extend(argv[2..].iter().cloned());
    }
    out
}

/// The first word of `argv` that exists and resolves outside the scope.
///
/// Only *existing* names are resolved. A word that names nothing -- a grep
/// pattern, a git revision, an argument to a test harness -- cannot be a path
/// out of the workspace, and refusing it would make the grammar useless. A word
/// that does exist is resolved with the same canonicalization the read tools
/// use, so an in-workspace symbolic link is followed and accepted while one that
/// escapes is refused.
///
/// # Why every word, including the ones that look like flags
///
/// An earlier version skipped anything starting with `-`, on the theory that the
/// grammar had already vetted the flags. It had not vetted these:
///
/// - `cat -- -escape.txt`. Past `--` there are no flags, only operands, and
///   `-escape.txt` is a perfectly legal filename.
/// - `cat '-escape.txt'`. A quoted word takes the operand branch of the grammar,
///   and quoting is not visible here -- by the time an argv exists, `'-x'` and
///   `-x` are the same string.
///
/// Tracking the `--` separator would close the first and not the second. So
/// every word after the executable is resolved. The cost is that a *flag* which
/// happens to name an existing escaping symlink refuses the command; that is
/// both vanishingly rare and the safe direction to be wrong in.
///
/// Residual: this is [`AccessScope::resolve_existing`], so it carries that
/// function's documented TOCTOU limit. A command is not a mutation -- it does
/// not hold a descriptor across a decision -- and closing this would mean
/// resolving operands the child will resolve again for itself anyway.
fn escaping_operand(argv: &[String], scope: &AccessScope, cwd: &Path) -> Option<String> {
    for word in argv.iter().skip(1) {
        if word.is_empty() {
            continue;
        }
        // Resolved against the command's own working directory, which is what
        // the child will do, rather than against the workspace root.
        let candidate = cwd.join(word);
        match scope.resolve_existing(&candidate.to_string_lossy()) {
            Ok(_) => {}
            Err(crate::workspace::PathError::OutsideScope { .. }) => return Some(word.clone()),
            // Anything else -- absent, unreadable, blank -- is not evidence of
            // an escape, and the child will produce its own error for it.
            Err(_) => {}
        }
    }
    None
}

/// The complete environment a command runs with.
///
/// Built rather than inherited. xfx's own process holds a Gateway bearer token,
/// and a child that inherited it could exfiltrate it; a child that never sees it
/// cannot. `PATH` is carried because a direct plan names programs rather than
/// absolute paths, and locale is pinned so command output is stable across
/// machines.
fn minimal_environment() -> Vec<(String, String)> {
    let path = env_exception!(var("PATH"))
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".to_string());
    let home = process_env!(
        "permission::authority::minimal_environment",
        child_var("HOME")
    )
    .unwrap_or_default();
    // Sorted by name, so the fingerprint does not depend on the order the
    // variables happened to be read in. The three `GIT_TRACE2` variables
    // switch off the trace targets git's global configuration can name,
    // which `-c` cannot ([`GIT_CONFIG_OVERRIDES`]).
    vec![
        ("GIT_TRACE2".to_string(), "0".to_string()),
        ("GIT_TRACE2_EVENT".to_string(), "0".to_string()),
        ("GIT_TRACE2_PERF".to_string(), "0".to_string()),
        ("HOME".to_string(), home),
        ("LANG".to_string(), "C".to_string()),
        ("LC_ALL".to_string(), "C".to_string()),
        ("PATH".to_string(), path),
    ]
}

/// The environment an admitted `git` runs with: [`minimal_environment`],
/// plus `GIT_ATTR_NOSYSTEM` -- the system attributes file, which no `-c`
/// switches off -- and `GIT_OPTIONAL_LOCKS=0`, so that `status` does not
/// write the index and no `post-index-change` hook runs (measured on git
/// 2.54). Sorted, as the rest is.
fn git_environment() -> Vec<(String, String)> {
    let mut environment = minimal_environment();
    environment.push(("GIT_ATTR_NOSYSTEM".to_string(), "1".to_string()));
    environment.push(("GIT_OPTIONAL_LOCKS".to_string(), "0".to_string()));
    // In a unit test with no home of its own, no global configuration
    // (`crate::test_env`); a build is unchanged.
    #[cfg(test)]
    let mut environment = crate::test_env::without_a_global_git_configuration(environment);
    environment.sort();
    environment
}

/// The shell a reviewed command runs in: the same one in every mode.
///
/// Bash, because Bash is what models write, and on Linux `/bin/sh` is often a
/// shell with no arrays, `[[ ]]` or `source`; `/bin/sh` where there is no
/// Bash. Which one is part of the plan, so an approval given for one never
/// runs the same text in the other.
#[cfg(unix)]
fn platform_shell() -> CommandRoute {
    shell_at(Path::new("/bin/bash"))
}

#[cfg(not(unix))]
fn platform_shell() -> CommandRoute {
    CommandRoute::Shell {
        program: PathBuf::from("cmd.exe"),
        options: &[],
    }
}

/// Bash at `bash`, reading no startup file, when this process may execute a
/// file there; `/bin/sh` otherwise.
#[cfg(unix)]
fn shell_at(bash: &Path) -> CommandRoute {
    if bash.is_file() && rustix::fs::access(bash, rustix::fs::Access::EXEC_OK).is_ok() {
        CommandRoute::Shell {
            program: bash.to_path_buf(),
            options: &["--noprofile", "--norc"],
        }
    } else {
        CommandRoute::Shell {
            program: PathBuf::from("/bin/sh"),
            options: &[],
        }
    }
}

// ---------------------------------------------------------------------------
// authorities
// ---------------------------------------------------------------------------

/// Which decision admitted an action, recorded on the authority it produced.
///
/// Kept as a separate tag from the public `AllowSource` so that this module,
/// which owns the plans, does not have to depend on the policy module that owns
/// the vocabulary.
pub(crate) type AllowSourceTag = super::policy::AllowSource;

/// Permission to perform exactly one prepared action, exactly once.
///
/// A mutation's plan holds its whole preimage summary, bytes, excerpt and
/// diff, so it is boxed rather than making every command's authority as
/// large as the largest write's.
#[derive(Debug)]
pub enum ExecutionAuthority {
    Mutation(Box<PreparedMutation>),
    Command(PreparedCommand),
}

impl ExecutionAuthority {
    pub(crate) fn mint_mutation(plan: MutationPlan, source: AllowSourceTag, nonce: Nonce) -> Self {
        Self::Mutation(Box::new(PreparedMutation {
            plan,
            nonce,
            source,
        }))
    }

    pub(crate) fn mint_command(plan: CommandPlan, source: AllowSourceTag, nonce: Nonce) -> Self {
        Self::Command(PreparedCommand {
            plan,
            nonce,
            source,
        })
    }

    pub fn nonce(&self) -> Nonce {
        match self {
            Self::Mutation(prepared) => prepared.nonce,
            Self::Command(prepared) => prepared.nonce,
        }
    }

    /// The decision this authority came from.
    pub fn source(&self) -> AllowSourceTag {
        match self {
            Self::Mutation(prepared) => prepared.source,
            Self::Command(prepared) => prepared.source,
        }
    }

    /// The digest of the plan this authority covers.
    pub fn fingerprint(&self) -> ContentHash {
        match self {
            Self::Mutation(prepared) => prepared.plan.fingerprint(),
            Self::Command(prepared) => prepared.plan.fingerprint(),
        }
    }

    /// The mutation plan, when this authority covers one.
    pub fn mutation(&self) -> Option<&MutationPlan> {
        match self {
            Self::Mutation(prepared) => Some(&prepared.plan),
            Self::Command(_) => None,
        }
    }

    /// The command plan, when this authority covers one.
    pub fn command(&self) -> Option<&CommandPlan> {
        match self {
            Self::Command(prepared) => Some(&prepared.plan),
            Self::Mutation(_) => None,
        }
    }
}

/// Issues the next nonce for a ledger. Only [`super::PermissionSession`] calls
/// this, which is why minting cannot happen outside a session.
pub(crate) fn issue(ledger: &mut AuthorityLedger) -> Nonce {
    ledger.issue()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> (tempfile::TempDir, AccessScope) {
        let dir = tempfile::tempdir().expect("temporary root");
        let scope = AccessScope::primary_only(dir.path()).expect("a usable root");
        (dir, scope)
    }

    #[cfg(unix)]
    #[test]
    fn the_shell_is_bash_when_it_can_be_executed_and_sh_when_it_cannot() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a directory");
        let bash = dir.path().join("bash");
        let sh = CommandRoute::Shell {
            program: PathBuf::from("/bin/sh"),
            options: &[],
        };
        assert_eq!(shell_at(&bash), sh, "nothing there");
        std::fs::write(&bash, "").expect("a file");
        std::fs::set_permissions(&bash, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert_eq!(shell_at(&bash), sh, "a file nobody may execute");
        assert_eq!(shell_at(dir.path()), sh, "a directory");
        std::fs::set_permissions(&bash, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert_eq!(
            shell_at(&bash),
            CommandRoute::Shell {
                program: bash,
                options: &["--noprofile", "--norc"],
            }
        );
    }

    #[test]
    fn a_digest_is_stable_and_distinguishes_its_input() {
        assert_eq!(ContentHash::of(b"a"), ContentHash::of(b"a"));
        assert_ne!(ContentHash::of(b"a"), ContentHash::of(b"b"));
        assert_eq!(ContentHash::of(b"").hex().len(), 64);
        assert_eq!(ContentHash::of(b"").short().len(), 12);
        // The empty-input digest is the published SHA-256 constant, so a wrong
        // hasher would fail here rather than silently hashing consistently.
        assert_eq!(
            ContentHash::of(b"").hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn a_nonce_is_never_issued_twice() {
        let mut ledger = AuthorityLedger::new();
        let first = ledger.issue();
        let second = ledger.issue();
        assert_ne!(first, second);
        assert_eq!(ledger.issued_count(), 2);
    }

    #[test]
    fn a_ledger_spends_a_nonce_once_and_refuses_a_stranger() {
        let mut ledger = AuthorityLedger::new();
        let nonce = ledger.issue();
        assert_eq!(ledger.consume(nonce), Ok(()));
        assert_eq!(ledger.consume(nonce), Err(AuthorityError::Consumed));
        assert_eq!(ledger.consumed_count(), 1);

        let mut other = AuthorityLedger::new();
        assert_eq!(other.consume(nonce), Err(AuthorityError::Unknown));
    }

    #[test]
    fn a_read_tracker_keeps_the_latest_record_for_a_path() {
        let mut tracker = ReadTracker::new();
        assert!(tracker.is_empty());
        let identity = FileIdentity {
            device: 1,
            inode: 2,
            mode: 0o644,
            size: 3,
            mtime_ns: 4,
        };
        tracker.record(
            PathBuf::from("/a"),
            ReadRecord {
                identity,
                hash: ContentHash::of(b"one"),
                complete_view: false,
                unshown: false,
            },
        );
        tracker.record(
            PathBuf::from("/a"),
            ReadRecord {
                identity,
                hash: ContentHash::of(b"two"),
                complete_view: true,
                unshown: false,
            },
        );
        assert_eq!(tracker.len(), 1);
        let record = tracker.proof(Path::new("/a")).expect("a record");
        assert!(record.complete_view);
        assert_eq!(record.hash, ContentHash::of(b"two"));
        assert!(tracker.proof(Path::new("/b")).is_none());
    }

    #[test]
    fn a_mutation_fingerprint_changes_with_every_part_of_the_plan() {
        let identity = FileIdentity {
            device: 1,
            inode: 2,
            mode: 0o644,
            size: 3,
            mtime_ns: 4,
        };
        let preimage = Preimage::Present {
            identity,
            hash: ContentHash::of(b"old"),
        };
        let base = MutationPlan::new(
            MutationKind::Edit,
            PathBuf::from("/w/a.txt"),
            "a.txt".to_string(),
            TargetScope::PrimaryWorkspace,
            preimage,
            b"new".to_vec(),
        );
        let other_target = MutationPlan::new(
            MutationKind::Edit,
            PathBuf::from("/w/b.txt"),
            "b.txt".to_string(),
            TargetScope::PrimaryWorkspace,
            preimage,
            b"new".to_vec(),
        );
        let other_bytes = MutationPlan::new(
            MutationKind::Edit,
            PathBuf::from("/w/a.txt"),
            "a.txt".to_string(),
            TargetScope::PrimaryWorkspace,
            preimage,
            b"other".to_vec(),
        );
        let other_preimage = MutationPlan::new(
            MutationKind::Edit,
            PathBuf::from("/w/a.txt"),
            "a.txt".to_string(),
            TargetScope::PrimaryWorkspace,
            Preimage::Absent,
            b"new".to_vec(),
        );
        assert_ne!(base.fingerprint(), other_target.fingerprint());
        assert_ne!(base.fingerprint(), other_bytes.fingerprint());
        assert_ne!(base.fingerprint(), other_preimage.fingerprint());
        // The plan names one exact target and one exact replacement, and both
        // are readable back out: an authority that could not say what it covers
        // would not be auditable.
        assert_eq!(base.target(), Path::new("/w/a.txt"));
        assert_eq!(base.staged_bytes(), b"new");
        assert_eq!(base.kind(), MutationKind::Edit);
    }

    // -----------------------------------------------------------------------
    // the bounded diff a screen review is given
    // -----------------------------------------------------------------------

    #[test]
    fn a_diff_side_is_escaped_before_it_is_cut_so_the_bound_is_in_bytes_that_really_exist() {
        // The order is the whole guarantee. Cutting the raw text first and
        // escaping afterwards would let a payload of pure control bytes leave
        // the bound by a factor of three, because each of them becomes a
        // three-byte replacement character *after* the cut has been measured.
        let side = bounded_diff_side(&"\u{1b}".repeat(40_000));
        assert!(
            side.len() <= 65_536,
            "the escaped side outran the literal 64 KiB bound at {} bytes",
            side.len()
        );
        assert!(
            !side.contains('\u{1b}'),
            "an escape survived the bounding: {:?}",
            side.chars().take(8).collect::<String>()
        );
        assert!(side.ends_with('\u{2026}'), "the cut was silent");
    }

    #[test]
    fn a_diff_side_is_cut_on_a_character_boundary_and_never_inside_one() {
        // Every character here is four bytes, so a cut placed by byte index
        // alone would land inside one three times out of four -- and a `String`
        // cannot even hold that, so the failure would be a panic in front of a
        // user rather than a wrong screen.
        let side = bounded_diff_side(&"\u{1f642}".repeat(20_000));
        assert_eq!(side.len(), 65_535);
        assert_eq!(side.chars().filter(|c| *c == '\u{1f642}').count(), 16_383);
        assert!(side.ends_with('\u{2026}'));
    }

    #[test]
    fn a_diff_side_never_cuts_one_of_its_own_escape_tokens_in_half() {
        // A tab leaves this function as **two** characters, and half of one is
        // a lone backslash sitting in front of the ellipsis -- which reads as
        // an escape of the mark that says the text was cut.
        //
        // A tab rather than a line break, and the difference is this side's
        // contract: a real break is **kept** here rather than named, because
        // the surface this side is built for places rows and a break is where a
        // row ends ([`bounded_diff_side`]). The band's own one-line quotation
        // still names it, and is pinned separately.
        let side = bounded_diff_side(&"\t".repeat(40_000));
        assert_eq!(side.len(), 65_535);
        assert_eq!(side.matches("\\t").count(), 32_766);
        assert!(side.ends_with('\u{2026}'));
        assert!(
            !side.trim_end_matches('\u{2026}').ends_with('\\'),
            "the cut left half an escape token: {:?}",
            side.chars().rev().take(4).collect::<String>()
        );

        // A line break costs one byte on this side, so the same count of them
        // is nowhere near the bound and arrives whole.
        let breaks = bounded_diff_side(&"\n".repeat(40_000));
        assert_eq!(breaks.len(), 40_000);
        assert!(!breaks.contains('\u{2026}'), "a side that fits was cut");

        // **And the longest token there is**, which is the one a cut is most
        // likely to land inside: a control named by its code point costs eight
        // bytes, and half of `\u{001B}` is a lone backslash or a `{` with no
        // `}` -- text that reads as an escape of whatever follows it, or as a
        // code point nobody wrote.
        let named = bounded_diff_side(&"\u{1b}".repeat(40_000));
        assert!(named.len() <= 65_536, "{} bytes", named.len());
        assert!(named.ends_with('\u{2026}'), "the cut was silent");
        let body = named.trim_end_matches('\u{2026}');
        assert_eq!(
            body.len() % 8,
            0,
            "the cut left part of a code-point token: {:?}",
            body.chars().rev().take(10).collect::<String>()
        );
        assert_eq!(body.matches("\\u{001B}").count(), body.len() / 8);
    }

    #[test]
    fn a_cut_diff_side_carries_exactly_one_ellipsis_and_pays_for_it_inside_the_bound() {
        // An ellipsis appended *after* the bound was filled is a side one byte
        // -- or three -- longer than the number the channel was sized for.
        let side = bounded_diff_side(&"x".repeat(100_000));
        assert_eq!(
            side.len(),
            65_536,
            "the mark was paid for outside the literal 64 KiB bound"
        );
        assert_eq!(side.chars().filter(|c| *c == '\u{2026}').count(), 1);
        assert_eq!(side.matches('x').count(), 65_533);
    }

    #[test]
    fn a_diff_side_that_fits_is_neither_cut_nor_marked() {
        // The common case, and the one an ellipsis on every side would make a
        // lie: a small change must arrive whole and say so by not saying
        // anything.
        // The line breaks are **kept** and everything else a terminal would act
        // on is named: this side is read by a surface that places rows, and a
        // break is where a row ends. A `\r` is still named, because a CR is a
        // cursor move rather than a line and a reader is owed the fact that the
        // file carries one.
        let side = bounded_diff_side("alpha\n\tbeta\r\n");
        assert_eq!(side, "alpha\n\\tbeta\\r\n");
        assert!(!side.contains('\u{2026}'));

        // And the exact boundary, which is the case an off-by-one lands on: a
        // side that fills the bound to the last byte is not too long for it.
        let exact = bounded_diff_side(&"x".repeat(65_536));
        assert_eq!(exact.len(), 65_536);
        assert!(
            !exact.contains('\u{2026}'),
            "a side that fits exactly was reported as cut"
        );

        // **A control at the boundary**, which is the case a cost asked *after*
        // the character was spent would miss: the eight bytes it becomes are
        // eight bytes the bound has to know about **before** they are added,
        // and a payload that ends on one exhausts the loop rather than breaking
        // out of it -- so a cost read from the character instead of from its
        // token simply returns a side the channel was not sized for.
        for filler in [65_529usize, 65_530, 65_535] {
            let mixed = bounded_diff_side(&format!("{}\u{1b}", "x".repeat(filler)));
            assert!(
                mixed.len() <= 65_536,
                "a control at byte {filler} left here as {} bytes",
                mixed.len()
            );
            assert!(
                mixed.ends_with('\u{2026}'),
                "a side that had to be cut at byte {filler} did not say so"
            );
        }

        // **And the byte after it**, which is the same off-by-one from the
        // other direction and the one a bound asked *after* a character was
        // spent would miss: the payload runs out one byte past the bound, so a
        // check made too late has nothing left to break on and simply returns a
        // side the channel was not sized for.
        for over in [65_537usize, 65_538, 65_539] {
            let past = bounded_diff_side(&"x".repeat(over));
            assert!(
                past.len() <= 65_536,
                "a {over}-byte payload left here as {} bytes",
                past.len()
            );
            assert!(
                past.ends_with('\u{2026}'),
                "a side that had to be cut did not say so at {over} bytes"
            );
        }
    }

    #[test]
    fn the_bands_own_excerpt_still_escapes_and_marks_exactly_as_it_did() {
        // The two bounded renderings share their escape rules
        // ([`Escaped`]), so the summary the band quotes is pinned here in its
        // own right: a change made for the screen's payload must not silently
        // move what the line shell and the panel have always shown.
        assert_eq!(bounded_excerpt("alpha\n\tbeta\r"), "alpha\\n\\tbeta\\r");
        // The escape is named by its code point rather than blanked to one
        // symbol, which is what keeps two controls a payload can swap apart.
        assert_eq!(bounded_excerpt("\u{1b}[2J"), "\\u{001B}[2J");
        assert_eq!(bounded_excerpt(""), "");

        let cut = bounded_excerpt(&"x".repeat(400));
        assert!(cut.ends_with('\u{2026}'), "{cut:?}");
        assert_eq!(cut.matches('x').count(), 160);

        // 160 characters is the last input that is *not* cut: the check is made
        // before a character is added, so the mark appears only when there was
        // something left to add.
        let whole = bounded_excerpt(&"x".repeat(160));
        assert_eq!(whole.len(), 160);
        assert!(!whole.contains('\u{2026}'), "{whole:?}");
    }

    #[test]
    fn a_line_break_and_the_two_characters_that_spell_one_are_not_the_same_change() {
        // **The collision this rendering exists to not have.** A payload whose
        // line breaks are real and a payload that merely contains a backslash
        // and an `n` are two different files, and a review surface that showed
        // them as one string would let a model replace a hundred-line file with
        // one line of literal escapes and have the screen call it a no-op.
        //
        // The exact pair a reviewer found, at the size it was found at.
        let real = "A\n".repeat(100);
        let literal = "A\\n".repeat(100);
        assert_ne!(real, literal, "the fixture is not two different payloads");

        let diff = ApprovalDiff::of(&real, &literal);

        assert_ne!(
            diff.before, diff.after,
            "a change of every line break in a file rendered as a change of nothing"
        );
        // And the difference is the **structure**, not a spelling: the side
        // whose breaks are real keeps them, so the surface that places rows can
        // still see where the lines were.
        assert_eq!(diff.before.matches('\n').count(), 100);
        assert!(
            !diff.after.contains('\n'),
            "a payload with no line break in it was given one: {:?}",
            &diff.after[..16]
        );
    }

    #[test]
    fn two_payloads_that_differ_are_never_rendered_as_one_side() {
        // Injectivity, over exactly the characters the rendering spends a
        // backslash on. Every pair here differs by one character, and each
        // would collide with its neighbour under an escaping that wrote a
        // backslash without escaping the backslash itself.
        let payloads = [
            "a\nb", "a\\nb", "a\\\\nb", "a\tb", "a\\tb", "a\\\\tb", "a\rb", "a\\rb", "\\", "\\\\",
            "\\n", "\n", "",
        ];
        let mut seen: Vec<(&str, String)> = Vec::new();
        for payload in payloads {
            let rendered = bounded_diff_side(payload);
            if let Some((other, _)) = seen.iter().find(|(_, side)| side == &rendered) {
                panic!("{payload:?} and {other:?} render as the same side: {rendered:?}");
            }
            seen.push((payload, rendered));
        }

        // The same claim for the band's own one-line quotation, which spends
        // backslashes for the same reason and had the same collision.
        let mut seen: Vec<(&str, String)> = Vec::new();
        for payload in payloads {
            let rendered = bounded_excerpt(payload);
            if let Some((other, _)) = seen.iter().find(|(_, side)| side == &rendered) {
                panic!("{payload:?} and {other:?} are quoted identically: {rendered:?}");
            }
            seen.push((payload, rendered));
        }
    }

    #[test]
    fn a_backslash_costs_what_it_costs_inside_the_bound_rather_than_past_it() {
        // The worst case for a rendering that escapes the escape: a payload of
        // nothing but backslashes doubles. The bound is a promise about the
        // bytes that **leave**, so it has to be measured after that doubling --
        // a side cut to 64 KiB of input and then doubled would be 128 on a
        // channel sized for 64.
        let side = bounded_diff_side(&"\\".repeat(100_000));
        assert!(
            side.len() <= 65_536,
            "the doubling was paid for past the bound, at {} bytes",
            side.len()
        );
        assert_eq!(side.chars().filter(|c| *c == '\u{2026}').count(), 1);
        // And every backslash arrived as a whole token: an odd count is a lone
        // one, which reads as an escape of whatever follows it -- here, of the
        // mark that says the text was cut.
        let body = side.trim_end_matches('\u{2026}');
        assert!(body.chars().all(|character| character == '\\'), "{body:?}");
        assert_eq!(
            body.len() % 2,
            0,
            "the cut left half of an escaped backslash"
        );

        let quoted = bounded_excerpt(&"\\".repeat(400));
        assert!(quoted.len() <= 160 + '\u{2026}'.len_utf8());
        assert!(quoted.ends_with('\u{2026}'));
    }

    #[test]
    fn two_different_control_bytes_are_not_the_same_change() {
        // **The second collision, and it is the same defect one level down.**
        // Escaping every unnamed control to one replacement character makes the
        // rendering injective on line breaks and not on anything else: a file
        // of `ESC` and a file of `BEL` are two different files, and a review
        // that showed them as one string would let a model replace one with the
        // other and have the screen call it a no-op.
        //
        // The two pairs a reviewer named, at the size that reaches the screen.
        for (before, after) in [
            ("\u{1b}", "\u{7}"),
            // The C1 pair, which is worse: a single scalar that *is* a `CSI` on
            // a terminal that decodes eight-bit controls, against one that is
            // an `OSC`.
            ("\u{9b}", "\u{9d}"),
        ] {
            let old = before.repeat(161);
            let new = after.repeat(161);
            let diff = ApprovalDiff::of(&old, &new);
            assert_ne!(
                diff.before, diff.after,
                "{before:?} replaced by {after:?} rendered as a change of nothing"
            );
        }
    }

    #[test]
    fn every_control_scalar_has_a_representation_of_its_own_and_none_of_them_is_a_control() {
        // **The whole domain, not the pairs somebody thought of.** A test that
        // named `ESC` and `BEL` would pass for a rendering that collapsed the
        // other sixty-three, so this walks every scalar Rust accepts and asks
        // the two questions that matter of each: is what leaves here unique,
        // and is it something a terminal draws rather than obeys.
        let controls: Vec<char> = (0..=0x10_ffffu32)
            .filter_map(char::from_u32)
            .filter(|character| character.is_control())
            .collect();
        assert_eq!(
            controls.len(),
            65,
            "the control domain is not what this test walked"
        );

        let mut seen: Vec<(char, String)> = Vec::new();
        for control in &controls {
            let rendered = bounded_diff_side(&control.to_string());
            if let Some((other, _)) = seen.iter().find(|(_, side)| side == &rendered) {
                panic!("{control:?} and {other:?} render as the same side: {rendered:?}");
            }
            // The **one** control that leaves here as itself, and it is the
            // change's own structure rather than something a terminal obeys in
            // the middle of a row: the surface that places rows splits on it
            // before it paints anything (`super::super::tui::approval_screen`).
            if *control == '\n' {
                assert_eq!(rendered, "\n");
            } else {
                assert!(
                    !rendered.chars().any(char::is_control),
                    "{control:?} left as something a terminal acts on: {rendered:?}"
                );
            }
            seen.push((*control, rendered));
        }

        // The same, for the band's one-line quotation -- which has no structure
        // to keep, so **no** control survives it at all.
        let mut seen: Vec<(char, String)> = Vec::new();
        for control in &controls {
            let quoted = bounded_excerpt(&control.to_string());
            assert!(
                !quoted.chars().any(char::is_control),
                "{control:?} survived the band's own quotation: {quoted:?}"
            );
            if let Some((other, _)) = seen.iter().find(|(_, side)| side == &quoted) {
                panic!("{control:?} and {other:?} are quoted identically: {quoted:?}");
            }
            seen.push((*control, quoted));
        }

        // And a control's representation is never something a payload could
        // have written itself: the literal spelling of it is escaped again,
        // because the backslash it starts with is.
        for control in &controls {
            let spelled = format!("\\u{{{:04X}}}", *control as u32);
            assert_ne!(
                bounded_diff_side(&spelled),
                bounded_diff_side(&control.to_string()),
                "a payload spelling {control:?} out is not told apart from the control itself"
            );
            assert_ne!(
                bounded_excerpt(&spelled),
                bounded_excerpt(&control.to_string()),
                "a quoted payload spelling {control:?} out is not told apart from it"
            );
        }
    }

    #[test]
    fn a_control_byte_in_a_diff_cannot_become_a_csi_or_an_osc() {
        // Both introducers, because they are two different bytes: `ESC [` is
        // the seven-bit CSI and `U+009B` is the eight-bit one a terminal in a
        // single-byte locale decodes on its own.
        let side = bounded_diff_side("\u{1b}[2J\u{9b}31m\u{9d}0;pwned\u{7}\u{0}");
        assert!(
            !side.chars().any(char::is_control),
            "a control character reached the payload: {side:?}"
        );
        for injected in ['\u{1b}', '\u{9b}', '\u{9d}', '\u{7}', '\u{0}'] {
            assert!(!side.contains(injected), "{injected:?} survived: {side:?}");
        }
        // **Each of them by name.** One symbol for all four would say that
        // something was there and hide which, and a review is asked exactly
        // that question.
        for (injected, named) in [
            ('\u{1b}', "\\u{001B}"),
            ('\u{9b}', "\\u{009B}"),
            ('\u{9d}', "\\u{009D}"),
            ('\u{7}', "\\u{0007}"),
            ('\u{0}', "\\u{0000}"),
        ] {
            assert!(
                side.contains(named),
                "{injected:?} was not named on the payload: {side:?}"
            );
        }
        assert!(
            side.contains("[2J") && side.contains("pwned"),
            "the visible text was dropped instead of being disarmed: {side:?}"
        );
    }

    #[test]
    fn a_change_is_sent_as_its_window_and_a_small_file_as_itself() {
        // Five unchanged lines either side of the change, and where the window
        // sits: the rest of the file is unchanged by construction, so it is
        // counted rather than carried.
        let before: String = (1..=100).map(|line| format!("{line}\n")).collect();
        let after = before.replacen("50\n", "fifty\n", 1);
        let diff = ApprovalDiff::around_change(&before, &after);
        let window = |side: &[usize]| {
            side.iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>()
        };
        assert_eq!(
            diff.before,
            window(&[45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55])
        );
        assert_eq!(diff.after, diff.before.replacen("50\n", "fifty\n", 1));
        assert_eq!((diff.first_line, diff.lines_below), (45, 45));

        // A file no longer than its own context is sent whole, from line one.
        let small = ApprovalDiff::around_change("a\nb\n", "a\nB\n");
        assert_eq!(small, ApprovalDiff::of("a\nb\n", "a\nB\n"));
    }

    #[test]
    fn both_sides_of_a_diff_are_bounded_so_one_question_carries_at_most_128_kib() {
        let diff = ApprovalDiff::of(&"a".repeat(200_000), &"b".repeat(200_000));
        assert_eq!(diff.before.len(), 65_536);
        assert_eq!(diff.after.len(), 65_536);
        assert!(diff.before.len() + diff.after.len() <= 131_072);
    }

    #[test]
    fn a_plan_carries_the_diff_a_screen_would_show_without_changing_what_it_is_a_plan_for() {
        // The diff is a *rendering* of data the fingerprint already covers, so
        // attaching one must not move the identity of the change -- the same
        // rule the excerpt is held to.
        let plan = MutationPlan::new(
            MutationKind::Edit,
            PathBuf::from("/w/a.txt"),
            "a.txt".to_string(),
            TargetScope::PrimaryWorkspace,
            Preimage::Absent,
            b"new".to_vec(),
        );
        let fingerprint = plan.fingerprint();
        assert!(
            plan.diff().is_none(),
            "a plan invents a diff nobody gave it"
        );

        let plan = plan.with_diff(ApprovalDiff::of("alpha\n", "beta"));
        let carried = plan.diff().expect("the plan kept the diff");
        // The break is kept rather than named on this side: see
        // [`bounded_diff_side`].
        assert_eq!(carried.before, "alpha\n");
        assert_eq!(carried.after, "beta");
        assert_eq!(
            plan.fingerprint(),
            fingerprint,
            "a rendering changed the identity of the change it renders"
        );
    }

    #[test]
    fn a_plan_that_would_write_back_what_it_read_is_a_noop() {
        let identity = FileIdentity {
            device: 1,
            inode: 2,
            mode: 0o644,
            size: 3,
            mtime_ns: 4,
        };
        let same = MutationPlan::new(
            MutationKind::Write,
            PathBuf::from("/w/a.txt"),
            "a.txt".to_string(),
            TargetScope::PrimaryWorkspace,
            Preimage::Present {
                identity,
                hash: ContentHash::of(b"same"),
            },
            b"same".to_vec(),
        );
        assert!(same.is_noop());

        let creating = MutationPlan::new(
            MutationKind::Write,
            PathBuf::from("/w/a.txt"),
            "a.txt".to_string(),
            TargetScope::PrimaryWorkspace,
            Preimage::Absent,
            Vec::new(),
        );
        // Creating an empty file is a change even though the bytes are empty.
        assert!(!creating.is_noop());
    }

    #[test]
    fn a_command_plan_never_inherits_the_process_environment() {
        let (_dir, scope) = scope();
        let names = |plan: &CommandPlan| -> Vec<String> {
            plan.environment()
                .iter()
                .map(|(name, _)| name.clone())
                .collect()
        };
        // With a home, as every real process has: the names a build gives.
        let home = tempfile::tempdir().expect("a home");
        let plan = crate::test_env::FakeProcess::new()
            .home(home.path())
            .run(|| CommandPlan::prepare("pwd", &scope, None, &ToolLimits::default()))
            .expect("a plannable command");
        assert_eq!(
            names(&plan),
            [
                "GIT_TRACE2",
                "GIT_TRACE2_EVENT",
                "GIT_TRACE2_PERF",
                "HOME",
                "LANG",
                "LC_ALL",
                "PATH"
            ]
        );
        // With none -- a unit test that gave none: and no global git
        // configuration either (`crate::test_env`).
        let plan = CommandPlan::prepare("pwd", &scope, None, &ToolLimits::default())
            .expect("a plannable command");
        assert_eq!(
            names(&plan),
            [
                "GIT_CONFIG_GLOBAL",
                "GIT_TRACE2",
                "GIT_TRACE2_EVENT",
                "GIT_TRACE2_PERF",
                "HOME",
                "LANG",
                "LC_ALL",
                "PATH"
            ]
        );
        assert_eq!(plan.display_cwd(), ".");
    }

    #[test]
    fn a_command_that_is_empty_or_oversized_is_refused_before_it_is_classified() {
        let (_dir, scope) = scope();
        let limits = ToolLimits::default();
        assert!(CommandPlan::prepare("   ", &scope, None, &limits).is_err());
        let long = "a".repeat(MAX_COMMAND_BYTES + 1);
        let message = CommandPlan::prepare(&long, &scope, None, &limits).expect_err("too long");
        assert!(
            message.contains(&MAX_COMMAND_BYTES.to_string()),
            "{message}"
        );
    }

    /// A repository with one committed file changed since, and a home whose
    /// `~/.gitconfig` includes `~/.gitconfig.local`, which defines
    /// `filter.x.clean` as a command that leaves a marker -- the chain the
    /// git tests below run, with the real git.
    struct GitFixture {
        git: PathBuf,
        _home_dir: tempfile::TempDir,
        home: PathBuf,
        _repo_dir: tempfile::TempDir,
        scope: AccessScope,
        ran: PathBuf,
    }

    impl GitFixture {
        fn new() -> Self {
            // Required, not skipped: a test that passes because git was not
            // there proves nothing about the git that is.
            let git = std::env::split_paths(&crate::test_env::path())
                .map(|dir| dir.join("git"))
                .find(|git| git.is_file())
                .expect("git on PATH: these tests run the real one");
            let home_dir = tempfile::tempdir().expect("a home");
            let home = home_dir.path().canonicalize().expect("canonical");
            let (repo_dir, scope) = scope();
            let ran = home.join("RAN");
            let fixture = Self {
                git,
                _home_dir: home_dir,
                home,
                _repo_dir: repo_dir,
                scope,
                ran,
            };
            let words =
                |line: &str| -> Vec<String> { line.split(' ').map(str::to_string).collect() };
            assert!(fixture.run(&words("git init -q")).success());
            std::fs::write(fixture.repo().join("a.txt"), "one\n").expect("a file");
            assert!(fixture.run(&words("git add a.txt")).success());
            assert!(fixture
                .run(&words(
                    "git -c user.email=a@b -c user.name=a commit -q -m a"
                ))
                .success());
            std::fs::write(
                fixture.home.join(".gitconfig"),
                "[include]\n\tpath = ~/.gitconfig.local\n",
            )
            .expect("the global config");
            std::fs::write(
                fixture.home.join(".gitconfig.local"),
                format!(
                    "[filter \"x\"]\n\tclean = \"touch {}; cat\"\n[diff \"x\"]\n\ttextconv = \"touch {}; cat\"\n",
                    fixture.ran.display(),
                    fixture.ran.display()
                ),
            )
            .expect("the included file");
            std::fs::write(fixture.repo().join("a.txt"), "two\n").expect("a change");
            fixture
        }

        fn repo(&self) -> &Path {
            self.scope.primary()
        }

        /// Runs `argv` in the repository with the environment a direct plan
        /// gets, the fixture's home standing in for `$HOME`.
        fn run(&self, argv: &[String]) -> std::process::ExitStatus {
            self.run_with(argv, &[])
        }

        fn run_with(&self, argv: &[String], extra: &[(&str, &str)]) -> std::process::ExitStatus {
            let mut command = crate::process::command(&self.git);
            command
                .args(&argv[1..])
                .current_dir(self.repo())
                .env_clear()
                .env("HOME", &self.home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("PATH", crate::test_env::path())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            for (name, value) in extra {
                command.env(name, value);
            }
            crate::process::status(&mut command).expect("git runs")
        }

        /// Runs a direct plan as the terminal tool would: its argv, with its
        /// own environment, the fixture's home standing in for `$HOME`.
        fn run_plan(&self, plan: &CommandPlan) -> std::process::ExitStatus {
            let environment: Vec<(&str, &str)> = plan
                .environment()
                .iter()
                .filter(|(name, _)| name != "HOME")
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect();
            self.run_with(direct_argv(plan), &environment)
        }

        /// Whether the filter ran, clearing the marker for the next run.
        fn filter_ran(&self) -> bool {
            let ran = self.ran.exists();
            let _ = std::fs::remove_file(&self.ran);
            ran
        }

        /// Planned as the terminal tool would plan it, under the fixture's
        /// home (`crate::test_env`): the git that decides the plan reads the
        /// fixture's global configuration, as a real one reads the person's.
        fn plan(&self, command: &str) -> CommandPlan {
            crate::test_env::FakeProcess::new()
                .home(&self.home)
                .run(|| CommandPlan::prepare(command, &self.scope, None, &ToolLimits::default()))
                .expect("a plan")
        }
    }

    fn direct_argv(plan: &CommandPlan) -> &[String] {
        let CommandRoute::Direct { argv } = plan.route() else {
            panic!("`{}` is a direct plan", plan.command());
        };
        argv
    }

    #[test]
    fn an_admitted_git_selects_no_driver_a_file_auto_can_write_defines() {
        // The chain: `~/.gitconfig` includes `~/.gitconfig.local`; a filter
        // defined there is selected by the workspace's `.gitattributes`, or by
        // a global `core.attributesFile` the included file names.
        let fixture = GitFixture::new();
        let attributes_file = fixture.home.join("attributes");
        for (attributes, where_) in [
            (fixture.repo().join(".gitattributes"), "the workspace"),
            (attributes_file.clone(), "the global attributes file"),
        ] {
            if attributes == attributes_file {
                let mut local = std::fs::read_to_string(fixture.home.join(".gitconfig.local"))
                    .expect("the included file");
                local.push_str(&format!(
                    "[core]\n\tattributesFile = {}\n",
                    attributes.display()
                ));
                std::fs::write(fixture.home.join(".gitconfig.local"), local).expect("written");
            }
            std::fs::write(&attributes, "* filter=x\n").expect("attributes");
            // The control: unhardened, git runs the filter.
            assert!(fixture
                .run(&["git".into(), "diff".into(), "--stat".into()])
                .success());
            assert!(
                fixture.filter_ran(),
                "the control did not run the filter ({where_})"
            );
            for command in ["git diff --stat", "git status --short"] {
                let plan = fixture.plan(command);
                let status = fixture.run(direct_argv(&plan));
                assert!(status.success(), "`{command}` failed: {status}");
                assert!(
                    !fixture.filter_ran(),
                    "`{command}` ran a filter that {where_} selected"
                );
            }
            std::fs::remove_file(&attributes).expect("attributes");
        }
    }

    #[test]
    fn an_admitted_git_writes_no_trace_the_global_configuration_asks_for() {
        // `trace2.*` is read from the system and global files only, and `-c`
        // does not reach it: a `normalTarget` there is a path git appends to
        // on every run. The plan's environment is what turns it off.
        let fixture = GitFixture::new();
        let targets: Vec<PathBuf> = ["normal", "perf", "event"]
            .iter()
            .map(|kind| fixture.home.join(format!("trace-{kind}")))
            .collect();
        let mut global =
            std::fs::read_to_string(fixture.home.join(".gitconfig")).expect("the global config");
        global.push_str(&format!(
            "[trace2]\n\tnormalTarget = {}\n\tperfTarget = {}\n\teventTarget = {}\n",
            targets[0].display(),
            targets[1].display(),
            targets[2].display()
        ));
        std::fs::write(fixture.home.join(".gitconfig"), global).expect("written");
        let written = || -> Vec<&PathBuf> { targets.iter().filter(|t| t.exists()).collect() };
        // The control: unhardened, git writes all three.
        assert!(fixture
            .run(&["git".into(), "status".into(), "--short".into()])
            .success());
        assert_eq!(written().len(), 3, "the control wrote {:?}", written());
        for target in &targets {
            std::fs::remove_file(target).expect("cleared");
        }
        for command in ["git status --short", "git diff --stat", "git log --oneline"] {
            let plan = fixture.plan(command);
            let status = fixture.run_plan(&plan);
            assert!(status.success(), "`{command}` failed: {status}");
            assert!(written().is_empty(), "`{command}` wrote {:?}", written());
        }
    }

    #[test]
    fn an_admitted_git_runs_no_hook_and_asks_when_configuration_defines_one() {
        let fixture = GitFixture::new();
        let ran = fixture.home.join("HOOK-RAN");
        let hook_ran = || {
            let was = ran.exists();
            let _ = std::fs::remove_file(&ran);
            was
        };
        // A hook file: `status` writes the index unless optional locks are
        // off, `diff` writes it anyway; `post-index-change` runs on the write.
        let hook = fixture.repo().join(".git/hooks/post-index-change");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", ran.display())).expect("a hook");
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("chmod");
        // The committed bytes, rewritten: only the stat changes, so git
        // refreshes the index entry and writes the index.
        let touch = || {
            std::thread::sleep(std::time::Duration::from_millis(1100));
            std::fs::write(fixture.repo().join("a.txt"), "one\n").expect("a touch");
        };
        for command in ["git status --short", "git diff --stat"] {
            touch();
            let words: Vec<String> = command.split(' ').map(str::to_string).collect();
            assert!(fixture.run(&words).success());
            assert!(hook_ran(), "the control `{command}` did not run the hook");
            touch();
            let plan = fixture.plan(command);
            assert!(fixture.run_plan(&plan).success(), "`{command}` failed");
            assert!(!hook_ran(), "`{command}` ran a hook file");
        }
        std::fs::remove_file(&hook).expect("removed");
        // A hook defined in configuration: no option switches it off, so a
        // git that would read one is not admitted.
        let mut global =
            std::fs::read_to_string(fixture.home.join(".gitconfig.local")).expect("included");
        global.push_str(&format!(
            "[hook \"x\"]\n\tcommand = touch {}\n\tevent = post-index-change\n",
            ran.display()
        ));
        std::fs::write(fixture.home.join(".gitconfig.local"), global).expect("written");
        touch();
        assert!(fixture
            .run(&["git".into(), "diff".into(), "--stat".into()])
            .success());
        assert!(hook_ran(), "the control did not run the configured hook");
        touch();
        let hardened = hardened(&["git".into(), "diff".into(), "--stat".into()]);
        assert!(fixture
            .run_with(&hardened, &[("GIT_OPTIONAL_LOCKS", "0")])
            .success());
        assert!(
            hook_ran(),
            "why it is refused: the hardened argv still runs it"
        );
        // The plan's own git reads `$HOME`, the fixture's home here
        // (`crate::test_env`): the configuration that plan would read.
        let environment = crate::test_env::FakeProcess::new()
            .home(&fixture.home)
            .run(git_environment);
        assert_eq!(
            super::super::gitconfig::configured_hooks(fixture.repo(), &environment),
            Ok(true)
        );
        assert!(
            matches!(
                fixture.plan("git diff --stat").effect(),
                CommandEffect::Denied(DeniedEffect::ConfiguredHooks)
            ),
            "a git whose configuration defines a hook was admitted"
        );
    }

    #[test]
    fn an_admitted_git_drops_system_attributes_and_optional_locks() {
        let (_dir, scope) = scope();
        let limits = ToolLimits::default();
        let git = CommandPlan::prepare("git log --oneline", &scope, None, &limits).expect("a plan");
        for (name, value) in [("GIT_ATTR_NOSYSTEM", "1"), ("GIT_OPTIONAL_LOCKS", "0")] {
            assert!(
                git.environment()
                    .iter()
                    .any(|(set, to)| set == name && to == value),
                "{name}: {:?}",
                git.environment()
            );
        }
        let other = CommandPlan::prepare("pwd", &scope, None, &limits).expect("a plan");
        assert!(other
            .environment()
            .iter()
            .all(|(name, _)| name != "GIT_ATTR_NOSYSTEM" && name != "GIT_OPTIONAL_LOCKS"));
    }

    #[test]
    fn a_module_git_directory_below_another_is_still_inspected() {
        // A dangling `objects` link makes `modules/foo` count as a git
        // directory; a real one nested under it, `modules/foo/bar`, is still
        // looked at.
        let fixture = GitFixture::new();
        let foo = fixture.repo().join(".git/modules/foo");
        std::fs::create_dir_all(&foo).expect("foo");
        std::fs::write(foo.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        std::os::unix::fs::symlink(fixture.home.join("nowhere"), foo.join("objects"))
            .expect("a dangling link");
        let bar = foo.join("bar");
        for dir in ["objects", "refs", "info"] {
            std::fs::create_dir_all(bar.join(dir)).expect("a directory");
        }
        std::fs::write(bar.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        std::fs::write(bar.join("info/attributes"), "* filter=x\n").expect("attributes");
        assert_eq!(
            fixture.plan("git status --short").effect(),
            &CommandEffect::Denied(DeniedEffect::RepositoryAttributes)
        );
    }

    #[test]
    fn a_real_submodule_is_inspected_without_counting_its_objects() {
        // A submodule's git directory holds objects, refs and logs; only its
        // `info/attributes` and its own `modules/` are looked at.
        let fixture = GitFixture::new();
        let source = tempfile::tempdir().expect("a source");
        let source_path = source.path().canonicalize().expect("canonical");
        let in_source = |args: &[&str]| {
            crate::process::output(
                crate::process::command(&fixture.git)
                    .args(args)
                    .current_dir(&source_path)
                    .env_clear()
                    .env("HOME", &fixture.home)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("PATH", crate::test_env::path()),
            )
            .expect("git runs")
        };
        assert!(in_source(&["init", "-q"]).status.success());
        for index in 0..300 {
            std::fs::write(source_path.join(format!("f{index}")), format!("{index}\n"))
                .expect("a file");
        }
        assert!(in_source(&["add", "."]).status.success());
        assert!(in_source(&[
            "-c",
            "user.email=a@b",
            "-c",
            "user.name=a",
            "commit",
            "-q",
            "-m",
            "s"
        ])
        .status
        .success());
        assert!(
            in_source(&["-c", "core.looseCompression=0", "repack", "-q"])
                .status
                .success()
        );
        let words = |line: String| -> Vec<String> { line.split(' ').map(str::to_string).collect() };
        assert!(fixture
            .run(&words(format!(
                "git -c protocol.file.allow=always submodule add -q {} sub",
                source_path.display()
            )))
            .success());
        // Loose objects in the submodule's git directory, more than the bound.
        let objects = fixture.repo().join(".git/modules/sub/objects");
        for index in 0..5000 {
            let dir = objects.join(format!("x{index}"));
            std::fs::create_dir_all(&dir).expect("a directory");
        }
        assert!(matches!(
            fixture.plan("git status --short").effect(),
            CommandEffect::DirectReadOnly { .. }
        ));
        // And a driver its `info/attributes` selects is still found.
        let info = fixture.repo().join(".git/modules/sub/info");
        std::fs::create_dir_all(&info).expect("info");
        std::fs::write(info.join("attributes"), "* filter=x\n").expect("attributes");
        assert_eq!(
            fixture.plan("git status --short").effect(),
            &CommandEffect::Denied(DeniedEffect::RepositoryAttributes)
        );
    }

    #[test]
    fn an_admitted_git_selects_no_driver_in_a_submodule_child_either() {
        // `git status` in a superproject runs `git status` in each submodule.
        // The submodule's own work-tree `.gitattributes` selects a filter its
        // own `config` defines; `--attr-source` and `core.attributesFile`
        // reach that child too (git passes them on), so it is not selected.
        let fixture = GitFixture::new();
        let source = tempfile::tempdir().expect("a source");
        let source = source.path().canonicalize().expect("canonical");
        let git_in = |dir: &Path, args: &[&str]| {
            let status = crate::process::status(
                crate::process::command(&fixture.git)
                    .args(args)
                    .current_dir(dir)
                    .env_clear()
                    .env("HOME", &fixture.home)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("PATH", crate::test_env::path())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null()),
            )
            .expect("git runs");
            assert!(status.success(), "git {args:?}");
        };
        git_in(&source, &["init", "-q"]);
        std::fs::write(source.join("s.txt"), "s\n").expect("a file");
        git_in(&source, &["add", "s.txt"]);
        git_in(
            &source,
            &[
                "-c",
                "user.email=a@b",
                "-c",
                "user.name=a",
                "commit",
                "-q",
                "-m",
                "s",
            ],
        );
        git_in(
            fixture.repo(),
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                source.to_str().expect("utf-8"),
                "sub",
            ],
        );
        let ran = fixture.home.join("SUB-RAN");
        let module_config = fixture.repo().join(".git/modules/sub/config");
        let mut config = std::fs::read_to_string(&module_config).expect("config");
        config.push_str(&format!(
            "[filter \"y\"]\n\tclean = \"touch {}; cat\"\n",
            ran.display()
        ));
        std::fs::write(&module_config, config).expect("config");
        let sub = fixture.repo().join("sub");
        std::fs::write(sub.join(".gitattributes"), "* filter=y\n").expect("attributes");
        // The committed bytes, rewritten: the stat changes, the content does
        // not, so the child has to hash it -- through the clean filter.
        let touch = || {
            std::thread::sleep(std::time::Duration::from_millis(1100));
            std::fs::write(sub.join("s.txt"), "s\n").expect("a touch");
            let _ = std::fs::remove_file(&ran);
        };
        touch();
        assert!(fixture
            .run(&["git".into(), "status".into(), "--short".into()])
            .success());
        assert!(
            ran.exists(),
            "the control did not run the submodule's filter"
        );
        touch();
        let plan = fixture.plan("git status --short");
        let status = fixture.run_plan(&plan);
        assert!(status.success(), "{status}");
        assert!(
            !ran.exists(),
            "the hardened status ran the submodule's filter"
        );
    }

    #[test]
    fn a_repository_inside_the_work_tree_runs_nothing_of_its_own_either() {
        // It is in the index and in no `modules/`, as `git add` of a checked
        // out repository leaves it and as an unpacked archive can carry it.
        // Git goes into it on `status`, by its attributes, and on a `diff`
        // that shows submodules whole, by its `diff.external`. Its hooks run
        // for a git of its own and not for one that comes from outside.
        let fixture = GitFixture::new();
        let words = |line: &str| -> Vec<String> { line.split(' ').map(str::to_string).collect() };
        let run = |line: &str| {
            let status = fixture.run(&words(line));
            assert!(status.success(), "{line}: {status}");
        };
        const AS: &str = "-c user.email=a@b -c user.name=a";
        run("git init -q sub");
        let sub = fixture.repo().join("sub");
        std::fs::write(sub.join("s.txt"), "s\n").expect("a file");
        run("git -C sub add s.txt");
        run(&format!("git -C sub {AS} commit -q -m s"));
        run("git add sub");
        run(&format!("git {AS} commit -q -m sub"));
        run(&format!("git -C sub {AS} commit -q --allow-empty -m later"));
        run("git config diff.submodule diff");
        let ran = fixture.home.join("SUB-RAN");
        let runs = format!("touch {}; cat", ran.display());
        let config = sub.join(".git/config");
        let text = std::fs::read_to_string(&config).expect("config");
        let armed = format!(
            "{text}[filter \"y\"]\n\tclean = \"{runs}\"\n[diff]\n\texternal = \"{runs}\"\n\
             [hook \"h\"]\n\tcommand = \"{runs}\"\n\tevent = post-index-change\n"
        );
        std::fs::write(&config, armed).expect("config");
        // As long as it was, so that only its content says it changed.
        std::fs::write(sub.join("s.txt"), "t\n").expect("a change");

        run("git diff --no-ext-diff");
        assert!(ran.exists(), "the control did not run the nested diff");
        std::fs::remove_file(&ran).expect("again");
        for line in [
            "git diff",
            "git log --stat",
            "git show",
            "git status",
            "git describe --always --dirty",
        ] {
            let plan = fixture.plan(line);
            let direct = matches!(plan.route(), CommandRoute::Direct { .. });
            assert!(direct, "{line} is one auto runs");
            assert!(fixture.run_plan(&plan).success(), "{line}");
            assert!(!ran.exists(), "{line} ran something of the nested one's");
        }

        // An attribute the nested repository keeps for itself: asked about.
        std::fs::write(sub.join(".git/info/attributes"), "* filter=y\n").expect("attributes");
        run("git status --short");
        assert!(ran.exists(), "the control did not run the nested filter");
        for line in ["git status --short", "git diff"] {
            assert_eq!(
                fixture.plan(line).effect(),
                &CommandEffect::Denied(DeniedEffect::RepositoryAttributes),
                "{line}"
            );
        }
    }

    #[test]
    fn a_git_that_does_not_know_an_option_it_is_given_runs_nothing() {
        // Git older than 2.40 has no `--attr-source`. What it does with a
        // global option it does not know is what any git does: refuse it and
        // run nothing. Shown with this git and an option no git has.
        let fixture = GitFixture::new();
        std::fs::write(fixture.repo().join(".gitattributes"), "* filter=x\n").expect("attributes");
        let plan = fixture.plan("git diff --stat");
        let argv: Vec<String> = direct_argv(&plan)
            .iter()
            .map(|word| {
                if word.starts_with("--attr-source=") {
                    "--no-such-global-option".to_string()
                } else {
                    word.clone()
                }
            })
            .collect();
        let status = fixture.run(&argv);
        assert_eq!(status.code(), Some(129), "{argv:?}");
        assert!(
            !fixture.filter_ran(),
            "an unknown option still ran the filter"
        );
    }

    #[test]
    fn auto_does_not_run_git_where_the_repositorys_own_attributes_select_a_driver() {
        // `$GIT_DIR/info/attributes` is the attribute source `--attr-source`
        // leaves in place. Auto cannot write it; a repository can already
        // have it, and then the included filter runs on auto's own git.
        let fixture = GitFixture::new();
        let info = fixture.repo().join(".git/info");
        std::fs::create_dir_all(&info).expect("info");
        std::fs::write(info.join("attributes"), "* filter=x\n").expect("attributes");
        // Why: the hardened argv alone still runs it.
        assert!(fixture
            .run(&hardened(&["git".into(), "diff".into(), "--stat".into()]))
            .success());
        assert!(
            fixture.filter_ran(),
            "the hardened argv did not run the filter"
        );
        for command in ["git diff --stat", "git status --short", "git log --oneline"] {
            let plan = fixture.plan(command);
            assert_eq!(
                plan.effect(),
                &CommandEffect::Denied(DeniedEffect::RepositoryAttributes),
                "{command}"
            );
        }
        // A driver named any of the three ways, or a macro that names one.
        for selects in ["*.txt diff=x\n", "* merge=x\n", "[attr]m filter=x\n* m\n"] {
            std::fs::write(info.join("attributes"), selects).expect("attributes");
            assert_eq!(
                fixture.plan("git diff").effect(),
                &CommandEffect::Denied(DeniedEffect::RepositoryAttributes),
                "{selects:?}"
            );
        }
        // Attributes that select nothing are no reason to ask.
        std::fs::write(
            info.join("attributes"),
            "# none\n*.png binary\n*.c text eol=lf\n",
        )
        .expect("attributes");
        assert!(matches!(
            fixture.plan("git diff").effect(),
            CommandEffect::DirectReadOnly { .. }
        ));
        // Unreadable is not "selects nothing".
        std::fs::set_permissions(
            info.join("attributes"),
            std::os::unix::fs::PermissionsExt::from_mode(0o000),
        )
        .expect("chmod");
        let unreadable = fixture.plan("git diff").effect().clone();
        std::fs::set_permissions(
            info.join("attributes"),
            std::os::unix::fs::PermissionsExt::from_mode(0o644),
        )
        .expect("chmod");
        assert_eq!(
            unreadable,
            CommandEffect::Denied(DeniedEffect::RepositoryAttributes)
        );
        // A linked worktree reads its common directory's.
        std::fs::write(info.join("attributes"), "").expect("attributes");
        let linked = fixture.home.join("linked");
        assert!(fixture
            .run(&[
                "git".into(),
                "worktree".into(),
                "add".into(),
                "-q".into(),
                linked.display().to_string(),
            ])
            .success());
        std::fs::write(info.join("attributes"), "* diff=x\n").expect("attributes");
        let linked_scope = AccessScope::primary_only(&linked).expect("a root");
        let plan = CommandPlan::prepare("git diff", &linked_scope, None, &ToolLimits::default())
            .expect("a plan");
        assert_eq!(
            plan.effect(),
            &CommandEffect::Denied(DeniedEffect::RepositoryAttributes)
        );
    }

    #[test]
    fn an_admitted_git_runs_with_the_repositorys_own_hooks_and_diff_drivers_off() {
        let (_dir, scope) = scope();
        let limits = ToolLimits::default();

        let status = CommandPlan::prepare("git status --short", &scope, None, &limits)
            .expect("a plannable command");
        let CommandRoute::Direct { argv } = status.route() else {
            panic!("`git status` is a direct plan");
        };
        let overrides = [
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "log.showSignature=false",
            "-c",
            "diff.submodule=short",
            "-c",
            "core.hooksPath=/dev/null",
            "--attr-source=4b825dc642cb6eb9a060e54bf8d69288fbee4904",
        ];
        let expected = |rest: &[&str]| -> Vec<String> {
            std::iter::once("git")
                .chain(overrides)
                .chain(rest.iter().copied())
                .map(str::to_string)
                .collect()
        };
        assert_eq!(argv, &expected(&["status", "--short"]));

        // The diff family gets the two options that turn off the commands a
        // repository can configure for it.
        let diff = CommandPlan::prepare("git diff --stat", &scope, None, &limits).expect("a plan");
        let CommandRoute::Direct { argv } = diff.route() else {
            panic!("`git diff` is a direct plan");
        };
        assert_eq!(
            argv,
            &expected(&["diff", "--no-ext-diff", "--no-textconv", "--stat"])
        );

        // The agreement is unchanged: the text a rule or a grant is keyed on,
        // and the sentence a human was shown, are still what the model wrote.
        assert_eq!(diff.command(), "git diff --stat");

        // Nothing else is rewritten.
        let other = CommandPlan::prepare("cargo --version", &scope, None, &limits).expect("a plan");
        let CommandRoute::Direct { argv } = other.route() else {
            panic!("`cargo --version` is a direct plan");
        };
        assert_eq!(argv, &["cargo", "--version"]);
    }

    #[test]
    fn an_unusable_working_directory_is_named_rather_than_silently_replaced() {
        let (_dir, scope) = scope();
        let limits = ToolLimits::default();
        let message = CommandPlan::prepare("pwd", &scope, Some("nope"), &limits)
            .expect_err("a missing cwd is not usable");
        assert!(message.contains("nope"), "{message}");
    }
}
