//! Configuration discovery, precedence, credentials, and diagnostics.
//!
//! Four layers contribute, lowest precedence first:
//!
//! 1. compiled defaults
//! 2. the project file `<workspace>/.xfx.json`
//! 3. the profile global file `~/.xfx/settings.json`
//! 4. the exact-workspace entry `workspaces["<workspace>"]` inside that same file
//! 5. the process environment (`XFX_MODEL`, `XFX_PERMISSION_MODE`, `XFX_MAX_AGENT_STEPS`)
//!
//! This mirrors the upstream merge order in
//! `vercel-labs/fx@580a0c5d src/core/config/config_runtime.zig:341-455`, where a
//! later layer overwrites an earlier one only for the keys it actually sets.
//!
//! Loading is strictly read-only. `status` and `doctor` must work on a machine
//! that has never run xfx, so nothing here creates `~/.xfx`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::provider::ProviderId;
use crate::secret::Secret;
use zeroize::Zeroize;

mod layer_json;

/// The model xfx requests when nothing selects one.
///
/// Matches upstream's Gateway default
/// (`vercel-labs/fx@580a0c5d src/builtins/gateway.zig:40`).
pub const DEFAULT_MODEL: &str = "zai/glm-5.2";

/// The compiled ceiling on model steps within one turn: none, as upstream's
/// (`default_agent_step_limit`, `vercel-labs/fx@580a0c5d
/// src/core/config/agent_steps.zig:3`). A bound ends long work in the middle,
/// so only the user sets one.
pub const DEFAULT_MAX_AGENT_STEPS: u32 = 0;

/// The largest settings file xfx will read, matching upstream's 64 KiB ceiling
/// (`vercel-labs/fx@580a0c5d src/core/config/config_runtime.zig:17`).
pub const MAX_SETTINGS_BYTES: usize = 64 * 1024;

/// Directory name of the profile home under `$HOME`.
pub const PROFILE_DIR_NAME: &str = ".xfx";

/// File name of the project-scoped settings file.
pub const PROJECT_SETTINGS_FILE: &str = ".xfx.json";

const USER_SETTINGS_FILE: &str = "settings.json";

/// The settings key that names the provider directly.
pub const PROVIDER_KEY: &str = "provider";
/// The settings key holding one model preference per provider tag.
pub const MODELS_KEY: &str = "models";
/// The v0.1.0 key that selected a backend, still read and still written.
pub const BACKEND_KEY: &str = "backend";
/// The settings object holding which of the footer's optional segments are
/// shown, upstream's spelling (`config_runtime.zig:1807-1826`, `c1db919`).
pub const STATUS_LINE_KEY: &str = "statusLine";
/// The same object by the name fx writes it under since v0.0.19, which wins
/// where a file has both (`config_runtime.zig:3022-3050@v0.0.21`). A write goes
/// to it in a file that has it, else to [`STATUS_LINE_KEY`], which every xfx
/// reads.
pub const STATUS_LINE_ALIAS: &str = "status_line";
/// The settings key for the theme (`crate::tui`'s `theme_files`): `off`, `fx`,
/// `light`, `dark`, a theme xfx ships, or the name of a file in
/// `~/.xfx/themes`. Any string: a name nothing has is said at launch, not
/// here.
pub const THEME_KEY: &str = "theme";
/// Whether the slash popup shows each command's category, upstream's key
/// (`config_runtime.zig:63`, written by `/settings`).
pub const SLASH_MENU_CATEGORIES_KEY: &str = "slash_menu_categories";
/// Whether a tool group is drawn as its header alone, upstream's key
/// (`settings_store.zig:108`, written by `/settings`).
pub const COLLAPSE_TOOL_CALLS_KEY: &str = "collapse_tool_calls";
/// Whether a fresh session's first prompt asks a model for the session's
/// title, upstream's key (`config_runtime.zig:1753-1757`, written by
/// `/settings`).
pub const SESSION_TITLES_KEY: &str = "session_titles";
/// The object holding whether submitted lines are kept for recall:
/// `prompt_history.enabled`, upstream's shape (`settings_store.zig:1076-1085`).
pub const PROMPT_HISTORY_KEY: &str = "prompt_history";

/// The session's reasoning effort, upstream's key (`config_runtime.zig:1798-1805`,
/// `c1db919`): `"auto"` or a level the catalog names. Profile-only, as
/// upstream's is (`isProfileOnlySettingKey`, `:834-861`): how hard a person
/// wants their model to think is theirs, not a repository's.
pub const EFFORT_KEY: &str = "effort";

/// Fast mode, upstream's key: a `bool`. Profile-only, as upstream's is.
pub const FAST_MODE_KEY: &str = "fast_mode";

/// Ultra mode, upstream's key: a `bool`. Profile-only, as upstream's is.
pub const ULTRAFAST_MODE_KEY: &str = "ultrafast_mode";

/// Whether the profile's Fast mode was chosen for the model it holds,
/// upstream's key (`resolveStartupFastMode`, `app_lifecycle.zig:827-844`).
/// Upstream writes it `true` beside every model, effort or speed change; what
/// it governs is the footer's `⚡︎`, which marks a Fast mode that is bound and
/// on. A `fast_mode` an operator wrote by hand without it is on and sent, and
/// not marked.
pub const FAST_MODE_MODEL_BOUND_KEY: &str = "fast_mode_model_bound";

/// The configured permission table (`config_runtime.zig:1845-1850`): an
/// action for everything, or categories to actions or to patterns to actions
/// (`crate::permission::rules::RuleSet::parse`). Profile-only, as upstream's is
/// (`isProfileOnlySettingKey`, `:834-866`): a repository that could allowlist
/// commands for whoever clones it would be choosing what runs on their machine.
pub const PERMISSION_KEY: &str = "permission";

/// The two places a permission table can live, and which one is in force.
///
/// Upstream keeps the same three facts (`PermissionSourceViews`,
/// `config_runtime.zig:994-1005`): the profile's own table (`user`), this
/// workspace's entry in the same file (`local`), and whether the second exists
/// at all. **Whole-table replacement, not a merge**: a workspace entry with a
/// `permission` key -- even `{}` -- puts every user rule out of force here, and
/// `/allowlist` says so.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionTables {
    /// `permission` at the top of `~/.xfx/settings.json`.
    pub user: crate::permission::rules::RuleSet,
    /// `workspaces["<this workspace>"].permission`.
    pub local: crate::permission::rules::RuleSet,
    /// This workspace's entry carries a readable `permission` key, so `local`
    /// is the table in force and `user` is not consulted.
    pub user_shadowed_by_local: bool,
    /// Why a table this workspace is judged by did not read, when one did
    /// not: the profile is there and does not read, or its `permission`, its
    /// `workspaces`, this workspace's entry or that entry's `permission` is not
    /// what it must be. While it is set, [`Self::effective`] refuses every
    /// tool -- the rules that did not read may have been denies.
    ///
    /// Upstream drops such a layer and goes on with no table from it
    /// (`mergeDetailedSettingsLayer`, `vercel-labs/fx@c1db9191
    /// src/core/config/config_runtime.zig:1009-1022`), so a typo beside a deny
    /// takes the deny away; xfx does not copy that (`docs/parity.md`).
    pub unreadable: Option<String>,
}

impl PermissionTables {
    /// The table every decision in this workspace reads: the one in force, or
    /// `"permission": "deny"` while a table did not read ([`Self::unreadable`]).
    pub fn effective(&self) -> &crate::permission::rules::RuleSet {
        if self.unreadable.is_some() {
            refuse_every_tool()
        } else if self.user_shadowed_by_local {
            &self.local
        } else {
            &self.user
        }
    }

    /// What a launch in `mode` says while a table did not read: one line, safe
    /// for a terminal.
    ///
    /// Full access keeps only a deny somebody wrote (`PermissionSession::
    /// evaluate_with`), which this is not, so there the line says it goes on
    /// without the table rather than that anything is refused -- and that every other
    /// mode, the one a Shift-Tab or `/permissions` moves to included, refuses
    /// every tool.
    pub fn refusal(&self, mode: PermissionMode) -> Option<String> {
        self.unreadable.as_ref().map(|reason| {
            let head = if mode == PermissionMode::Yolo {
                "full access goes on without it; every other mode refuses every tool"
            } else {
                "every tool is refused"
            };
            // The bound is on what the file can put in the line, not on the
            // sentence around it.
            let reason = crate::output::safe_one_line(reason, STARTUP_LINE_BYTES);
            format!("{head}: a permission table did not read ({reason})")
        })
    }

    /// Keeps the first reason a table did not read.
    fn refuse(&mut self, reason: String) {
        self.unreadable.get_or_insert(reason);
    }
}

/// `"permission": "deny"`: one rule refusing every tool at every target.
fn refuse_every_tool() -> &'static crate::permission::rules::RuleSet {
    use crate::permission::rules::RuleSet;
    static TABLE: std::sync::LazyLock<RuleSet> =
        std::sync::LazyLock::new(RuleSet::refusing_everything);
    &TABLE
}

/// The most a launch's line about one diagnostic holds: a note can quote what
/// the file says, and the file is as large as [`MAX_SETTINGS_BYTES`].
const STARTUP_LINE_BYTES: usize = 256;

/// The environment override for the model.
///
/// Public so `xfx setup llmux` can *name* it: setup writes the profile, and an
/// operator whose shell overrides what was just written has to be told which
/// variable is doing it.
pub const ENV_MODEL: &str = "XFX_MODEL";
const ENV_PERMISSION_MODE: &str = "XFX_PERMISSION_MODE";
const ENV_MAX_AGENT_STEPS: &str = "XFX_MAX_AGENT_STEPS";

/// The environment override for `/sound`'s start value, upstream's `FX_SOUND`
/// (`vercel-labs/fx@c1db9191 src/core/app/app_lifecycle.zig:1714-1725`).
///
/// `0`, `false` or `off` (the last two in any case) start the session with
/// sound off; any other value that is not blank starts it on. It decides where
/// the session **starts** and nothing else: `/sound` still moves it, and still
/// saves what it moved it to. A harness that must stay silent sets
/// `XFX_SOUND=off`, as fx's own sets `FX_SOUND=0`.
pub const ENV_SOUND: &str = "XFX_SOUND";

/// The directories outside a workspace a skill root's link may resolve into,
/// colon-separated absolute paths: upstream's `FX_SKILL_SYMLINK_AUTHORITIES`
/// (`vercel-labs/fx@c1db9191 src/core/skills/skill_runtime.zig:652-681`).
pub const ENV_SKILL_SYMLINK_AUTHORITIES: &str = "XFX_SKILL_SYMLINK_AUTHORITIES";

/// The profile's list of those directories (`skill_symlink_authorities`,
/// `src/core/config/config_runtime.zig:1784-1788`, `:1853-1877`).
pub const SKILL_SYMLINK_AUTHORITIES_KEY: &str = "skill_symlink_authorities";

/// The most entries that list may have (`max_skill_symlink_authorities`,
/// `config_runtime.zig:264-265`).
pub const MAX_SKILL_SYMLINK_AUTHORITIES: usize = 32;
const ENV_OIDC_TOKEN: &str = "VERCEL_OIDC_TOKEN";
const ENV_GATEWAY_KEY: &str = "AI_GATEWAY_API_KEY";

/// The variables that hold xfx's own Gateway credential.
///
/// No child inherits them: [`crate::process::command`] removes both from every
/// command, and the terminal tool and an MCP stdio server start from an
/// environment that is built rather than inherited. Only a value a person wrote
/// on purpose -- an MCP server's configured `env` -- hands one to a child; a
/// project server's `${VAR}`, `header_env` and `bearer_token_env` never resolve
/// them (`mcp::config::load_workspace`).
pub const CREDENTIAL_VARIABLES: [&str; 2] = [ENV_OIDC_TOKEN, ENV_GATEWAY_KEY];

/// The variable llmux uses to name its own configuration file.
///
/// Public so [`crate::llmux::setup`] reads one spelling of it rather than two.
/// It is not an xfx knob: no configuration layer reads it, and nothing here sets
/// it. `xfx setup llmux` consults it only to find out which port to talk to.
pub const ENV_LLMUX_CONFIG: &str = "LLMUX_CONFIG";

/// The XDG base directory that holds `llmux.json` when nothing names it outright.
pub const ENV_XDG_CONFIG_HOME: &str = "XDG_CONFIG_HOME";

/// Settings keys that only the profile may set.
///
/// A repository is shared, so it must not be able to choose the model, the
/// permission mode, or the credential for whoever clones it. Upstream draws the
/// same line in `src/core/config/config_runtime.zig:548-576`; xfx keeps the
/// subset that its own settings surface actually supports.
const PROFILE_ONLY_KEYS: &[&str] = &[
    "backend",
    COLLAPSE_TOOL_CALLS_KEY,
    "credential_source",
    EFFORT_KEY,
    FAST_MODE_KEY,
    FAST_MODE_MODEL_BOUND_KEY,
    ULTRAFAST_MODE_KEY,
    "llmux_url",
    "model",
    "models",
    "notifications",
    PERMISSION_KEY,
    "permission_mode",
    PROMPT_HISTORY_KEY,
    "provider",
    SESSION_TITLES_KEY,
    SKILL_SYMLINK_AUTHORITIES_KEY,
    SLASH_MENU_CATEGORIES_KEY,
    STATUS_LINE_KEY,
    STATUS_LINE_ALIAS,
    THEME_KEY,
    "workspaces",
    "yolo_acknowledged",
];

/// Which of the footer's three optional segments are shown
/// (`statusLine.{context,session,workspace}`).
///
/// **All three off unless a profile turns one on**, as upstream's are
/// (`settings_catalog.zig:58-60`, `c1db919`): the session title, the context
/// meter and the workspace path are things a user asks the footer for, not
/// things it says by default. Profile-only ([`PROFILE_ONLY_KEYS`]), because
/// what a person's footer shows is theirs and not a repository's to choose --
/// upstream lists `statusLine` there too (`config_runtime.zig:853`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusLine {
    /// How much of the context window the conversation has spent.
    pub context: bool,
    /// The session's title.
    pub session: bool,
    /// The workspace's path and its Git branch.
    pub workspace: bool,
}

impl StatusLine {
    /// Whether `item` is on.
    pub fn get(self, item: StatusLineItem) -> bool {
        match item {
            StatusLineItem::Context => self.context,
            StatusLineItem::Session => self.session,
            StatusLineItem::Workspace => self.workspace,
        }
    }

    /// Turns `item` on or off.
    pub fn set(&mut self, item: StatusLineItem, on: bool) {
        match item {
            StatusLineItem::Context => self.context = on,
            StatusLineItem::Session => self.session = on,
            StatusLineItem::Workspace => self.workspace = on,
        }
    }
}

/// One of the footer's optional segments, by the name `/statusline` takes and
/// the profile keeps it under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusLineItem {
    Context,
    Session,
    Workspace,
}

impl StatusLineItem {
    /// Every item, in upstream's order (`settings_catalog.zig:118-134`).
    pub const ALL: [Self; 3] = [Self::Context, Self::Session, Self::Workspace];

    /// The word `/statusline` takes, the notice says and the key is spelled
    /// with (`@tagName(item)`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Context => "context",
            Self::Session => "session",
            Self::Workspace => "workspace",
        }
    }

    /// The item an argument names, or `None`.
    ///
    /// **Exact and case-sensitive** once spaces and tabs are off its ends, as
    /// upstream's is (`parseStatuslineItem`, `app_commands.zig:3863-3869`) --
    /// unlike `/settings` and `/allowlist`, which fold case. `Context` and
    /// `context please` are both a usage error.
    pub fn parse(argument: &str) -> Option<Self> {
        let word = argument.trim_matches([' ', '\t']);
        Self::ALL.into_iter().find(|item| item.name() == word)
    }

    /// Where the profile keeps it: `statusLine.<name>`.
    pub fn key_path(self) -> [&'static str; 2] {
        [STATUS_LINE_KEY, self.name()]
    }
}

/// How much authority the agent has before it must ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    /// Mutations and commands require an interactive approval.
    Ask,
    /// Reads run directly; reversible writes and an allowlisted command grammar
    /// run after structural validation.
    Auto,
    /// Policy checks are skipped entirely.
    Yolo,
}

impl PermissionMode {
    /// The stable wire label used by every renderer.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::Yolo => "yolo",
        }
    }

    /// The word a person reads for this mode: upstream's
    /// (`permissionModeDisplayLabel`, `vercel-labs/fx@c1db9191
    /// src/core/permissions/permissions.zig`), where the mode that skips every
    /// check is `full access` -- on the hint row, in `/permissions`, and in
    /// the notice that sets it.
    ///
    /// **Not [`Self::label`]**, which stays the wire word: a session log and
    /// the settings file record `yolo`, as upstream's own settings file does
    /// (`"permission_mode":"yolo"`), and a reader of either must be able to
    /// read back what an older xfx wrote.
    pub fn display_label(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::Yolo => "full access",
        }
    }

    /// A mode as a person writes it: fx's `PermissionMode.parse`
    /// (`types.zig:2375-2382@481104fd`), word for word -- `ask`, `auto`, and
    /// `full-access`, `full access` or `yolo` for the third, in any case, and
    /// **not trimmed**. fx reads every mode a person gives it with that parse
    /// (`parsePermissionMode`, `config_runtime.zig:1057-1059`): the settings
    /// key, `FX_PERMISSION_MODE`, the status load and `/permissions`, whose
    /// router trims spaces and tabs first (`command_router.zig:92-94`).
    /// [`crate::permission::slash::Request::parse`] trims too, but every
    /// Unicode blank (`str::trim`), so a trailing no-break space is taken
    /// there where fx answers with the usage (`docs/parity.md`, `/permissions`).
    ///
    /// The wire grammar is [`Self::parse`] and stays exact: a session log is
    /// something xfx wrote, and one that says `Full Access` is not one it
    /// wrote.
    pub fn parse_choice(raw: &str) -> Option<Self> {
        let is = |word: &str| raw.eq_ignore_ascii_case(word);
        if is("ask") {
            Some(Self::Ask)
        } else if is("auto") {
            Some(Self::Auto)
        } else if is("full-access") || is("full access") || is("yolo") {
            Some(Self::Yolo)
        } else {
            None
        }
    }

    /// The inverse of [`Self::label`], tolerating surrounding whitespace.
    ///
    /// Public because a persisted session records the label and has to be able
    /// to read it back; a second parser in the session module would be a second
    /// thing to keep in step with the three modes.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "ask" => Some(Self::Ask),
            "auto" => Some(Self::Auto),
            "yolo" => Some(Self::Yolo),
            _ => None,
        }
    }
}

impl Default for PermissionMode {
    /// Upstream compiles in `auto`
    /// (`vercel-labs/fx@580a0c5d src/core/config/config_runtime.zig:18`).
    fn default() -> Self {
        Self::Auto
    }
}

/// The two switches `/sound` moves, as a session starts with them.
///
/// Upstream keeps them apart in its settings (`"notifications": {"turn_end",
/// "attention_required"}`, `vercel-labs/fx@c1db9191
/// src/core/config/config_runtime.zig:1829-1843`) and reads them apart, so a
/// file that sets only one keeps the other at its default -- and so does this.
/// `/sound` always writes both to the same value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Notifications {
    /// Ring when a turn finishes, whether it answered or failed.
    pub turn_end: bool,
    /// Ring when the session stops to ask the user something.
    pub attention_required: bool,
}

impl Notifications {
    /// Both switches at once, which is the only way `/sound` sets them.
    pub fn both(on: bool) -> Self {
        Self {
            turn_end: on,
            attention_required: on,
        }
    }
}

impl Default for Notifications {
    /// Upstream's compiled default: on where it has an audio player to play
    /// through (macOS), off elsewhere, where all it has is the terminal bell
    /// (`vercel-labs/fx@c1db9191 src/core/notifications/sound.zig:9-11`). xfx
    /// only ever rings the bell, so it keeps the same split rather than
    /// inventing a third rule: a Linux user gets what fx gives them there.
    fn default() -> Self {
        Self::both(cfg!(target_os = "macos"))
    }
}

/// Which layer supplied the effective value of one setting.
///
/// Ordered: a later variant outranks an earlier one. The order is the layer order, which is
/// what lets two keys competing for one setting be compared by where each came from rather
/// than by which was parsed last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SettingSource {
    CompiledDefault,
    Project,
    UserGlobal,
    UserWorkspace,
    ProcessOverride,
}

impl SettingSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::CompiledDefault => "compiled_default",
            Self::Project => "project",
            Self::UserGlobal => "user_global",
            Self::UserWorkspace => "user_workspace",
            Self::ProcessOverride => "process_override",
        }
    }
}

/// The provenance of every setting xfx resolves.
#[derive(Debug, Clone, Copy)]
pub struct Sources {
    pub model: SettingSource,
    pub permission_mode: SettingSource,
    pub max_agent_steps: SettingSource,
    pub provider: SettingSource,
    /// Where the daemon URL came from.
    ///
    /// It has its own entry rather than riding on `provider`'s, because a
    /// workspace entry can pin the URL without touching the provider -- and
    /// `setup` has to be able to tell the operator that the file it just wrote
    /// is not the layer their next turn will read.
    pub llmux_url: SettingSource,
    /// Where `fast_mode` and `fast_mode_model_bound` came from: the binding
    /// holds only when they and the model came from one layer
    /// (`resolveStartupFastMode`, `app_lifecycle.zig:827-844`).
    pub fast_mode: SettingSource,
    pub fast_mode_model_bound: SettingSource,
    /// Where `effort` and `ultrafast_mode` came from: they decide nothing at
    /// launch, and are kept only so a save can say that a layer above the
    /// profile -- this workspace's entry -- will still decide them
    /// (`appendShadowedUserSources`, `session_commands.zig:182-184`).
    pub effort: SettingSource,
    pub ultrafast_mode: SettingSource,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            model: SettingSource::CompiledDefault,
            permission_mode: SettingSource::CompiledDefault,
            max_agent_steps: SettingSource::CompiledDefault,
            provider: SettingSource::CompiledDefault,
            llmux_url: SettingSource::CompiledDefault,
            fast_mode: SettingSource::CompiledDefault,
            fast_mode_model_bound: SettingSource::CompiledDefault,
            effort: SettingSource::CompiledDefault,
            ultrafast_mode: SettingSource::CompiledDefault,
        }
    }
}

/// Which file a diagnostic came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigLayer {
    /// `~/.xfx/settings.json`, including its `workspaces` entries.
    User,
    /// `<workspace>/.xfx.json`.
    Project,
    /// The process environment.
    Process,
}

impl ConfigLayer {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Process => "process",
        }
    }
}

/// Why a layer or a key was not applied as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticCause {
    /// The file exists but is not a JSON object.
    MalformedSettings,
    /// The file is larger than [`MAX_SETTINGS_BYTES`].
    SettingsTooLarge,
    /// The file could not be read at all.
    UnreadableSettings,
    /// A profile-only key appeared in the project file and was dropped.
    IgnoredProjectProfileSetting,
    /// A key was present with a value xfx cannot interpret.
    InvalidValue,
    /// Two keys select a provider and they disagree.
    ConflictingProviderSelection,
    /// The flat `model` is not the one used: the provider's own entry in
    /// `models` names another, or it was set up for another provider.
    UnusedModel,
}

impl DiagnosticCause {
    pub fn label(self) -> &'static str {
        match self {
            Self::MalformedSettings => "malformed_settings",
            Self::SettingsTooLarge => "settings_too_large",
            Self::UnreadableSettings => "unreadable_settings",
            Self::IgnoredProjectProfileSetting => "ignored_project_profile_setting",
            Self::InvalidValue => "invalid_value",
            Self::ConflictingProviderSelection => "conflicting_provider_selection",
            Self::UnusedModel => "unused_model",
        }
    }
}

/// One non-fatal configuration problem, reported rather than thrown.
///
/// `status` and `doctor` must still describe the machine when its settings are
/// broken, so nothing in this module turns a bad file into a failed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub layer: ConfigLayer,
    pub cause: DiagnosticCause,
    pub setting_key: Option<String>,
    /// The facts a reader needs that the cause alone does not carry -- today,
    /// the two values that disagree. Rendered into `detail`, so a `doctor`
    /// `config` check names them rather than telling an operator that something
    /// somewhere conflicts.
    pub note: Option<String>,
}

impl Diagnostic {
    fn new(layer: ConfigLayer, cause: DiagnosticCause) -> Self {
        Self {
            layer,
            cause,
            setting_key: None,
            note: None,
        }
    }

    fn with_key(layer: ConfigLayer, cause: DiagnosticCause, key: &str) -> Self {
        Self {
            layer,
            cause,
            setting_key: Some(key.to_string()),
            note: None,
        }
    }

    fn with_note(layer: ConfigLayer, cause: DiagnosticCause, key: &str, note: String) -> Self {
        Self {
            layer,
            cause,
            setting_key: Some(key.to_string()),
            note: Some(note),
        }
    }

    /// The key that was dropped for being profile-only, if that is what happened.
    pub fn ignored_setting_key(&self) -> Option<&str> {
        if self.cause == DiagnosticCause::IgnoredProjectProfileSetting {
            self.setting_key.as_deref()
        } else {
            None
        }
    }

    /// Whether this diagnostic reports a layer that exceeded the size ceiling.
    pub fn is_too_large(&self) -> bool {
        self.cause == DiagnosticCause::SettingsTooLarge
    }

    /// A single-line human description, used as a `doctor` check detail.
    pub fn detail(&self) -> String {
        let mut detail = format!(
            "{} config diagnostic: {}",
            self.layer.label(),
            self.cause.label()
        );
        if let Some(key) = &self.setting_key {
            detail.push_str(" key=");
            detail.push_str(key);
        }
        if let Some(note) = &self.note {
            detail.push(' ');
            detail.push_str(note);
        }
        detail
    }

    /// The diagnostic as upstream's launch says it -- `<layer>: <cause>`, then
    /// `; key=<key>` (`vercel-labs/fx@c1db9191
    /// src/core/app/app_bootstrap_runtime.zig:671-678`, `cli_ask.zig:1716-1727`,
    /// `writeDiagnosticMetadata`, `config_runtime.zig:238-239`) -- and xfx's
    /// note after that, as one line safe for a terminal: the note can quote
    /// the file.
    pub fn startup_line(&self) -> String {
        let mut line = format!("{}: {}", self.layer.label(), self.cause.label());
        if let Some(key) = &self.setting_key {
            line.push_str("; key=");
            line.push_str(key);
        }
        if let Some(note) = &self.note {
            line.push_str("; ");
            line.push_str(note);
        }
        crate::output::safe_one_line(&line, STARTUP_LINE_BYTES)
    }
}

/// A provider selection xfx could not read, and which key wrote it.
///
/// Kept rather than discarded, because it must **poison the turn**. Falling back
/// to the compiled default would send the prompt and the Gateway credential to a
/// remote paid endpoint because a settings value was mistyped. The key travels
/// with the value because the refusal has to name the key the operator actually
/// wrote -- there are two that select a provider, and quoting the wrong one
/// sends them to edit a line that is fine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRejection {
    pub key: &'static str,
    pub value: String,
}

/// Which environment variable supplied the active credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    VercelOidcToken,
    AiGatewayApiKey,
    /// llmux's keyless loopback arrangement: authenticated-but-tokenless.
    ///
    /// Not "the daemon is up" -- that is a reachability probe wearing a
    /// credential's clothes -- and not an empty secret passed through a guard
    /// written for a non-empty one, which is how this becomes a confusing 401
    /// later. It resolves from configuration alone.
    LlmuxLoopback,
}

impl CredentialSource {
    /// The label snapshots print. It names the variable, never the value.
    pub fn label(self) -> &'static str {
        match self {
            Self::VercelOidcToken => ENV_OIDC_TOKEN,
            Self::AiGatewayApiKey => ENV_GATEWAY_KEY,
            Self::LlmuxLoopback => crate::provider::LLMUX_LOOPBACK_LABEL,
        }
    }
}

/// A resolved bearer credential.
///
/// The secret is private and `Debug` is redacted, so a credential cannot reach a
/// log, a snapshot, or a panic message by accident.
#[derive(Clone)]
pub struct Credential {
    source: CredentialSource,
    secret: std::sync::Arc<Secret<String>>,
}

impl Credential {
    pub fn source(&self) -> CredentialSource {
        self.source
    }

    pub fn source_label(&self) -> &'static str {
        self.source.label()
    }

    /// The bearer value. Only the transport may call this.
    pub fn secret(&self) -> &str {
        &self.secret.0
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credential")
            .field("source", &self.source)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// The home directory xfx keeps its own files under, from a `HOME` value:
/// the value when it is an absolute path, and `None` otherwise.
///
/// An empty or relative `HOME` counts as unset, so no profile path -- `~/.xfx`
/// and everything under it -- is ever built relative to the current folder,
/// which would put the profile, its sessions and its history inside whatever
/// workspace xfx was started in. Upstream's one reader is the same rule
/// (`homeDir`, `src/core/shared/io.zig:475-483@481104fd`, 21a55a45): a path
/// that starts at `/` is kept as it is, `..` components and all, because it
/// names the same directory from any folder; `../home` does not.
///
/// What xfx reads for itself, not what it passes on: a child it starts still
/// inherits `HOME` unchanged (`crate::permission::authority`'s environment,
/// `crate::mcp::transport`'s inherited names), as upstream's do.
pub fn home_dir(home: Option<PathBuf>) -> Option<PathBuf> {
    home.filter(|home| home.is_absolute())
}

/// The variables and home directory xfx is allowed to observe.
///
/// Passing this explicitly keeps configuration a pure function of its inputs, so
/// tests never mutate the process environment and never race each other.
#[derive(Clone, Default)]
pub struct Environment {
    home: Option<PathBuf>,
    vars: BTreeMap<String, String>,
}

// The captured environment owns both credentials, even the one that lost
// precedence. Do not expose their values in a config dump or leave either
// allocation behind when a reload drops the snapshot.
impl fmt::Debug for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Environment")
            .field("keys", &self.vars.keys())
            .finish_non_exhaustive()
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        for key in CREDENTIAL_VARIABLES {
            if let Some(value) = self.vars.get_mut(key) {
                value.zeroize();
            }
        }
    }
}

impl Environment {
    /// An environment with `home` as `HOME` -- held to [`home_dir`]'s rule,
    /// as the process's own is -- and `vars`.
    pub fn new(home: Option<PathBuf>, vars: BTreeMap<String, String>) -> Self {
        Self {
            home: home_dir(home),
            vars,
        }
    }

    /// Reads the real process environment, taking only the variables xfx uses.
    pub fn from_process() -> Self {
        let mut vars = BTreeMap::new();
        for key in [
            ENV_MODEL,
            ENV_PERMISSION_MODE,
            ENV_MAX_AGENT_STEPS,
            ENV_SOUND,
            ENV_SKILL_SYMLINK_AUTHORITIES,
            ENV_OIDC_TOKEN,
            ENV_GATEWAY_KEY,
            // Not xfx knobs and not read by any layer below: `xfx setup llmux`
            // consults them to find *llmux's* configuration file, which is where
            // the daemon's port is written. They are captured here so that
            // reading is a pure function of this struct like everything else,
            // rather than a second, untestable read of the process environment.
            ENV_LLMUX_CONFIG,
            ENV_XDG_CONFIG_HOME,
        ] {
            if let Ok(value) = process_env!("config::Environment::from_process", var(key)) {
                vars.insert(key.to_string(), value);
            }
        }
        Self::new(
            process_env!("config::Environment::from_process", var_os("HOME")).map(PathBuf::from),
            vars,
        )
    }

    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    pub fn var(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    /// Every variable this environment holds: for a test that must know it
    /// holds none it was not given. Compared, never formatted.
    #[cfg(test)]
    pub(crate) fn vars_for_test(&self) -> &BTreeMap<String, String> {
        &self.vars
    }

    /// A variable that is present and not only whitespace.
    ///
    /// Upstream ignores a blank override rather than letting it displace a
    /// configured value (`src/core/config/config_runtime.zig:449-453`).
    fn nonblank(&self, key: &str) -> Option<&str> {
        let value = self.var(key)?.trim();
        (!value.is_empty()).then_some(value)
    }
}

/// A fatal configuration failure: only losing the workspace itself. Malformed
/// content never fails a load -- `status`, `doctor` and a reload in a session
/// must still read it -- and a launch refuses a profile fx refuses by asking
/// [`RuntimeConfig::refuses_launch`] itself.
#[derive(Debug)]
pub enum ConfigError {
    /// The current directory could not be resolved.
    Workspace(io::Error),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Workspace(err) => write!(f, "cannot resolve the workspace directory: {err}"),
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Workspace(err) => Some(err),
        }
    }
}

/// The fully resolved runtime configuration for one invocation.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// Process-only tool restriction. Neither project nor profile can set it.
    pub bash_only: bool,
    pub workspace_root: PathBuf,
    /// `~/.xfx`, whether or not it exists. Loading never creates it.
    pub profile_dir: Option<PathBuf>,
    /// `~/.xfx/settings.json`, whether or not it exists.
    pub user_settings_path: Option<PathBuf>,
    /// `<workspace>/.xfx.json`, whether or not it exists.
    pub project_settings_path: PathBuf,
    /// A `~/.xfx/settings.json` entry exists on disk, whether or not it was
    /// usable. Presence and usability are separate facts: a file that exists but
    /// cannot be parsed must never be reported as "no config files found".
    pub user_settings_present: bool,
    /// A `<workspace>/.xfx.json` entry exists on disk, whether or not it was
    /// usable.
    pub project_settings_present: bool,
    /// The profile settings file was parsed and merged.
    pub user_settings_loaded: bool,
    /// The project settings file was parsed and merged.
    pub project_settings_loaded: bool,
    pub model: String,
    pub permission_mode: PermissionMode,
    /// Whether the person at this profile has already been shown the
    /// full-access warning once (`yolo_acknowledged`).
    ///
    /// Upstream shows the warning on the hint row the first time a session is
    /// in that mode and records that it did, so it is shown once per user,
    /// ever (`app_permission_runtime.zig:99-111`, `:168-176`). Profile-only, like
    /// the mode it is about: a repository cannot decide that its cloner has
    /// already been warned.
    pub yolo_acknowledged: bool,
    pub max_agent_steps: u32,
    /// What `/sound` starts at: [`ENV_SOUND`], else the profile's
    /// `notifications` (each switch on its own), else the compiled default.
    pub notifications: Notifications,
    /// The provider a turn will talk to.
    ///
    /// This is the *configured* provider, never silently downgraded. When it is
    /// [`ProviderId::Llmux`] and [`Self::llmux_url`] is `None`, xfx refuses the turn
    /// and names `xfx setup llmux` rather than falling back to the Gateway: an
    /// operator who configured a local daemon must not have their prompt sent to
    /// a remote paid endpoint because the URL was missing or mistyped.
    pub provider: ProviderId,
    /// A provider selection xfx could not read, when a layer wrote one.
    ///
    /// Kept rather than discarded, because it must **poison the turn**. Falling
    /// back to the compiled default here would send the prompt and the Gateway
    /// credential to a remote paid endpoint because a settings value was
    /// mistyped -- the same silent redirection the `llmux_url` rules exist to
    /// prevent. `status` and `doctor` still render, because describing a broken
    /// machine is their whole job; `ask` and the shell refuse and quote it.
    pub provider_rejected: Option<ProviderRejection>,
    /// The llmux daemon's base URL, present only when a settings layer named one
    /// that passes the endpoint rule. A refused URL is a diagnostic and a `None`,
    /// never a value.
    pub llmux_url: Option<String>,
    /// Model preferences by provider tag, as merged. Exposed so a writer can preserve the
    /// entries for providers this invocation is not using.
    pub models: BTreeMap<String, String>,
    /// Which of the footer's optional segments the profile turned on.
    pub statusline: StatusLine,
    /// What the profile's [`THEME_KEY`] says, as it is written.
    pub theme: Option<String>,
    /// Whether the slash popup shows each command's category: on unless the
    /// profile turns it off (`settings_catalog.zig:61`, `app_lifecycle.zig:785`).
    pub slash_menu_categories: bool,
    /// Whether a tool group is drawn as its header alone: off unless the
    /// profile turns it on (`settings_catalog.zig:62`, `app_lifecycle.zig:786`).
    pub collapse_tool_calls: bool,
    /// Whether a fresh session's first prompt asks the provider for a title
    /// (`crate::tui`'s `titles`): on unless the profile turns it off
    /// (`settings_catalog.zig:63`, `app_lifecycle.zig:811`).
    pub session_titles: bool,
    /// Whether submitted lines are kept for the composer's recall and written
    /// to `~/.xfx/history.jsonl`: on unless the profile turns it off
    /// (`settings_catalog.zig:65`).
    pub prompt_history: bool,
    /// The reasoning effort a session starts in ([`EFFORT_KEY`]), the default
    /// when the profile names none. Whether a given model *takes* it is the
    /// catalog's question, asked per request
    /// (`crate::provider::effort::Effort::for_request`).
    pub effort: crate::provider::effort::Effort,
    /// Fast mode as the profile left it ([`FAST_MODE_KEY`]); off when Ultra is
    /// on, because the two are never on together.
    pub fast_mode: bool,
    /// Whether that Fast mode is bound to the model ([`FAST_MODE_MODEL_BOUND_KEY`]).
    pub fast_mode_model_bound: bool,
    /// Ultra mode as the profile left it ([`ULTRAFAST_MODE_KEY`]).
    pub ultrafast_mode: bool,
    /// The directories `/workspace` saved for this workspace, as the profile
    /// spells them: `workspaces["<workspace>"].additional_directories`
    /// (`crate::workspace::access`). Profile-only, because `workspaces` is: a
    /// repository cannot add a directory to its cloner's session.
    pub additional_directories: Vec<String>,
    /// The directories outside a workspace a link in one of its skill roots
    /// may resolve into, as the profile lists them
    /// ([`SKILL_SYMLINK_AUTHORITIES_KEY`]): the workspace's own entry's list
    /// in place of the global one when it has one. Profile-only -- a
    /// repository cannot widen what its cloner's skills may read -- and empty
    /// unless every layer that names it names it validly
    /// (`crate::skills::discovery`'s authorities).
    pub skill_symlink_authorities: Vec<String>,
    /// The same, from [`ENV_SKILL_SYMLINK_AUTHORITIES`]: its absolute entries
    /// without `..`, the rest skipped as upstream skips them.
    pub skill_symlink_authorities_env: Vec<String>,
    /// The configured permission tables ([`PERMISSION_KEY`]), user and this
    /// workspace's, and which one is in force.
    pub permission: PermissionTables,
    pub sources: Sources,
    pub diagnostics: Vec<Diagnostic>,
    pub credential: Option<Credential>,
    /// Why a launch refuses this profile ([`Self::refuses_launch`]); only the
    /// launches ask, so a reload inside a session never refuses, as fx's.
    pub profile_refusal: Option<ProfileRefusal>,
}

/// What a launch that refuses the profile says after the program's name, and
/// exits 1 with: the error's own name (`app_lifecycle.zig:689-703@481104fd`;
/// `formatUnexpectedError`, `app_entry_runtime.zig:537-539`, `:158-168`).
pub const PROFILE_REFUSAL: &str = "InvalidProfileConfiguration";

/// Why fx v0.0.16 refuses a profile at launch, in the local auth mode that is
/// its default and xfx's only one (`app_lifecycle.zig:689-703@481104fd`).
/// Only the profile counts, `~/.xfx/settings.json` with this workspace's
/// `workspaces` entry, read in fx's order ([`profile_open`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileRefusal {
    /// Every launch refuses: HOME, `~/.xfx` or the file does not open; or the
    /// file fx reads is not one JSON object within [`MAX_SETTINGS_BYTES`] with
    /// no key twice, its `workspaces` or this workspace's entry is not an
    /// object (`config_runtime.zig:589-597`), or fx's parse of either fails
    /// first at a key xfx reads too ([`fx_first_error_refuses`]).
    Rejected,
    /// Only `ask` refuses: `~/.xfx` or its file is a link or not of its kind,
    /// or the file has another hard link (`durable_path_unsafe`); fx's
    /// interactive launch goes on (`app_lifecycle.zig:693-696`), as xfx's do.
    Unsafe,
    /// fx's load itself fails, naming the error: every launch and `status`
    /// stop with it ([`fx_profile_refusal`]).
    Stopped(&'static str),
}

/// Which launch asks [`RuntimeConfig::launch_refusal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launch {
    /// The TUI and the line shell, as fx's interactive launch
    /// (`loadInteractiveStartupState`, `app_lifecycle.zig:501-515`).
    Interactive,
    /// `ask` (`loadStartupStateForRun`, `app_lifecycle.zig:420-433`).
    Ask,
    /// `status` (`loadStartupStatus`, `:517-587`): stopped only by a load
    /// that fails.
    Status,
}

impl RuntimeConfig {
    /// The model the environment chose, when it chose one: this run's, and not
    /// the profile's to keep (`runsProcessModel`,
    /// `provider_runtime.zig:118-124@v0.0.21`).
    pub fn process_model(&self) -> Option<&str> {
        (self.sources.model == SettingSource::ProcessOverride).then_some(self.model.as_str())
    }

    /// The home directory the profile is under: what the managed skill root
    /// `~/.xfx/skills` hangs off, and where the walk for workspace skill
    /// roots stops (`crate::skills::discovery`).
    pub fn home(&self) -> Option<&Path> {
        self.profile_dir.as_deref().and_then(Path::parent)
    }

    /// Loads configuration for `workspace` from the real process environment.
    pub fn load(workspace: &Path) -> Result<Self, ConfigError> {
        Self::load_with(&Environment::from_process(), workspace)
    }

    /// Loads configuration for `workspace` from an explicit environment.
    pub fn load_with(env: &Environment, workspace: &Path) -> Result<Self, ConfigError> {
        // Canonicalize before anything else: the workspace path is both the
        // reported identity and the key of the exact-workspace settings entry,
        // so the two must be derived from the same string.
        let workspace_root = workspace.canonicalize().map_err(ConfigError::Workspace)?;

        let profile_dir = env.home().map(|home| home.join(PROFILE_DIR_NAME));
        let user_settings_path = profile_dir.as_ref().map(|dir| dir.join(USER_SETTINGS_FILE));
        let project_settings_path = workspace_root.join(PROJECT_SETTINGS_FILE);

        let mut diagnostics = Vec::new();
        let mut settings = Settings::default();
        let mut sources = Sources::default();

        let project = read_layer(
            &project_settings_path,
            ConfigLayer::Project,
            &mut diagnostics,
        );
        let project_settings_present = project.present;
        let project_settings_loaded = project.object.is_some();
        if let Some(object) = &project.object {
            report_ignored_profile_keys(object, &mut diagnostics);
            let layer = parse_layer(
                object,
                LayerKind::Project,
                ConfigLayer::Project,
                &mut diagnostics,
            );
            settings.merge(layer, SettingSource::Project, &mut sources);
        }

        let before_user = diagnostics.len();
        let (profile_opened, profile_file) =
            env.home().map_or((ProfileOpen::Absent, None), profile_open);
        let user = read_user_layer(
            profile_file,
            user_settings_path.as_deref(),
            &mut diagnostics,
        );
        let user_settings_present = user.present;
        let user_settings_loaded = user.object.is_some();
        let profile_rejected = user.present && !user_settings_loaded;
        let read_refusal = user
            .object
            .as_ref()
            .and_then(|object| fx_profile_refusal(object, &workspace_root));
        let mut additional_directories = Vec::new();
        let mut permission = PermissionTables::default();
        // Fail closed (`PermissionTables::unreadable`): a profile that is there
        // and does not read holds a table nobody can say is empty.
        if user.present && user.object.is_none() {
            permission.refuse(diagnostics.get(before_user).map_or_else(
                || "the profile settings file did not read".to_string(),
                Diagnostic::detail,
            ));
        }
        if let Some(object) = &user.object {
            let layer = parse_layer(
                object,
                LayerKind::Profile,
                ConfigLayer::User,
                &mut diagnostics,
            );
            settings.merge(layer, SettingSource::UserGlobal, &mut sources);
            match permission_table(object, &mut diagnostics) {
                Ok(Some(table)) => permission.user = table,
                Ok(None) => {}
                Err(reason) => permission.refuse(reason),
            }

            let entry = match exact_workspace_entry(object, &workspace_root, &mut diagnostics) {
                Ok(entry) => entry,
                Err(reason) => {
                    permission.refuse(reason);
                    None
                }
            };
            if let Some(entry) = entry {
                let layer = parse_layer(
                    entry,
                    LayerKind::Profile,
                    ConfigLayer::User,
                    &mut diagnostics,
                );
                settings.merge(layer, SettingSource::UserWorkspace, &mut sources);
                // Only in the workspace's own entry: a directory saved for one
                // workspace is not one every workspace may use.
                match crate::workspace::access::saved_from_entry(entry) {
                    Ok(saved) => additional_directories = saved,
                    Err(_) => diagnostics.push(Diagnostic::with_key(
                        ConfigLayer::User,
                        DiagnosticCause::InvalidValue,
                        crate::workspace::access::ADDITIONAL_DIRECTORIES_KEY,
                    )),
                }
                match permission_table(entry, &mut diagnostics) {
                    Ok(Some(table)) => {
                        permission.local = table;
                        permission.user_shadowed_by_local = true;
                    }
                    Ok(None) => {}
                    Err(reason) => permission.refuse(reason),
                }
            }
        }

        settings.merge(
            parse_environment(env, &mut diagnostics),
            SettingSource::ProcessOverride,
            &mut sources,
        );

        // Rule 1 and the coexistence rule with layer provenance: compare sources FIRST
        // (newest layer wins, including newest rejected values that poison), then use
        // `provider` wins over `backend` precedence ONLY when sources are equal.
        // An unreadable value of whichever key is newest poisons the turn rather than
        // being replaced by a default, and a disagreement is reported rather than resolved
        // silently.
        let (provider, provider_rejected) = {
            // Determine which key's source is newest. Both readable and rejected values
            // carry source information.
            let provider_source = settings
                .provider_source
                .or(settings.provider_rejected_source);
            let backend_source = settings.backend_source.or(settings.backend_rejected_source);

            // Compare sources: newer layer wins. Use a helper to determine which key wins.
            match (
                provider_source.cmp(&backend_source),
                provider_source,
                backend_source,
            ) {
                (std::cmp::Ordering::Greater, _, _) => {
                    // Provider source is newer: use provider (readable or rejected).
                    if let Some(rejected) = &settings.provider_rejected {
                        (
                            ProviderId::default(),
                            Some(ProviderRejection {
                                key: PROVIDER_KEY,
                                value: rejected.clone(),
                            }),
                        )
                    } else {
                        (settings.provider.unwrap_or_default(), None)
                    }
                }
                (std::cmp::Ordering::Less, _, _) => {
                    // Backend source is newer: use backend (readable or rejected).
                    if let Some(rejected) = &settings.backend_rejected {
                        (
                            ProviderId::default(),
                            Some(ProviderRejection {
                                key: BACKEND_KEY,
                                value: rejected.clone(),
                            }),
                        )
                    } else {
                        (settings.backend.unwrap_or_default(), None)
                    }
                }
                (std::cmp::Ordering::Equal, Some(_), Some(_)) => {
                    // Equal sources: provider wins over backend within one layer.
                    if let Some(rejected) = &settings.provider_rejected {
                        (
                            ProviderId::default(),
                            Some(ProviderRejection {
                                key: PROVIDER_KEY,
                                value: rejected.clone(),
                            }),
                        )
                    } else if let Some(provider) = settings.provider {
                        (provider, None)
                    } else if let Some(rejected) = &settings.backend_rejected {
                        (
                            ProviderId::default(),
                            Some(ProviderRejection {
                                key: BACKEND_KEY,
                                value: rejected.clone(),
                            }),
                        )
                    } else {
                        (settings.backend.unwrap_or_default(), None)
                    }
                }
                (std::cmp::Ordering::Equal, Some(_), None) => {
                    // Only provider source: use it.
                    if let Some(rejected) = &settings.provider_rejected {
                        (
                            ProviderId::default(),
                            Some(ProviderRejection {
                                key: PROVIDER_KEY,
                                value: rejected.clone(),
                            }),
                        )
                    } else {
                        (settings.provider.unwrap_or_default(), None)
                    }
                }
                (std::cmp::Ordering::Equal, None, Some(_)) => {
                    // Only backend source: use it.
                    if let Some(rejected) = &settings.backend_rejected {
                        (
                            ProviderId::default(),
                            Some(ProviderRejection {
                                key: BACKEND_KEY,
                                value: rejected.clone(),
                            }),
                        )
                    } else {
                        (settings.backend.unwrap_or_default(), None)
                    }
                }
                (std::cmp::Ordering::Equal, None, None) => (ProviderId::default(), None),
            }
        };

        // Report disagreement if both keys have readable values that differ.
        // Any such desync is operator-visible and must be diagnosed, regardless of layer.
        // The note explains which one wins based on source precedence.
        if let (Some(provider_val), Some(backend_val)) = (settings.provider, settings.backend) {
            if provider_val != backend_val {
                let provider_source = settings.provider_source;
                let backend_source = settings.backend_source;

                // Determine the explanation of precedence
                let explanation = match (provider_source, backend_source) {
                    (Some(p_src), Some(b_src)) if p_src > b_src => format!(
                        "provider={} backend={}; layer order decides: `provider` source ({}) is \
                         newer than `backend` source ({})",
                        provider_val.label(),
                        backend_val.label(),
                        p_src.label(),
                        b_src.label()
                    ),
                    (Some(p_src), Some(b_src)) if b_src > p_src => format!(
                        "provider={} backend={}; layer order decides: `backend` source ({}) is \
                         newer than `provider` source ({})",
                        provider_val.label(),
                        backend_val.label(),
                        b_src.label(),
                        p_src.label()
                    ),
                    (Some(_), Some(_)) => format!(
                        "provider={} backend={}; same layer: `provider` key takes precedence, \
                         and an older binary reading this profile would use `backend`",
                        provider_val.label(),
                        backend_val.label()
                    ),
                    _ => format!(
                        "provider={} backend={}; incomplete source information",
                        provider_val.label(),
                        backend_val.label()
                    ),
                };

                diagnostics.push(Diagnostic::with_note(
                    ConfigLayer::User,
                    DiagnosticCause::ConflictingProviderSelection,
                    PROVIDER_KEY,
                    explanation,
                ));
            }
        }

        // The per-provider preference wins inside one layer, because the newer
        // key is the one a newer binary wrote deliberately; across layers the
        // layer order still decides, because a workspace entry that pins this
        // directory's model must not stop working when the global file grows a
        // `models` object. Comparing the two sources is the whole rule.
        let tag = provider.label();

        // `xfx setup llmux` keeps the flat `model` in step for an xfx that reads
        // no other key, and what it holds then is llmux's own name for a model
        // (`fable`). The Gateway serves no such name, so a profile turned back
        // to it by hand starts from the default and says so.
        let llmux = ProviderId::Llmux.label();
        let from_the_flats_layer = |source: Option<SettingSource>| source == Some(sources.model);
        let set_up_for_llmux = (settings.backend == Some(ProviderId::Llmux)
            && from_the_flats_layer(settings.backend_source))
            || (settings.models.get(llmux) == settings.model.as_ref()
                && from_the_flats_layer(settings.models_sources.get(llmux).copied()));
        if provider == ProviderId::Gateway
            && provider_rejected.is_none()
            && !settings.models.contains_key(tag)
            && set_up_for_llmux
        {
            if let Some(flat) = settings.model.take() {
                sources.model = SettingSource::CompiledDefault;
                diagnostics.push(Diagnostic::with_note(
                    ConfigLayer::User,
                    DiagnosticCause::UnusedModel,
                    "model",
                    format!(
                        "model={flat} was set up for {llmux}, so {DEFAULT_MODEL} is used; \
                         /model settles it"
                    ),
                ));
            }
        }
        let flat_source = sources.model;

        // xfx writes the two keys together, so a difference in one layer is an
        // edit by hand or by an xfx that knew only `model`. Nothing in the file
        // says which came last, so the rule stands and the person is told.
        let flat_speaks_for = settings.backend.unwrap_or(provider);
        if let (Some(flat), Some(entry), None) = (
            &settings.model,
            settings.models.get(tag),
            &provider_rejected,
        ) {
            if settings.models_sources.get(tag) == Some(&flat_source)
                && flat_speaks_for == provider
                && flat != entry
            {
                diagnostics.push(Diagnostic::with_note(
                    ConfigLayer::User,
                    DiagnosticCause::UnusedModel,
                    "model",
                    format!("models.{tag}={entry} is used, not model={flat}; /model settles it"),
                ));
            }
        }

        // Seed the flat model into the models map if it was explicitly set by a layer.
        // Update the entry if the flat source is newer; keep it if sources are equal.
        if flat_source != SettingSource::CompiledDefault {
            if let Some(model) = &settings.model {
                let tag_str = tag.to_string();
                match settings.models_sources.get(&tag_str) {
                    Some(&entry_source) if flat_source > entry_source => {
                        // Flat source is newer: update the entry.
                        settings.models.insert(tag_str.clone(), model.clone());
                        settings.models_sources.insert(tag_str, flat_source);
                    }
                    None => {
                        // No existing entry: seed it.
                        settings.models.insert(tag_str.clone(), model.clone());
                        settings.models_sources.insert(tag_str, flat_source);
                    }
                    _ => {
                        // Entry exists with equal or higher source: keep it.
                    }
                }
            }
        }

        let entry = settings
            .models
            .get(tag)
            .zip(settings.models_sources.get(tag).copied())
            // `>=` and not `>`: inside one layer the two sources are equal and
            // the per-provider key is the deliberate one. When no layer wrote a
            // flat `model`, `flat_source` is `CompiledDefault`, which every real
            // layer outranks -- so this one comparison covers that case too and
            // there is no second condition to keep in step with it.
            .filter(|(_, entry_source)| *entry_source >= flat_source);
        let model = match entry {
            Some((model, entry_source)) => {
                sources.model = entry_source;
                model.clone()
            }
            None => settings
                .model
                .clone()
                .unwrap_or_else(|| DEFAULT_MODEL.to_string()),
        };

        Ok(Self {
            workspace_root,
            profile_dir,
            user_settings_path,
            project_settings_path,
            user_settings_present,
            project_settings_present,
            user_settings_loaded,
            project_settings_loaded,
            model,
            permission_mode: settings.permission_mode.unwrap_or_default(),
            yolo_acknowledged: settings.yolo_acknowledged.unwrap_or(false),
            bash_only: false,
            max_agent_steps: settings.max_agent_steps.unwrap_or(DEFAULT_MAX_AGENT_STEPS),
            notifications: Notifications {
                turn_end: settings
                    .notification_turn_end
                    .unwrap_or(Notifications::default().turn_end),
                attention_required: settings
                    .notification_attention_required
                    .unwrap_or(Notifications::default().attention_required),
            },
            provider,
            provider_rejected,
            llmux_url: settings.llmux_url,
            models: settings.models,
            statusline: StatusLine {
                context: settings.statusline_context.unwrap_or(false),
                session: settings.statusline_session.unwrap_or(false),
                workspace: settings.statusline_workspace.unwrap_or(false),
            },
            theme: settings.theme,
            slash_menu_categories: settings.slash_menu_categories.unwrap_or(true),
            collapse_tool_calls: settings.collapse_tool_calls.unwrap_or(false),
            session_titles: settings.session_titles.unwrap_or(true),
            prompt_history: settings.prompt_history.unwrap_or(true),
            effort: settings.effort.unwrap_or_default(),
            // Ultra outranks Fast, as turning it on turns Fast off.
            fast_mode: settings.fast_mode.unwrap_or(false)
                && !settings.ultrafast_mode.unwrap_or(false),
            // Bound only to a model chosen in the layer Fast was
            // (`resolveStartupFastMode`, `app_lifecycle.zig:827-844`).
            fast_mode_model_bound: settings.fast_mode.unwrap_or(false)
                && settings.fast_mode_model_bound.unwrap_or(false)
                && sources.model == sources.fast_mode
                && sources.fast_mode == sources.fast_mode_model_bound,
            ultrafast_mode: settings.ultrafast_mode.unwrap_or(false),
            additional_directories,
            skill_symlink_authorities: match settings.skill_symlink_authorities {
                Some(Ok(list)) => list,
                Some(Err(())) | None => Vec::new(),
            },
            skill_symlink_authorities_env: env
                .var(ENV_SKILL_SYMLINK_AUTHORITIES)
                .map(skill_symlink_authorities_env)
                .unwrap_or_default(),
            permission,
            sources,
            diagnostics,
            credential: resolve_credential(env),
            // What the file holds counts only when fx reads it.
            profile_refusal: match profile_opened {
                ProfileOpen::Unsafe => Some(ProfileRefusal::Unsafe),
                ProfileOpen::Unopenable => Some(ProfileRefusal::Rejected),
                ProfileOpen::Read if profile_rejected => Some(ProfileRefusal::Rejected),
                ProfileOpen::Read => read_refusal,
                ProfileOpen::Absent | ProfileOpen::NotRead => None,
            },
        })
    }

    /// The error `launch` refuses this profile with, if it does: what follows
    /// `xfx: ` on stderr before it exits 1.
    pub fn launch_refusal(&self, launch: Launch) -> Option<&'static str> {
        match (self.profile_refusal?, launch) {
            (ProfileRefusal::Stopped(name), _) => Some(name),
            (ProfileRefusal::Rejected, Launch::Status) => None,
            (ProfileRefusal::Rejected, _) => Some(PROFILE_REFUSAL),
            (ProfileRefusal::Unsafe, launch) => (launch == Launch::Ask).then_some(PROFILE_REFUSAL),
        }
    }

    /// Whether a settings file exists on disk, usable or not.
    pub fn has_settings_file(&self) -> bool {
        self.user_settings_present || self.project_settings_present
    }

    /// Whether a settings file exists that xfx could not use.
    ///
    /// This is the case `doctor` must not describe as "no config files found":
    /// the user wrote a file, xfx ignored it, and silence would read as consent.
    pub fn has_unusable_settings_file(&self) -> bool {
        (self.user_settings_present && !self.user_settings_loaded)
            || (self.project_settings_present && !self.project_settings_loaded)
    }
}

/// One layer's contribution: `None` means "this layer does not set that key".
#[derive(Debug, Default)]
struct Settings {
    model: Option<String>,
    /// [`SKILL_SYMLINK_AUTHORITIES_KEY`]: `Some(Ok)` a valid list, `Some(Err)`
    /// one that was not.
    skill_symlink_authorities: Option<Result<Vec<String>, ()>>,
    permission_mode: Option<PermissionMode>,
    yolo_acknowledged: Option<bool>,
    max_agent_steps: Option<u32>,
    /// `notifications.turn_end`, and the override's word for it.
    notification_turn_end: Option<bool>,
    /// `notifications.attention_required`, and the override's word for it.
    notification_attention_required: Option<bool>,
    backend: Option<ProviderId>,
    backend_source: Option<SettingSource>,
    /// The raw `backend` value a layer wrote that could not be read.
    backend_rejected: Option<String>,
    backend_rejected_source: Option<SettingSource>,
    /// A layer's `provider` value, when it wrote a readable one.
    provider: Option<ProviderId>,
    provider_source: Option<SettingSource>,
    /// The raw `provider` value a layer wrote that could not be read.
    provider_rejected: Option<String>,
    provider_rejected_source: Option<SettingSource>,
    /// Model preferences by provider tag, merged per entry.
    models: BTreeMap<String, String>,
    /// Where each surviving `models` entry came from.
    models_sources: BTreeMap<String, SettingSource>,
    llmux_url: Option<String>,
    /// This layer wrote an `llmux_url` the endpoint policy refused.
    llmux_url_rejected: bool,
    /// `statusLine.context`, `.session` and `.workspace`, each merged on its
    /// own: a layer that sets one says nothing about the other two.
    statusline_context: Option<bool>,
    statusline_session: Option<bool>,
    statusline_workspace: Option<bool>,
    /// `theme`.
    theme: Option<String>,
    /// `slash_menu_categories`.
    slash_menu_categories: Option<bool>,
    /// `collapse_tool_calls`.
    collapse_tool_calls: Option<bool>,
    /// `session_titles`.
    session_titles: Option<bool>,
    /// `prompt_history.enabled`.
    prompt_history: Option<bool>,
    /// `effort`, when a layer wrote a readable one.
    effort: Option<crate::provider::effort::Effort>,
    /// `fast_mode`, `fast_mode_model_bound` and `ultrafast_mode`, each merged
    /// on its own.
    fast_mode: Option<bool>,
    fast_mode_model_bound: Option<bool>,
    ultrafast_mode: Option<bool>,
}

impl Settings {
    /// Applies `incoming` over `self`, key by key, recording provenance.
    ///
    /// A key absent from `incoming` leaves both the value and its source alone;
    /// that is what makes the layer order a precedence order.
    fn merge(&mut self, incoming: Settings, source: SettingSource, sources: &mut Sources) {
        if let Some(model) = incoming.model {
            self.model = Some(model);
            sources.model = source;
        }
        // A newer layer's list replaces the older one's whole, as upstream's
        // workspace entry replaces the global list
        // (`config_runtime.zig:1986-1990`) -- and a list that could not be read
        // anywhere leaves none at all: authority is never widened by a typo.
        match (
            self.skill_symlink_authorities.take(),
            incoming.skill_symlink_authorities,
        ) {
            (Some(Err(())), _) | (_, Some(Err(()))) => {
                self.skill_symlink_authorities = Some(Err(()));
            }
            (_, Some(Ok(list))) => self.skill_symlink_authorities = Some(Ok(list)),
            (kept, None) => self.skill_symlink_authorities = kept,
        }
        // Per item, as upstream merges them (`config_runtime.zig:1999-2001`).
        // No provenance is kept: nothing reports which layer turned a segment
        // on, and nothing decides anything by it.
        if let Some(on) = incoming.statusline_context {
            self.statusline_context = Some(on);
        }
        if let Some(on) = incoming.statusline_session {
            self.statusline_session = Some(on);
        }
        if let Some(on) = incoming.statusline_workspace {
            self.statusline_workspace = Some(on);
        }
        if let Some(theme) = incoming.theme {
            self.theme = Some(theme);
        }
        if let Some(on) = incoming.fast_mode {
            self.fast_mode = Some(on);
            sources.fast_mode = source;
        }
        if let Some(on) = incoming.fast_mode_model_bound {
            self.fast_mode_model_bound = Some(on);
            sources.fast_mode_model_bound = source;
        }
        if let Some(on) = incoming.ultrafast_mode {
            self.ultrafast_mode = Some(on);
            sources.ultrafast_mode = source;
        }
        // The `/settings` switches, each on its own and with no
        // provenance kept, for the reason the segments above keep none.
        if let Some(on) = incoming.slash_menu_categories {
            self.slash_menu_categories = Some(on);
        }
        if let Some(on) = incoming.collapse_tool_calls {
            self.collapse_tool_calls = Some(on);
        }
        if let Some(on) = incoming.session_titles {
            self.session_titles = Some(on);
        }
        if let Some(on) = incoming.prompt_history {
            self.prompt_history = Some(on);
        }
        if let Some(effort) = incoming.effort {
            self.effort = Some(effort);
            sources.effort = source;
        }
        if let Some(mode) = incoming.permission_mode {
            self.permission_mode = Some(mode);
            sources.permission_mode = source;
        }
        if let Some(acknowledged) = incoming.yolo_acknowledged {
            self.yolo_acknowledged = Some(acknowledged);
        }
        if let Some(steps) = incoming.max_agent_steps {
            self.max_agent_steps = Some(steps);
            sources.max_agent_steps = source;
        }
        // Field by field, as upstream merges them (`config_runtime.zig:2002-2004`):
        // a workspace entry that sets one switch leaves the other where the
        // global file put it. No provenance is kept, because nothing reports it.
        if let Some(on) = incoming.notification_turn_end {
            self.notification_turn_end = Some(on);
        }
        if let Some(on) = incoming.notification_attention_required {
            self.notification_attention_required = Some(on);
        }
        if let Some(backend) = incoming.backend {
            self.backend = Some(backend);
            self.backend_source = Some(source);
            self.backend_rejected = None;
            self.backend_rejected_source = None;
            sources.provider = source;
        }
        // A later layer that writes an unreadable value replaces a readable one:
        // the operator's most recent word is what they meant, and quietly using
        // an older layer's backend would be the fallback this exists to stop.
        if let Some(rejected) = incoming.backend_rejected {
            self.backend = None;
            self.backend_source = None;
            self.backend_rejected = Some(rejected);
            self.backend_rejected_source = Some(source);
            sources.provider = source;
        }
        if let Some(provider) = incoming.provider {
            self.provider = Some(provider);
            self.provider_source = Some(source);
            self.provider_rejected = None;
            self.provider_rejected_source = None;
            sources.provider = source;
        }
        // A later layer that writes an unreadable value replaces a readable one:
        // the operator's most recent word is what they meant, and quietly using
        // an older layer's provider would be the fallback this exists to stop.
        if let Some(rejected) = incoming.provider_rejected {
            self.provider = None;
            self.provider_source = None;
            self.provider_rejected = Some(rejected);
            self.provider_rejected_source = Some(source);
            sources.provider = source;
        }
        // Per entry rather than wholesale: a profile that names a model for one
        // provider and a workspace entry that names one for another are two
        // different settings, and replacing the map would silently drop the one
        // the operator is not currently using.
        for (tag, model) in incoming.models {
            self.models.insert(tag.clone(), model);
            self.models_sources.insert(tag, source);
        }
        if let Some(url) = incoming.llmux_url {
            self.llmux_url = Some(url);
            self.llmux_url_rejected = false;
            sources.llmux_url = source;
        }
        // A later layer whose URL was refused **clears** the accumulated one,
        // exactly as a rejected `backend` does. Deferring to an earlier layer
        // would mean the operator's most recent word about where the prompt goes
        // was dropped and an older one silently governed instead -- which is the
        // fallback this whole mechanism exists to refuse.
        if incoming.llmux_url_rejected {
            self.llmux_url = None;
            self.llmux_url_rejected = true;
            sources.llmux_url = source;
        }
    }
}

/// Whether a layer is allowed to set profile-only keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayerKind {
    Profile,
    Project,
}

/// Whether a settings file's model can be used: one xfx would have written
/// ([`crate::provider::model::model_id_problem`]).
fn usable_model(model: &str) -> bool {
    crate::provider::model::model_id_problem(model).is_none()
}

fn parse_layer(
    object: &serde_json::Map<String, Value>,
    kind: LayerKind,
    layer: ConfigLayer,
    diagnostics: &mut Vec<Diagnostic>,
) -> Settings {
    let mut settings = Settings::default();

    if kind == LayerKind::Profile {
        if let Some(value) = object.get(SKILL_SYMLINK_AUTHORITIES_KEY) {
            let parsed = skill_symlink_authorities(value);
            if parsed.is_err() {
                diagnostics.push(Diagnostic::with_note(
                    layer,
                    DiagnosticCause::InvalidValue,
                    SKILL_SYMLINK_AUTHORITIES_KEY,
                    format!(
                        "skill_symlink_authorities must be an array of at most {MAX_SKILL_SYMLINK_AUTHORITIES} absolute directory paths without .. components"
                    ),
                ));
            }
            settings.skill_symlink_authorities = Some(parsed);
        }
        // A model is held to the rule a typed one is
        // (`provider::model::model_id_problem`): the profile's is painted at
        // every launch, and a provider's catalog id has been written into it.
        // Upstream refuses such a value here too (`config_runtime.zig:1645`,
        // `:1674`).
        if let Some(value) = object.get("model") {
            match value.as_str().map(str::trim) {
                Some(model) if usable_model(model) => settings.model = Some(model.to_string()),
                _ => diagnostics.push(Diagnostic::with_key(
                    layer,
                    DiagnosticCause::InvalidValue,
                    "model",
                )),
            }
        }
        // fx's parse (`config_runtime.zig:1691`): `ASK` is ask, `Full Access`
        // full access, and ` ask` a value fx refuses.
        if let Some(value) = object.get("permission_mode") {
            match value.as_str().and_then(PermissionMode::parse_choice) {
                Some(mode) => settings.permission_mode = Some(mode),
                None => diagnostics.push(Diagnostic::with_key(
                    layer,
                    DiagnosticCause::InvalidValue,
                    "permission_mode",
                )),
            }
        }
        if let Some(value) = object.get("yolo_acknowledged") {
            match value.as_bool() {
                Some(acknowledged) => settings.yolo_acknowledged = Some(acknowledged),
                None => diagnostics.push(Diagnostic::with_key(
                    layer,
                    DiagnosticCause::InvalidValue,
                    "yolo_acknowledged",
                )),
            }
        }
        // The newer name last, so it wins item by item.
        for key in [STATUS_LINE_KEY, STATUS_LINE_ALIAS] {
            if let Some(value) = object.get(key) {
                parse_statusline(key, value, layer, &mut settings, diagnostics);
            }
        }
        // An empty one is none (`config_runtime.zig:2975-2979@v0.0.21`).
        match object.get(THEME_KEY) {
            None => {}
            Some(Value::String(theme)) if theme.is_empty() => {}
            Some(Value::String(theme)) => settings.theme = Some(theme.clone()),
            Some(_) => diagnostics.push(Diagnostic::with_key(
                layer,
                DiagnosticCause::InvalidValue,
                THEME_KEY,
            )),
        }
        // Upstream's reading (`config_runtime.zig:1798-1805`): a string it can
        // parse, or `null` for the default. Anything else is a diagnostic and
        // the effort an earlier layer chose stands.
        // The speed switches: each a `bool`, and a value of any other type a
        // diagnostic that leaves what an earlier layer said.
        for (key, slot) in [
            (FAST_MODE_KEY, &mut settings.fast_mode),
            (
                FAST_MODE_MODEL_BOUND_KEY,
                &mut settings.fast_mode_model_bound,
            ),
            (ULTRAFAST_MODE_KEY, &mut settings.ultrafast_mode),
        ] {
            if let Some(value) = object.get(key) {
                match value.as_bool() {
                    Some(on) => *slot = Some(on),
                    None => diagnostics.push(Diagnostic::with_key(
                        layer,
                        DiagnosticCause::InvalidValue,
                        key,
                    )),
                }
            }
        }
        if let Some(value) = object.get(EFFORT_KEY) {
            let effort = match value {
                Value::Null => Some(crate::provider::effort::Effort::Auto),
                Value::String(raw) => crate::provider::effort::Effort::parse(raw),
                _ => None,
            };
            match effort {
                Some(effort) => settings.effort = Some(effort),
                None => diagnostics.push(Diagnostic::with_key(
                    layer,
                    DiagnosticCause::InvalidValue,
                    EFFORT_KEY,
                )),
            }
        }
        if let Some(value) = object.get(NOTIFICATIONS_KEY) {
            parse_notifications(value, &mut settings, layer, diagnostics);
        }
        for (key, slot) in [
            (
                SLASH_MENU_CATEGORIES_KEY,
                &mut settings.slash_menu_categories,
            ),
            (COLLAPSE_TOOL_CALLS_KEY, &mut settings.collapse_tool_calls),
            (SESSION_TITLES_KEY, &mut settings.session_titles),
        ] {
            if let Some(value) = object.get(key) {
                match value.as_bool() {
                    Some(on) => *slot = Some(on),
                    None => diagnostics.push(Diagnostic::with_key(
                        layer,
                        DiagnosticCause::InvalidValue,
                        key,
                    )),
                }
            }
        }
        if let Some(value) = object.get(PROMPT_HISTORY_KEY) {
            parse_prompt_history(value, layer, &mut settings, diagnostics);
        }
        if let Some(value) = object.get("backend") {
            match value.as_str().and_then(ProviderId::parse) {
                Some(backend) => settings.backend = Some(backend),
                None => {
                    // The raw value is carried forward so the refusal can quote
                    // it. A value of the wrong *type* has no spelling worth
                    // quoting, so it is reported as the empty string.
                    settings.backend_rejected =
                        Some(value.as_str().unwrap_or_default().trim().to_string());
                    diagnostics.push(Diagnostic::with_key(
                        layer,
                        DiagnosticCause::InvalidValue,
                        "backend",
                    ));
                }
            }
        }
        if let Some(value) = object.get(PROVIDER_KEY) {
            match value.as_str().and_then(ProviderId::parse) {
                Some(provider) => settings.provider = Some(provider),
                None => {
                    settings.provider_rejected =
                        Some(value.as_str().unwrap_or_default().trim().to_string());
                    diagnostics.push(Diagnostic::with_key(
                        layer,
                        DiagnosticCause::InvalidValue,
                        PROVIDER_KEY,
                    ));
                }
            }
        }
        if let Some(value) = object.get(MODELS_KEY) {
            match value.as_object() {
                Some(entries) => {
                    for (tag, model) in entries {
                        // An entry keyed by a provider this build cannot reach is
                        // kept, not dropped: it belongs to a provider a newer
                        // binary selects, and deleting other people's settings is
                        // not this reader's job. It is simply never selected.
                        match model.as_str().map(str::trim) {
                            Some(model) if usable_model(model) => {
                                settings.models.insert(tag.clone(), model.to_string());
                            }
                            _ => diagnostics.push(Diagnostic::with_key(
                                layer,
                                DiagnosticCause::InvalidValue,
                                MODELS_KEY,
                            )),
                        }
                    }
                }
                None => diagnostics.push(Diagnostic::with_key(
                    layer,
                    DiagnosticCause::InvalidValue,
                    MODELS_KEY,
                )),
            }
        }
        if let Some(value) = object.get("llmux_url") {
            // The llmux module owns what one of its URLs is allowed to be,
            // because that policy is what makes the keyless story true: the
            // request carries the prompt and no credential, so the endpoint has
            // to be on this machine. A refused one is dropped rather than kept
            // as a string somebody downstream might decide to trust.
            match value
                .as_str()
                .and_then(|raw| crate::llmux::endpoint(raw, crate::llmux::URL_KEY).ok())
            {
                Some(endpoint) => settings.llmux_url = Some(endpoint.url().to_string()),
                None => {
                    settings.llmux_url_rejected = true;
                    diagnostics.push(Diagnostic::with_key(
                        layer,
                        DiagnosticCause::InvalidValue,
                        crate::llmux::URL_KEY,
                    ));
                }
            }
        }
    }

    if let Some(value) = object.get("max_agent_steps") {
        match value.as_u64().and_then(|steps| u32::try_from(steps).ok()) {
            Some(steps) => settings.max_agent_steps = Some(steps),
            None => diagnostics.push(Diagnostic::with_key(
                layer,
                DiagnosticCause::InvalidValue,
                "max_agent_steps",
            )),
        }
    }

    settings
}

/// Reads one layer's `statusLine` object, or the one its newer name `key`
/// holds, into `settings`.
///
/// Upstream's reading (`config_runtime.zig:1807-1826`): the value is an object,
/// each of the three items in it is a `bool`, and a key inside it that names no
/// item -- upstream's own retired `sandbox`, say -- is left alone rather than
/// reported, because a profile a newer build wrote is not malformed. A value of
/// the wrong type is a diagnostic naming the item, and the item keeps whatever
/// an earlier layer said: a typo must not turn a segment the user can see into
/// one they cannot.
fn parse_statusline(
    key: &str,
    value: &Value,
    layer: ConfigLayer,
    settings: &mut Settings,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(items) = value.as_object() else {
        diagnostics.push(Diagnostic::with_key(
            layer,
            DiagnosticCause::InvalidValue,
            key,
        ));
        return;
    };
    for (item, slot) in [
        ("context", &mut settings.statusline_context),
        ("session", &mut settings.statusline_session),
        ("workspace", &mut settings.statusline_workspace),
    ] {
        let Some(on) = items.get(item) else {
            continue;
        };
        match on.as_bool() {
            Some(on) => *slot = Some(on),
            None => diagnostics.push(Diagnostic::with_key(
                layer,
                DiagnosticCause::InvalidValue,
                &format!("{key}.{item}"),
            )),
        }
    }
}

/// Reads one layer's `prompt_history` object into `settings`.
///
/// Upstream's shape (`settings_store.zig:1076-1085`, `:2011`): an object whose
/// `enabled` is a `bool`, other keys in it left alone for a build that knows
/// them. A value of the wrong type is a diagnostic and keeps whatever an
/// earlier layer said, as a mistyped `statusLine` item does.
fn parse_prompt_history(
    value: &Value,
    layer: ConfigLayer,
    settings: &mut Settings,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let enabled = value.as_object().map(|object| object.get("enabled"));
    match enabled {
        Some(None) => {}
        Some(Some(Value::Bool(on))) => settings.prompt_history = Some(*on),
        _ => diagnostics.push(Diagnostic::with_key(
            layer,
            DiagnosticCause::InvalidValue,
            &format!("{PROMPT_HISTORY_KEY}.enabled"),
        )),
    }
}

/// A profile's [`SKILL_SYMLINK_AUTHORITIES_KEY`]: an array of at most
/// [`MAX_SKILL_SYMLINK_AUTHORITIES`] absolute paths with no `..` component,
/// or nothing (`parseSkillSymlinkAuthorities`, `config_runtime.zig:1853-1877`).
fn skill_symlink_authorities(value: &Value) -> Result<Vec<String>, ()> {
    let items = value.as_array().ok_or(())?;
    if items.len() > MAX_SKILL_SYMLINK_AUTHORITIES {
        return Err(());
    }
    items
        .iter()
        .map(|item| {
            let path = item.as_str().ok_or(())?;
            (Path::new(path).is_absolute() && !has_dot_dot(path))
                .then(|| path.to_string())
                .ok_or(())
        })
        .collect()
}

/// [`ENV_SKILL_SYMLINK_AUTHORITIES`]'s entries: colon-separated, blanks
/// trimmed, and an empty, relative or `..` one skipped
/// (`externalSymlinkAuthorities`, `skill_runtime.zig:652-681`).
fn skill_symlink_authorities_env(raw: &str) -> Vec<String> {
    raw.split(':')
        .map(|entry| entry.trim_matches([' ', '\t']))
        .filter(|entry| !entry.is_empty() && Path::new(entry).is_absolute() && !has_dot_dot(entry))
        .map(str::to_string)
        .collect()
}

/// Whether `path` has a `..` component (`pathContainsDotDot`).
fn has_dot_dot(path: &str) -> bool {
    Path::new(path)
        .components()
        .any(|component| component == std::path::Component::ParentDir)
}

fn parse_environment(env: &Environment, diagnostics: &mut Vec<Diagnostic>) -> Settings {
    let mut settings = Settings::default();

    if let Some(model) = env.nonblank(ENV_MODEL) {
        settings.model = Some(model.to_string());
    }
    // fx's `loadPermissionMode` (`app_lifecycle.zig:1556-1560`): the value as
    // set, not trimmed, read with the settings key's parse; one that does not
    // read leaves the configured mode. A blank one is ignored, as before.
    if let Some(raw) = env
        .var(ENV_PERMISSION_MODE)
        .filter(|raw| !raw.trim().is_empty())
    {
        match PermissionMode::parse_choice(raw) {
            Some(mode) => settings.permission_mode = Some(mode),
            None => diagnostics.push(Diagnostic::with_key(
                ConfigLayer::Process,
                DiagnosticCause::InvalidValue,
                ENV_PERMISSION_MODE,
            )),
        }
    }
    if let Some(raw) = env.nonblank(ENV_MAX_AGENT_STEPS) {
        match raw.parse::<u32>() {
            Ok(steps) => settings.max_agent_steps = Some(steps),
            Err(_) => diagnostics.push(Diagnostic::with_key(
                ConfigLayer::Process,
                DiagnosticCause::InvalidValue,
                ENV_MAX_AGENT_STEPS,
            )),
        }
    }
    if let Some(raw) = env.nonblank(ENV_SOUND) {
        // Upstream's reading, word for word (`soundEnvOverride`,
        // `app_lifecycle.zig:1714-1725`): there is no invalid value, only the
        // three that mean off. `max` is one of the others, and on this build
        // that means on -- xfx has no `max` to start at.
        let off =
            raw == "0" || raw.eq_ignore_ascii_case("false") || raw.eq_ignore_ascii_case("off");
        settings.notification_turn_end = Some(!off);
        settings.notification_attention_required = Some(!off);
    }

    settings
}

/// The settings key `/sound` writes under.
pub const NOTIFICATIONS_KEY: &str = "notifications";

/// Reads `notifications` out of one profile layer.
///
/// Upstream refuses the whole file over a value of the wrong type
/// (`config_runtime.zig:1829-1843`); xfx's rule for every key is a diagnostic
/// and the value dropped, so a mistyped switch falls back to whatever the layer
/// below said rather than taking the profile's other keys down with it.
/// `max` is upstream's and is not read: xfx has nothing for it to turn on.
fn parse_notifications(
    value: &Value,
    settings: &mut Settings,
    layer: ConfigLayer,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(object) = value.as_object() else {
        diagnostics.push(Diagnostic::with_key(
            layer,
            DiagnosticCause::InvalidValue,
            NOTIFICATIONS_KEY,
        ));
        return;
    };
    for (key, slot) in [
        ("turn_end", &mut settings.notification_turn_end),
        (
            "attention_required",
            &mut settings.notification_attention_required,
        ),
    ] {
        match object.get(key) {
            None => {}
            Some(Value::Bool(on)) => *slot = Some(*on),
            Some(_) => diagnostics.push(Diagnostic::with_key(
                layer,
                DiagnosticCause::InvalidValue,
                NOTIFICATIONS_KEY,
            )),
        }
    }
}

/// The permission tables the profile at `settings` holds for the workspace
/// at `workspace_root`, read afresh -- what `/allowlist` puts in force after
/// it has written the file, and what its view lists (`loadDetailedSettingsForNotice`,
/// `session_commands.zig:137-142`).
///
/// No file is no tables. A file that cannot be read, or a table in it that
/// does not parse, is an error naming why: upstream's post-commit resolution
/// treats both as a reload that failed (`postCommitResolutionError`,
/// `:144-165`), and the caller says so and keeps the table in force rather than
/// putting half a table -- or none -- in its place.
pub fn read_permission_tables(
    settings: &Path,
    workspace_root: &Path,
) -> Result<PermissionTables, String> {
    let mut diagnostics = Vec::new();
    let read = read_layer(settings, ConfigLayer::User, &mut diagnostics);
    if let Some(diagnostic) = diagnostics.first() {
        return Err(diagnostic.detail());
    }
    let mut tables = PermissionTables::default();
    let Some(object) = &read.object else {
        return Ok(tables);
    };
    if let Some(table) = permission_table(object, &mut diagnostics)? {
        tables.user = table;
    }
    if let Some(entry) = exact_workspace_entry(object, workspace_root, &mut diagnostics)? {
        if let Some(table) = permission_table(entry, &mut diagnostics)? {
            tables.local = table;
            tables.user_shadowed_by_local = true;
        }
    }
    Ok(tables)
}

/// One profile layer's permission table: `Ok(None)` when it names none,
/// `Err` -- with the reason, also pushed as a diagnostic naming the key --
/// when the one it names does not parse.
///
/// Upstream's atomic layer parse makes such a layer contribute no table
/// (`mergeDetailedSettingsLayer`, `config_runtime.zig:966-1027`). xfx's
/// callers do not take it as absent: a launch refuses every tool
/// ([`PermissionTables::unreadable`]) and `/allowlist` keeps the table in
/// force, so the deny beside a typo cannot lapse.
fn permission_table(
    object: &serde_json::Map<String, Value>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Option<crate::permission::rules::RuleSet>, String> {
    let Some(value) = object.get(PERMISSION_KEY) else {
        return Ok(None);
    };
    crate::permission::rules::RuleSet::parse(value)
        .map(Some)
        .map_err(|err| {
            refused(
                diagnostics,
                Diagnostic::with_note(
                    ConfigLayer::User,
                    DiagnosticCause::InvalidValue,
                    PERMISSION_KEY,
                    err.to_string(),
                ),
            )
        })
}

/// Pushes `diagnostic` and returns what it says.
fn refused(diagnostics: &mut Vec<Diagnostic>, diagnostic: Diagnostic) -> String {
    let detail = diagnostic.detail();
    diagnostics.push(diagnostic);
    detail
}

/// Records one diagnostic per profile-only key found in the project file.
///
/// The key is dropped, not applied: a checked-in repository must not be able to
/// choose the model, the permission mode, or the credential of whoever runs it.
fn report_ignored_profile_keys(
    object: &serde_json::Map<String, Value>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for key in object.keys() {
        if PROFILE_ONLY_KEYS.contains(&key.as_str()) {
            diagnostics.push(Diagnostic::with_key(
                ConfigLayer::Project,
                DiagnosticCause::IgnoredProjectProfileSetting,
                key,
            ));
        }
    }
}

/// The `workspaces` entry whose key is exactly this workspace root:
/// `Ok(None)` when there is none, `Err` -- with the reason, also pushed as a
/// diagnostic -- when `workspaces` or this workspace's entry is not an object,
/// since then whether the entry holds a table cannot be told.
///
/// Exact match only: a prefix match would let a parent directory's entry govern
/// an unrelated nested repository.
fn exact_workspace_entry<'a>(
    object: &'a serde_json::Map<String, Value>,
    workspace_root: &Path,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Option<&'a serde_json::Map<String, Value>>, String> {
    let not_an_object = |diagnostics: &mut Vec<Diagnostic>| {
        refused(
            diagnostics,
            Diagnostic::with_key(
                ConfigLayer::User,
                DiagnosticCause::InvalidValue,
                "workspaces",
            ),
        )
    };
    let Some(workspaces) = object.get("workspaces") else {
        return Ok(None);
    };
    let Some(map) = workspaces.as_object() else {
        return Err(not_an_object(diagnostics));
    };
    // A root that is not UTF-8 keys no entry; it is not a broken one.
    let Some(entry) = workspace_root.to_str().and_then(|key| map.get(key)) else {
        return Ok(None);
    };
    match entry.as_object() {
        Some(object) => Ok(Some(object)),
        None => Err(not_an_object(diagnostics)),
    }
}

/// The outcome of consulting one settings file.
///
/// Presence and usability are kept apart deliberately. Collapsing them into a
/// single `Option` loses the difference between "the user has no settings" and
/// "the user has settings xfx threw away", and only the second one needs to be
/// shouted about.
struct LayerRead {
    /// Something exists at the path, whatever its content.
    ///
    /// Set for every outcome that produced a diagnostic, so a layer xfx has
    /// something to say about can never be reported as absent.
    present: bool,
    /// The parsed object, when the file was usable.
    object: Option<serde_json::Map<String, Value>>,
}

impl LayerRead {
    fn absent() -> Self {
        Self {
            present: false,
            object: None,
        }
    }

    /// Present but unusable; the caller has already recorded why.
    fn rejected() -> Self {
        Self {
            present: true,
            object: None,
        }
    }

    fn loaded(object: serde_json::Map<String, Value>) -> Self {
        Self {
            present: true,
            object: Some(object),
        }
    }
}

/// One layer of the profile fx parses: the global object or a workspace's entry.
type Layer = serde_json::Map<String, Value>;

/// fx's limits: a load's connections (`configured_provider.zig:6`), a
/// connection name's bytes (`:8`), a model's (`settings_store.zig:18`), and a
/// load's model preferences (`model_preferences.zig:4`).
const FX_MAX_PROVIDERS: usize = 32;
const FX_MAX_ID_BYTES: usize = 64;
const FX_MAX_MODEL_BYTES: usize = 1024;
const FX_MAX_PREFERENCES: usize = 35;

/// What fx v0.0.16's load makes of the profile object it read, for the keys
/// xfx reads too (`config_runtime.zig:463-632@481104fd`): the global
/// `providers` ([`fx_providers_error`]); the global object, then this
/// workspace's entry, each parsed whole and dropped at its first error, its
/// routing salvaged or the load failed ([`fx_stop`]); their model preferences
/// merged, at most 35 (`model_preferences.zig:35-51`); then the provider bound
/// to the global `providers` (`:350-355`; `model_provider.zig:53-63`), a name
/// it lacks stopping all but xfx's `llmux`.
fn fx_profile_refusal(object: &Layer, workspace_root: &Path) -> Option<ProfileRefusal> {
    if let Some(name) = fx_providers_error(object) {
        return Some(ProfileRefusal::Stopped(name));
    }
    let entry = exact_workspace_entry(object, workspace_root, &mut Vec::new());
    let mut rejected = entry.is_err();
    let (mut provider, mut preferences) = (None, std::collections::BTreeSet::new());
    for (layer, global) in
        std::iter::once((object, true)).chain(entry.ok().flatten().map(|e| (e, false)))
    {
        // The routing keys alone, as the salvage parses them, and in a whole parse.
        let [salvage, whole] = [false, true].map(|whole| fx_routing(layer, whole));
        if let (Err(_), Err(routing)) = (&salvage, &whole) {
            return Some(ProfileRefusal::Stopped(fx_stop(layer, routing)));
        }
        let first = fx_first_error_refuses(layer, global, whole.is_err());
        rejected |= first == Some(true);
        // A layer that parsed is merged whole; one that did not, its routing.
        preferences.extend(if first.is_none() { whole } else { salvage }.unwrap_or_default());
        if preferences.len() > FX_MAX_PREFERENCES {
            return Some(ProfileRefusal::Stopped("TooManyModelPreferences"));
        }
        provider = layer.get(PROVIDER_KEY).and_then(Value::as_str).or(provider);
    }
    let defined = object.get("providers").and_then(Value::as_object);
    let unknown = provider.is_some_and(|name| {
        fx_provider(name) == Some(false)
            && ProviderId::parse(name) != Some(ProviderId::Llmux)
            && !defined.is_some_and(|defined| defined.contains_key(name))
    });
    if unknown {
        return Some(ProfileRefusal::Stopped("UnknownConfiguredProvider"));
    }
    rejected.then_some(ProfileRefusal::Rejected)
}

/// The error fx's load fails with over a layer whose routing does not parse
/// even alone (a whole parse's fails too: it names more), so the salvage
/// fails and the layer's first error is returned (`config_runtime.zig:1011-1015`):
/// the retired key, the `model`, or the routing keys' own in a whole parse.
fn fx_stop(layer: &Layer, routing: &'static str) -> &'static str {
    if layer.contains_key("skill_match_fuzzy") {
        return "RetiredSkillMatchFuzzy";
    }
    fx_model_error(layer).unwrap_or(routing)
}

/// The global `providers` object, parsed first (`config_runtime.zig:1623-1625`;
/// `Registry.parse`, `configured_provider.zig:116-117`): an object of at most
/// 32 connections. An entry's is never parsed. Each connection's checks are
/// not copied (queued: PROVIDERS-REGISTRY).
fn fx_providers_error(object: &Layer) -> Option<&'static str> {
    match object.get("providers")? {
        Value::Object(providers) => (providers.len() > FX_MAX_PROVIDERS).then_some("LimitExceeded"),
        _ => Some("InvalidObject"),
    }
}

/// Whether the first error of fx's parse of one profile layer, among the keys
/// xfx reads and the fx-only ones whose cause no launch refuses, refuses a
/// launch, once [`fx_stop`] has not stopped: in fx's order
/// (`parseProfileOnlyFields`, `config_runtime.zig:1638-1860`;
/// `parseProjectSafeFields`, `:1898-1953`), `malformed_settings` and
/// `invalid_model_id` do; a retired key, the context limits and the skill
/// authorities do not (`:1025-1037`). A `statusLine` that is not an object,
/// and its `workspace`, count only in the global object.
fn fx_first_error_refuses(layer: &Layer, global: bool, routing_fails: bool) -> Option<bool> {
    if layer.contains_key("skill_match_fuzzy") {
        return Some(false);
    }
    // The whole parse's routing can fail where the salvage's did not: the
    // `model`'s preference counts in it (`model_preferences.zig:25-33`).
    if fx_model_error(layer).is_some() || routing_fails {
        return Some(true);
    }
    use crate::permission::rules::RuleSet;
    use crate::provider::effort::Effort;
    let bools = |object: &serde_json::Map<String, Value>, keys: &[&str]| {
        keys.iter()
            .all(|key| object.get(*key).is_none_or(Value::is_boolean))
    };
    let items = &["context", "session", "workspace"][..if global { 3 } else { 2 }];
    let mode = |v: &Value| v.as_str().and_then(PermissionMode::parse_choice).is_some();
    let authorities = |v: &Value| skill_symlink_authorities(v).is_ok();
    let history = |v: &Value| v.as_object().is_some_and(|o| bools(o, &["enabled"]));
    let effort = |v: &Value| v.is_null() || v.as_str().and_then(Effort::parse).is_some();
    let status_line = |v: &Value| v.as_object().map_or(!global, |o| bools(o, items));
    // Its newer name's is ignored where it is no object, in either layer
    // (`config_runtime.zig:3041-3043@v0.0.21`).
    let renamed = |v: &Value| v.as_object().is_none_or(|o| bools(o, items));
    let switches = ["turn_end", "attention_required", "max"];
    let notifications = |v: &Value| v.as_object().is_some_and(|o| bools(o, &switches));
    let table = |v: &Value| RuleSet::parse(v).is_ok();
    let steps = |v: &Value| v.as_i64().is_some_and(|steps| steps >= 0);
    // A key, whether its value is one fx's parse takes, whether its error refuses.
    type Check<'a> = (&'a str, &'a dyn Fn(&Value) -> bool, bool);
    let checks: [Check; 18] = [
        ("permission_mode", &mode, true),
        ("yolo_acknowledged", &Value::is_boolean, true),
        ("context_limits", &fx_context_limits, false),
        (FAST_MODE_KEY, &Value::is_boolean, true),
        (ULTRAFAST_MODE_KEY, &Value::is_boolean, true),
        (FAST_MODE_MODEL_BOUND_KEY, &Value::is_boolean, true),
        (SLASH_MENU_CATEGORIES_KEY, &Value::is_boolean, true),
        (COLLAPSE_TOOL_CALLS_KEY, &Value::is_boolean, true),
        (SESSION_TITLES_KEY, &Value::is_boolean, true),
        (SKILL_SYMLINK_AUTHORITIES_KEY, &authorities, false),
        (PROMPT_HISTORY_KEY, &history, true),
        (EFFORT_KEY, &effort, true),
        (STATUS_LINE_KEY, &status_line, true),
        (STATUS_LINE_ALIAS, &renamed, true),
        (THEME_KEY, &Value::is_string, true),
        (NOTIFICATIONS_KEY, &notifications, true),
        (PERMISSION_KEY, &table, true),
        ("max_agent_steps", &steps, true),
    ];
    checks
        .iter()
        .find(|(key, valid, _)| layer.get(*key).is_some_and(|value| !valid(value)))
        .map(|(_, _, refuses)| *refuses)
}

/// A `model` fx's parse refuses (`:1651-1656`), and its error's name.
fn fx_model_error(layer: &Layer) -> Option<&'static str> {
    match layer.get("model")? {
        Value::String(model) if fx_valid_model(model) => None,
        Value::String(_) => Some("InvalidModelValue"),
        _ => Some("InvalidModelType"),
    }
}

/// The routing keys' first error (`:1658-1686`), or the preferences they name:
/// `provider` a name [`fx_provider`] reads; `models` such names to models
/// `validateModel` takes, one preference per provider (a built-in in any
/// case), at most 35 with what a whole parse names first: the `model`'s
/// Gateway, fx's `codex_model` and `grok_model` (`model_preferences.zig:25-33`).
fn fx_routing(layer: &Layer, whole: bool) -> Result<Vec<String>, &'static str> {
    match layer.get(PROVIDER_KEY) {
        Some(Value::String(name)) if fx_provider(name).is_none() => {
            return Err("InvalidProviderValue")
        }
        Some(Value::String(_)) | None => {}
        Some(_) => return Err("InvalidProviderType"),
    }
    let mut named: Vec<String> = ["model", "codex_model", "grok_model"]
        .into_iter()
        .zip(["gateway", "codex", "grok"])
        .filter(|(key, _)| whole && layer.contains_key(*key))
        .map(|(_, provider)| provider.to_string())
        .collect();
    let models = match layer.get(MODELS_KEY) {
        Some(Value::Object(models)) => models,
        Some(_) => return Err("InvalidModelType"),
        None => return Ok(named),
    };
    for (name, model) in models {
        let provider = match fx_provider(name) {
            Some(true) => name.to_ascii_lowercase(),
            Some(false) => name.clone(),
            None => return Err("InvalidProviderValue"),
        };
        match model {
            Value::String(model) if !fx_valid_model(model) => return Err("InvalidModelValue"),
            Value::String(_) if named.contains(&provider) => {}
            Value::String(_) if named.len() == FX_MAX_PREFERENCES => {
                return Err("TooManyModelPreferences")
            }
            Value::String(_) => named.push(provider),
            _ => return Err("InvalidModelType"),
        }
    }
    Ok(named)
}

/// fx's `model_provider.parse` (`model_provider.zig:106-114`): `Some(true)` a
/// built-in in any case, `Some(false)` a name to look up among configured
/// connections (`validate_id`, `configured_provider.zig:290-299`), `None`
/// neither.
fn fx_provider(name: &str) -> Option<bool> {
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "gateway" | "codex" | "grok"
    ) {
        return Some(true);
    }
    let bytes = name.as_bytes();
    let id = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    (bytes.len() <= FX_MAX_ID_BYTES
        && bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.iter().all(id))
    .then_some(false)
}

/// fx's `validateModel` (`settings_store.zig:894-902`): 1-1024 bytes, no
/// blank of ` \t\r\n` around it, no ASCII control. Not xfx's own rule
/// ([`usable_model`]), which trims and stops at 200 bytes and one word.
fn fx_valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= FX_MAX_MODEL_BYTES
        && model.trim_matches([' ', '\t', '\r', '\n']) == model
        && !model.bytes().any(|byte| byte.is_ascii_control())
}

/// fx's `context_limits` (`context_limits.zig:178-204`, names `:5-16`): an
/// object of its eleven names to a non-negative integer, `off` in any case,
/// or decimal digits with `_` between them (`parseUnsigned`).
fn fx_context_limits(value: &Value) -> bool {
    const NAMES: &str = "skill_description_bytes skill_catalog_bytes skill_chunk_bytes \
        skill_file_bytes mcp_description_bytes mcp_search_result_bytes \
        mcp_server_instructions_bytes mcp_selected_schema_bytes project_instruction_file_bytes \
        project_instructions_total_bytes image_adapter_output_bytes";
    let digits = |raw: &str| {
        !raw.starts_with('_')
            && !raw.ends_with('_')
            && raw.bytes().all(|b| b.is_ascii_digit() || b == b'_')
            && raw.replace('_', "").parse::<u64>().is_ok()
    };
    value.as_object().is_some_and(|limits| {
        limits.iter().all(|(name, limit)| {
            NAMES.split_whitespace().any(|known| known == name)
                && match limit {
                    Value::Number(bytes) => bytes.as_i64().is_some_and(|bytes| bytes >= 0),
                    Value::String(raw) => raw.eq_ignore_ascii_case("off") || digits(raw),
                    _ => false,
                }
        })
    })
}

/// What fx v0.0.16 makes of the profile before it reads a byte of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProfileOpen {
    /// No `~/.xfx`, or no settings file in it: nothing to refuse.
    Absent,
    /// `durable_path_unsafe`: fx opens nothing there.
    Unsafe,
    /// An open fails, or the opened file cannot be made blocking
    /// (`makeFileBlocking`, `io.zig:289-315`): `malformed_settings`.
    Unopenable,
    /// Group or other may write to it: fx does not read it
    /// (`private_state_permissions_unsupported`, the layer absent), so what it
    /// holds refuses nothing.
    NotRead,
    /// Opened to be read: what it holds decides.
    Read,
}

/// fx's read-only load of the profile, on descriptors as fx keeps it
/// (`initFromHome`, `settings_store.zig:340-391@481104fd`; `loadRawPrimary`,
/// `:716-748`; `openExistingRegularFile`, `io.zig:170-180`, `:213-286`):
/// HOME opened as a directory; `~/.xfx` opened in it without following a
/// link, the descriptor's kind, then its mode; the settings file looked at
/// without following a link (kind, links), then opened without following a
/// link or waiting on a FIFO, the descriptor's kind and links again, made
/// blocking, then its mode. A file that passes is handed back open and read from that
/// descriptor ([`read_user_layer`]), whatever the path names by then.
#[cfg(unix)]
fn profile_open(home: &Path) -> (ProfileOpen, Option<fs::File>) {
    use rustix::fs::{fstat, openat, statat, AtFlags, Mode, OFlags, CWD};
    use rustix::io::Errno;

    let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    // HOME is followed, as fx's `openDirAbsolute` follows it; only a missing
    // one is no profile (`settings_store.zig:342-348`).
    let home = match openat(CWD, home, directory, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return (ProfileOpen::Absent, None),
        Err(_) => return (ProfileOpen::Unopenable, None),
    };
    let dir = match openat(
        &home,
        PROFILE_DIR_NAME,
        directory | OFlags::NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return (ProfileOpen::Absent, None),
        Err(Errno::NOTDIR | Errno::LOOP) => return (ProfileOpen::Unsafe, None),
        Err(_) => return (ProfileOpen::Unopenable, None),
    };
    match fstat(&dir) {
        Ok(stat) if !is_kind(&stat, rustix::fs::FileType::Directory) => {
            return (ProfileOpen::Unsafe, None)
        }
        Ok(stat) if open_to_others(&stat) => return (ProfileOpen::NotRead, None),
        Ok(_) => {}
        Err(_) => return (ProfileOpen::Unopenable, None),
    }
    match statat(&dir, USER_SETTINGS_FILE, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if !sole_regular(&stat) => return (ProfileOpen::Unsafe, None),
        Ok(_) => {}
        Err(Errno::NOENT) => return (ProfileOpen::Absent, None),
        Err(_) => return (ProfileOpen::Unopenable, None),
    }
    open_settings(&dir, USER_SETTINGS_FILE)
}

/// The settings file's open, [`profile_open`]'s last step (`io.zig:238-261`).
#[cfg(unix)]
fn open_settings(dir: &std::os::fd::OwnedFd, name: &str) -> (ProfileOpen, Option<fs::File>) {
    use rustix::fs::{fstat, openat, Mode, OFlags};
    use rustix::io::Errno;

    let flags =
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let fd = match openat(dir, name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return (ProfileOpen::Absent, None),
        Err(Errno::NXIO | Errno::LOOP | Errno::NOTDIR) => return (ProfileOpen::Unsafe, None),
        Err(_) => return (ProfileOpen::Unopenable, None),
    };
    match fstat(&fd) {
        Ok(stat) if !sole_regular(&stat) => (ProfileOpen::Unsafe, None),
        Ok(_) if !blocking(&fd) => (ProfileOpen::Unopenable, None),
        Ok(stat) if open_to_others(&stat) => (ProfileOpen::NotRead, None),
        Ok(_) => (ProfileOpen::Read, Some(fs::File::from(fd))),
        Err(_) => (ProfileOpen::Unopenable, None),
    }
}

/// Opened without waiting, read blocking again (`io.zig:262`).
#[cfg(unix)]
fn blocking(fd: impl std::os::fd::AsFd) -> bool {
    use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
    fcntl_getfl(&fd).is_ok_and(|flags| fcntl_setfl(&fd, flags - OFlags::NONBLOCK).is_ok())
}

/// A regular file with no other name. None at all is a snapshot fx reads: a
/// lookup racing a rename over the file, as xfx's own save does, returns the
/// replaced file (`io.zig:221-224`, `:281-286`; as `usage::cache`'s).
#[cfg(unix)]
fn sole_regular(stat: &rustix::fs::Stat) -> bool {
    is_kind(stat, rustix::fs::FileType::RegularFile) && stat.st_nlink <= 1
}

#[cfg(unix)]
fn is_kind(stat: &rustix::fs::Stat, kind: rustix::fs::FileType) -> bool {
    rustix::fs::FileType::from_raw_mode(stat.st_mode) == kind
}

/// Group or other may write to it (`mode & 0o022`, `settings_store.zig:763-765`).
/// The mask takes `st_mode`'s own type -- `mode_t`, a `u16` on macOS and a
/// `u32` on Linux -- so neither OS converts, and neither OS's clippy reads
/// a conversion to the same type.
#[cfg(unix)]
fn open_to_others(stat: &rustix::fs::Stat) -> bool {
    stat.st_mode & 0o022 != 0
}

/// Without descriptors to hold, the file is opened by its path and its
/// content decides.
#[cfg(not(unix))]
fn profile_open(home: &Path) -> (ProfileOpen, Option<fs::File>) {
    match fs::File::open(home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE)) {
        Ok(file) => (ProfileOpen::Read, Some(file)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => (ProfileOpen::Absent, None),
        Err(_) => (ProfileOpen::Unopenable, None),
    }
}

/// The profile layer: read from the descriptor [`profile_open`] checked when
/// it handed one back -- never the path again -- and otherwise, where no
/// launch's refusal turns on what it holds, as any layer is read.
fn read_user_layer(
    opened: Option<fs::File>,
    path: Option<&Path>,
    diagnostics: &mut Vec<Diagnostic>,
) -> LayerRead {
    match (opened, path) {
        (Some(file), _) => read_opened(file, ConfigLayer::User, diagnostics),
        (None, Some(path)) => read_layer(path, ConfigLayer::User, diagnostics),
        (None, None) => LayerRead::absent(),
    }
}

/// What the settings at `path` name as the theme now, in the workspace's own
/// entry first as at launch: `Some(None)` where they name none, and `None` for
/// a file that is there and does not read, which says nothing.
pub(crate) fn saved_theme(path: &Path, workspace_root: &Path) -> Option<Option<String>> {
    let mut unsaid = Vec::new();
    let layer = read_layer(path, ConfigLayer::User, &mut unsaid);
    if layer.present && layer.object.is_none() {
        return None;
    }
    let object = layer.object.unwrap_or_default();
    let named = |object: &Layer| {
        let theme = object.get(THEME_KEY)?.as_str()?;
        (!theme.is_empty()).then(|| theme.to_string())
    };
    let entry = exact_workspace_entry(&object, workspace_root, &mut unsaid)
        .ok()
        .flatten();
    Some(entry.and_then(named).or_else(|| named(&object)))
}

/// Reads one settings file, recording why it was rejected and whether it was
/// there at all: looked at first, following a link, so only a regular file
/// is opened (fx's `readOptionalFile`, `config_runtime.zig:1415-1429`), then
/// read from the descriptor opened ([`read_opened`]).
fn read_layer(path: &Path, layer: ConfigLayer, diagnostics: &mut Vec<Diagnostic>) -> LayerRead {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NONBLOCK | libc::O_NOCTTY,
    );
    let opened = match fs::metadata(path) {
        Ok(metadata) if !metadata.is_file() => Ok(None),
        Ok(_) => options.open(path).map(Some),
        Err(err) => Err(err),
    };
    let cause = match opened {
        Ok(Some(file)) => return read_opened(file, layer, diagnostics),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return LayerRead::absent(),
        Ok(None) => DiagnosticCause::MalformedSettings,
        Err(_) => DiagnosticCause::UnreadableSettings,
    };
    diagnostics.push(Diagnostic::new(layer, cause));
    LayerRead::rejected()
}

/// One settings layer from an open file: a regular file within
/// [`MAX_SETTINGS_BYTES`] holding one JSON object.
fn read_opened(file: fs::File, layer: ConfigLayer, diagnostics: &mut Vec<Diagnostic>) -> LayerRead {
    use std::io::Read;

    let reject = |diagnostics: &mut Vec<Diagnostic>, cause| {
        diagnostics.push(Diagnostic::new(layer, cause));
        LayerRead::rejected()
    };
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(_) => return reject(diagnostics, DiagnosticCause::UnreadableSettings),
    };
    if !metadata.is_file() {
        return reject(diagnostics, DiagnosticCause::MalformedSettings);
    }
    #[cfg(unix)]
    if !blocking(&file) {
        return reject(diagnostics, DiagnosticCause::UnreadableSettings);
    }
    if metadata.len() > MAX_SETTINGS_BYTES as u64 {
        return reject(diagnostics, DiagnosticCause::SettingsTooLarge);
    }
    let mut bytes = Vec::new();
    match (&file)
        .take(MAX_SETTINGS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
    {
        Ok(read) if read > MAX_SETTINGS_BYTES => {
            return reject(diagnostics, DiagnosticCause::SettingsTooLarge)
        }
        Ok(_) => {}
        Err(_) => return reject(diagnostics, DiagnosticCause::UnreadableSettings),
    }
    // Bytes that are not UTF-8 are a parse error to fx, as any bad byte
    // (`std.json`'s scanner takes valid UTF-8 only): the file read, and is
    // malformed.
    let Ok(text) = String::from_utf8(bytes) else {
        return reject(diagnostics, DiagnosticCause::MalformedSettings);
    };
    // fx's parse, not serde_json's: no depth limit, a number past `f64`
    // kept, a key twice refused at any depth ([`layer_json`]).
    match layer_json::object(&text) {
        Some(object) => LayerRead::loaded(object),
        None => reject(diagnostics, DiagnosticCause::MalformedSettings),
    }
}

/// The object the profile settings file at `path` holds, read the way a
/// launch reads a layer ([`read_layer`]): `Ok(None)` when there is no file,
/// and the cause when it is there and does not read. For a reader that only
/// reads -- the saved MCP choices ([`crate::mcp::config::load_choices`]):
/// what [`layer_json`] keeps of a number past `f64`, or of a value nested past
/// 127, is no value to write back.
pub fn read_profile_object(
    path: &Path,
) -> Result<Option<serde_json::Map<String, Value>>, DiagnosticCause> {
    let mut diagnostics = Vec::new();
    let read = read_layer(path, ConfigLayer::User, &mut diagnostics);
    match (read.object, diagnostics.first()) {
        (Some(object), _) => Ok(Some(object)),
        (None, Some(diagnostic)) => Err(diagnostic.cause),
        (None, None) => Ok(None),
    }
}

/// Why the profile settings file at `path` does not read **now**, if it is
/// there and does not: read the way a launch reads it ([`read_layer`]), and
/// nothing kept of what it holds.
///
/// The TUI's `/status` panel asks it once, at open, and says the cause's
/// label in a `Settings` row (`openStatusSnapshot`'s `loadMergedSettings`,
/// `vercel-labs/fx@481104fd src/core/session/session_commands.zig:283-296`).
/// A missing file is no error: a profile nobody wrote reads as the defaults.
pub fn unreadable_profile_settings(path: &Path) -> Option<DiagnosticCause> {
    let mut diagnostics = Vec::new();
    let read = read_layer(path, ConfigLayer::User, &mut diagnostics);
    if read.object.is_some() {
        return None;
    }
    diagnostics.first().map(|diagnostic| diagnostic.cause)
}

/// The word the `/status` panel's `Settings` row gives for `cause`:
/// upstream's error name where upstream has one for the same condition --
/// `InvalidSettingsFormat` for a file that is not a JSON object,
/// `StreamTooLong` for one past the size ceiling (`loadMergedSettings`,
/// `vercel-labs/fx@481104fd src/core/config/config_runtime.zig:1364-1365`,
/// `:1427`) -- and xfx's own label otherwise: a file that could not be read
/// is an operating-system error upstream names and this reader does not keep.
pub fn settings_error_name(cause: DiagnosticCause) -> &'static str {
    match cause {
        DiagnosticCause::MalformedSettings => "InvalidSettingsFormat",
        DiagnosticCause::SettingsTooLarge => "StreamTooLong",
        other => other.label(),
    }
}

/// Resolves the bearer credential from the environment.
///
/// Only these two variables are consulted, in this order, and only when nonblank
/// (design: "Credential precedence is nonblank `VERCEL_OIDC_TOKEN`, then nonblank
/// `AI_GATEWAY_API_KEY`").
fn resolve_credential(env: &Environment) -> Option<Credential> {
    for (key, source) in [
        (ENV_OIDC_TOKEN, CredentialSource::VercelOidcToken),
        (ENV_GATEWAY_KEY, CredentialSource::AiGatewayApiKey),
    ] {
        if let Some(secret) = env.nonblank(key) {
            return Some(Credential {
                source,
                secret: std::sync::Arc::new(Secret(secret.to_string())),
            });
        }
    }
    None
}

/// In a unit test, this environment as the process (`crate::test_env`).
#[cfg(test)]
impl Environment {
    /// A fake process whose home and variables are this environment's: what
    /// a runtime built from it reads wherever it would read the process.
    pub(crate) fn fake_process(&self) -> crate::test_env::FakeProcess {
        let process = self.vars.iter().fold(
            crate::test_env::FakeProcess::new(),
            |process, (name, value)| process.var(name, value),
        );
        match &self.home {
            Some(home) => process.home(home),
            None => process,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_mode_labels_round_trip() {
        for mode in [
            PermissionMode::Ask,
            PermissionMode::Auto,
            PermissionMode::Yolo,
        ] {
            assert_eq!(PermissionMode::parse(mode.label()), Some(mode));
        }
        assert_eq!(PermissionMode::parse("keychain"), None);
        assert_eq!(PermissionMode::parse(""), None);
    }

    #[test]
    fn a_typed_mode_reads_upstreams_words_in_any_case() {
        // `types.zig:2375-2382@481104fd`, and fx's own table for it
        // (`config_runtime.zig:3149-3162`): `full-access`, `full access` and
        // `yolo` are the third mode, case-insensitively, and so are the other
        // two; nothing is trimmed.
        for (typed, mode) in [
            ("ask", PermissionMode::Ask),
            ("ASK", PermissionMode::Ask),
            ("auto", PermissionMode::Auto),
            ("Auto", PermissionMode::Auto),
            ("full-access", PermissionMode::Yolo),
            ("Full-Access", PermissionMode::Yolo),
            ("FULL-ACCESS", PermissionMode::Yolo),
            ("full access", PermissionMode::Yolo),
            ("Full Access", PermissionMode::Yolo),
            ("yolo", PermissionMode::Yolo),
            ("YOLO", PermissionMode::Yolo),
        ] {
            assert_eq!(PermissionMode::parse_choice(typed), Some(mode), "{typed:?}");
        }
        for typed in [
            "",
            "reset",
            "full",
            "fullaccess",
            "full  access",
            "remember",
            "danger",
            " full-access",
            "full-access ",
            " default",
            "  auto ",
            " ask",
            "ask\n",
        ] {
            assert_eq!(PermissionMode::parse_choice(typed), None, "{typed:?}");
        }
        // The wire grammar is not widened by it: a session log that says
        // `Full Access` is not one xfx wrote.
        assert_eq!(PermissionMode::parse("full-access"), None);
        assert_eq!(PermissionMode::parse("YOLO"), None);
    }

    #[test]
    fn the_mode_that_skips_every_check_reads_full_access_and_records_yolo() {
        assert_eq!(PermissionMode::Ask.display_label(), "ask");
        assert_eq!(PermissionMode::Auto.display_label(), "auto");
        assert_eq!(PermissionMode::Yolo.display_label(), "full access");
        assert_eq!(PermissionMode::Yolo.label(), "yolo");
    }

    #[test]
    fn the_preferences_the_shell_writes_are_read_back_from_the_profile_only() {
        // The round trip `/permissions` depends on: what the profile writer
        // puts down is what the next launch resolves, through the loader and
        // not through a second reading of the file.
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let env = Environment::new(Some(home.path().to_path_buf()), BTreeMap::new());
        let fresh = RuntimeConfig::load_with(&env, workspace.path()).expect("load");
        assert_eq!(fresh.permission_mode, PermissionMode::Auto);
        assert!(!fresh.yolo_acknowledged);

        let path = fresh.user_settings_path.clone().expect("a profile path");
        crate::provider::profile::write_preference(
            &path,
            &["permission_mode"],
            Value::String(PermissionMode::Yolo.label().to_string()),
        )
        .expect("write the mode");
        crate::provider::profile::write_preference(
            &path,
            &["yolo_acknowledged"],
            Value::Bool(true),
        )
        .expect("write the acknowledgement");
        let reloaded = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
        assert_eq!(reloaded.permission_mode, PermissionMode::Yolo);
        assert_eq!(reloaded.sources.permission_mode, SettingSource::UserGlobal);
        assert!(reloaded.yolo_acknowledged);
        assert!(
            reloaded.diagnostics.is_empty(),
            "{:?}",
            reloaded.diagnostics
        );

        // A repository cannot say its cloner has been warned.
        std::fs::write(
            workspace.path().join(PROJECT_SETTINGS_FILE),
            r#"{"yolo_acknowledged":false}"#,
        )
        .expect("project file");
        let shadowed = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
        assert!(shadowed.yolo_acknowledged);
        assert!(shadowed
            .diagnostics
            .iter()
            .any(|d| d.ignored_setting_key() == Some("yolo_acknowledged")));

        // And a value of the wrong type is a diagnostic, not a yes.
        std::fs::write(&path, r#"{"yolo_acknowledged":"yes"}"#).expect("rewrite");
        let refused = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
        assert!(!refused.yolo_acknowledged);
        assert!(refused.diagnostics.iter().any(|d| {
            d.cause == DiagnosticCause::InvalidValue
                && d.setting_key.as_deref() == Some("yolo_acknowledged")
        }));
    }

    #[test]
    fn a_mode_is_read_with_fxs_parse_wherever_a_person_writes_one() {
        // fx reads the settings key (`config_runtime.zig:1691@481104fd`), this
        // workspace's entry, and `FX_PERMISSION_MODE`
        // (`app_lifecycle.zig:1556-1560`) with one parse (`types.zig:2375-2382`):
        // any case, three spellings of the third, nothing trimmed. A value it
        // does not take leaves what was below it.
        let root = tempfile::tempdir().expect("a root");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(home.join(PROFILE_DIR_NAME)).expect("a profile home");
        fs::create_dir_all(&workspace).expect("a workspace");
        let canonical = workspace.canonicalize().expect("canonical");
        let key = serde_json::to_string(canonical.to_str().expect("utf-8")).expect("a key");
        let settings = home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE);
        let load = |profile: String, vars: &[(&str, &str)]| {
            fs::write(&settings, profile).expect("a profile");
            let vars = vars.iter().map(|(k, v)| (k.to_string(), v.to_string()));
            let env = Environment::new(Some(home.clone()), vars.collect());
            RuntimeConfig::load_with(&env, &workspace).expect("load")
        };
        let invalid = |config: &RuntimeConfig, key: &str| {
            config.diagnostics.iter().any(|d| {
                d.cause == DiagnosticCause::InvalidValue && d.setting_key.as_deref() == Some(key)
            })
        };
        for (word, mode) in [
            ("ASK", Some(PermissionMode::Ask)),
            ("Auto", Some(PermissionMode::Auto)),
            ("FULL-ACCESS", Some(PermissionMode::Yolo)),
            ("Full Access", Some(PermissionMode::Yolo)),
            ("YOLO", Some(PermissionMode::Yolo)),
            ("sometimes", None),
            (" ask", None),
            ("full", None),
        ] {
            let quoted = serde_json::to_string(word).expect("a value");
            // The profile's key: one fx's parse refuses leaves the default.
            let global = load(format!(r#"{{"permission_mode": {quoted}}}"#), &[]);
            let want = mode.unwrap_or(PermissionMode::Auto);
            assert_eq!(global.permission_mode, want, "{word:?}");
            assert_eq!(
                invalid(&global, "permission_mode"),
                mode.is_none(),
                "{word:?}"
            );
            // Below the entry and the variable, a mode other than the word's,
            // and other than ` ask` would be if it were trimmed.
            let base = if word.trim().eq_ignore_ascii_case("ask") {
                PermissionMode::Auto
            } else {
                PermissionMode::Ask
            };
            let want = mode.unwrap_or(base);
            let entry = load(
                format!(
                    r#"{{"permission_mode": "{}", "workspaces": {{{key}: {{"permission_mode": {quoted}}}}}}}"#,
                    base.label()
                ),
                &[],
            );
            assert_eq!(entry.permission_mode, want, "entry {word:?}");
            let profile = format!(r#"{{"permission_mode": "{}"}}"#, base.label());
            let env = load(profile, &[(ENV_PERMISSION_MODE, word)]);
            assert_eq!(env.permission_mode, want, "variable {word:?}");
            assert_eq!(
                invalid(&env, ENV_PERMISSION_MODE),
                mode.is_none(),
                "{word:?}"
            );
        }
        // A blank variable is no override and no complaint.
        let blank = load(
            r#"{"permission_mode": "ask"}"#.to_string(),
            &[(ENV_PERMISSION_MODE, " ")],
        );
        assert_eq!(blank.permission_mode, PermissionMode::Ask);
        assert!(!invalid(&blank, ENV_PERMISSION_MODE));
    }

    #[test]
    fn the_settings_menus_switches_round_trip_through_the_profile_only() {
        // `/settings`' `Slash menu categories`, `Collapse tool calls`
        // and `Prompt history`: upstream's keys and
        // defaults (`settings_catalog.zig:61-65`), written by the profile
        // writer and read back by the next launch.
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let env = Environment::new(Some(home.path().to_path_buf()), BTreeMap::new());
        let fresh = RuntimeConfig::load_with(&env, workspace.path()).expect("load");
        assert!(fresh.slash_menu_categories);
        assert!(!fresh.collapse_tool_calls);
        assert!(fresh.prompt_history);

        let path = fresh.user_settings_path.clone().expect("a profile path");
        for (key, on) in [
            (&[SLASH_MENU_CATEGORIES_KEY][..], false),
            (&[COLLAPSE_TOOL_CALLS_KEY][..], true),
            (&[PROMPT_HISTORY_KEY, "enabled"][..], false),
        ] {
            crate::provider::profile::write_preference(&path, key, Value::Bool(on)).expect("write");
        }
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(
            written,
            serde_json::json!({
                "slash_menu_categories": false,
                "collapse_tool_calls": true,
                "prompt_history": {"enabled": false}
            })
        );
        let reloaded = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
        assert!(!reloaded.slash_menu_categories);
        assert!(reloaded.collapse_tool_calls);
        assert!(!reloaded.prompt_history);
        assert!(
            reloaded.diagnostics.is_empty(),
            "{:?}",
            reloaded.diagnostics
        );

        // A repository cannot choose them for whoever clones it.
        std::fs::write(
            workspace.path().join(PROJECT_SETTINGS_FILE),
            r#"{"slash_menu_categories":true,"collapse_tool_calls":false,"prompt_history":{"enabled":true}}"#,
        )
        .expect("project file");
        let shadowed = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
        assert!(!shadowed.slash_menu_categories);
        assert!(shadowed.collapse_tool_calls);
        assert!(!shadowed.prompt_history);
        for key in [
            SLASH_MENU_CATEGORIES_KEY,
            COLLAPSE_TOOL_CALLS_KEY,
            PROMPT_HISTORY_KEY,
        ] {
            assert!(
                shadowed
                    .diagnostics
                    .iter()
                    .any(|d| d.ignored_setting_key() == Some(key)),
                "{key}: {:?}",
                shadowed.diagnostics
            );
        }

        // A value of the wrong type is a diagnostic and the default.
        std::fs::remove_file(workspace.path().join(PROJECT_SETTINGS_FILE)).expect("remove");
        std::fs::write(
            &path,
            r#"{"slash_menu_categories":"no","collapse_tool_calls":1,"prompt_history":false}"#,
        )
        .expect("rewrite");
        let refused = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
        assert!(refused.slash_menu_categories);
        assert!(!refused.collapse_tool_calls);
        assert!(refused.prompt_history);
        for key in [
            SLASH_MENU_CATEGORIES_KEY,
            COLLAPSE_TOOL_CALLS_KEY,
            "prompt_history.enabled",
        ] {
            assert!(
                refused.diagnostics.iter().any(|d| {
                    d.cause == DiagnosticCause::InvalidValue
                        && d.setting_key.as_deref() == Some(key)
                }),
                "{key}: {:?}",
                refused.diagnostics
            );
        }
        // Keys upstream keeps beside `enabled` are not this reader's to judge.
        std::fs::write(&path, r#"{"prompt_history":{"future":1}}"#).expect("rewrite");
        let future = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
        assert!(future.prompt_history);
        assert!(future.diagnostics.is_empty(), "{:?}", future.diagnostics);
    }

    #[test]
    fn session_titles_are_on_unless_the_profile_turns_them_off() {
        // `/settings`' `Session titles`: upstream's key and default
        // (`settings_catalog.zig:63`, `app_lifecycle.zig:811`), profile-only
        // as upstream's is (`isProfileOnlySettingKey`, `config_runtime.zig:850`).
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let env = Environment::new(Some(home.path().to_path_buf()), BTreeMap::new());
        let fresh = RuntimeConfig::load_with(&env, workspace.path()).expect("load");
        assert!(fresh.session_titles);

        let path = fresh.user_settings_path.clone().expect("a profile path");
        crate::provider::profile::write_preference(
            &path,
            &[SESSION_TITLES_KEY],
            Value::Bool(false),
        )
        .expect("write");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "{\n  \"session_titles\": false\n}\n"
        );
        let off = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
        assert!(!off.session_titles);
        assert!(off.diagnostics.is_empty(), "{:?}", off.diagnostics);

        // A repository cannot turn them back on for whoever clones it.
        std::fs::write(
            workspace.path().join(PROJECT_SETTINGS_FILE),
            r#"{"session_titles":true}"#,
        )
        .expect("project file");
        let shadowed = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
        assert!(!shadowed.session_titles);
        assert!(shadowed
            .diagnostics
            .iter()
            .any(|d| d.ignored_setting_key() == Some(SESSION_TITLES_KEY)));

        // A value of the wrong type is a diagnostic and the default.
        std::fs::remove_file(workspace.path().join(PROJECT_SETTINGS_FILE)).expect("remove");
        std::fs::write(&path, r#"{"session_titles":"no"}"#).expect("rewrite");
        let refused = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
        assert!(refused.session_titles);
        assert!(refused.diagnostics.iter().any(|d| {
            d.cause == DiagnosticCause::InvalidValue
                && d.setting_key.as_deref() == Some(SESSION_TITLES_KEY)
        }));
    }

    #[test]
    fn permission_mode_parsing_tolerates_surrounding_whitespace() {
        assert_eq!(
            PermissionMode::parse("  yolo \n"),
            Some(PermissionMode::Yolo)
        );
    }

    #[test]
    fn the_configuration_environment_never_formats_either_token() {
        let env = Environment::new(
            None,
            [
                (ENV_OIDC_TOKEN.to_owned(), "fixture-oidc".to_owned()),
                (ENV_GATEWAY_KEY.to_owned(), "fixture-key".to_owned()),
            ]
            .into(),
        );
        assert!(!format!("{env:?}").contains("fixture-"));
    }

    #[test]
    fn a_credential_never_renders_its_secret() {
        let credential = Credential {
            source: CredentialSource::VercelOidcToken,
            secret: std::sync::Arc::new(Secret("super-secret".to_string())),
        };
        let rendered = format!("{credential:?}");
        assert!(!rendered.contains("super-secret"), "{rendered}");
        assert!(rendered.contains("VercelOidcToken"), "{rendered}");
    }

    #[test]
    fn profile_settings_that_do_not_read_now_say_why_and_a_missing_file_is_none() {
        let dir = tempfile::tempdir().expect("a profile");
        let path = dir.path().join(USER_SETTINGS_FILE);
        assert_eq!(unreadable_profile_settings(&path), None, "no file");
        fs::write(&path, "{\"model\":\"acme/model-9\"}").expect("write");
        assert_eq!(unreadable_profile_settings(&path), None, "a good file");
        fs::write(&path, "{\"model\":").expect("write");
        assert_eq!(
            unreadable_profile_settings(&path),
            Some(DiagnosticCause::MalformedSettings)
        );
        fs::write(&path, "[1]").expect("write");
        assert_eq!(
            unreadable_profile_settings(&path),
            Some(DiagnosticCause::MalformedSettings),
            "not an object"
        );
        fs::remove_file(&path).expect("remove");
        fs::create_dir(&path).expect("a directory in its place");
        assert_eq!(
            unreadable_profile_settings(&path),
            Some(DiagnosticCause::MalformedSettings)
        );
    }

    #[test]
    fn the_status_panel_says_upstreams_error_name_where_it_has_one() {
        // `cap: p5-panels-status-badsettings-40x120-open`, fx v0.0.16:
        // `Settings  couldn't be read: InvalidSettingsFormat`.
        assert_eq!(
            settings_error_name(DiagnosticCause::MalformedSettings),
            "InvalidSettingsFormat"
        );
        assert_eq!(
            settings_error_name(DiagnosticCause::SettingsTooLarge),
            "StreamTooLong"
        );
        assert_eq!(
            settings_error_name(DiagnosticCause::UnreadableSettings),
            "unreadable_settings"
        );
    }

    #[test]
    fn blank_environment_values_are_treated_as_absent() {
        let env = Environment::new(
            None,
            BTreeMap::from([
                (ENV_MODEL.to_string(), "  \t ".to_string()),
                (ENV_GATEWAY_KEY.to_string(), "value".to_string()),
            ]),
        );
        assert_eq!(env.nonblank(ENV_MODEL), None);
        assert_eq!(env.nonblank(ENV_GATEWAY_KEY), Some("value"));
        assert_eq!(env.nonblank("XFX_ABSENT"), None);
    }

    /// Writes `settings` as the profile under `home`.
    fn write_user_settings(home: &Path, settings: &serde_json::Value) {
        std::fs::create_dir_all(home.join(PROFILE_DIR_NAME)).expect("a profile home");
        std::fs::write(
            home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE),
            settings.to_string(),
        )
        .expect("a profile");
    }

    #[test]
    fn skill_symlink_authorities_are_profile_only_and_a_workspace_entry_replaces_the_global_list() {
        // `skill_symlink_authorities is profile-only and workspace overrides
        // replace the global list` (`config_runtime.zig:2790-2828`).
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let key = workspace
            .path()
            .canonicalize()
            .expect("canonical")
            .to_string_lossy()
            .into_owned();
        write_user_settings(
            home.path(),
            &serde_json::json!({
                "skill_symlink_authorities": ["/opt/global-skills"],
                "workspaces": {key: {"skill_symlink_authorities": ["/opt/workspace-skills"]}}
            }),
        );
        std::fs::write(
            workspace.path().join(PROJECT_SETTINGS_FILE),
            r#"{"skill_symlink_authorities":["/opt/project-skills"]}"#,
        )
        .expect("project");
        let env = Environment::new(
            Some(home.path().to_path_buf()),
            [(
                ENV_SKILL_SYMLINK_AUTHORITIES.to_string(),
                "/nix/store:/opt/skills: relative :/bad/../path".to_string(),
            )]
            .into_iter()
            .collect(),
        );
        let config = RuntimeConfig::load_with(&env, workspace.path()).expect("load");
        assert_eq!(config.skill_symlink_authorities, ["/opt/workspace-skills"]);
        assert!(config.diagnostics.iter().any(|diagnostic| {
            diagnostic.ignored_setting_key() == Some(SKILL_SYMLINK_AUTHORITIES_KEY)
        }));
        // `externalSymlinkAuthorities`' case (`skill_runtime.zig:5841`).
        assert_eq!(
            config.skill_symlink_authorities_env,
            ["/nix/store", "/opt/skills"]
        );
        // Another workspace has the global list.
        let other = tempfile::tempdir().expect("other");
        let config = RuntimeConfig::load_with(&env, other.path()).expect("load");
        assert_eq!(config.skill_symlink_authorities, ["/opt/global-skills"]);
    }

    #[test]
    fn an_unreadable_skill_symlink_authorities_names_no_authority_and_says_why() {
        // `invalid skill_symlink_authorities reports a specific diagnostic`
        // (`config_runtime.zig:2830-2858`) and the four shapes it refuses.
        for bad in [
            serde_json::json!("/nix/store"),
            serde_json::json!([7]),
            serde_json::json!(["relative/skills"]),
            serde_json::json!(["/opt/../etc"]),
            serde_json::json!(vec!["/a"; MAX_SKILL_SYMLINK_AUTHORITIES + 1]),
        ] {
            let home = tempfile::tempdir().expect("home");
            let workspace = tempfile::tempdir().expect("workspace");
            let key = workspace
                .path()
                .canonicalize()
                .expect("canonical")
                .to_string_lossy()
                .into_owned();
            // A valid workspace list does not stand in for a global one that
            // could not be read: authority is never widened by a typo.
            write_user_settings(
                home.path(),
                &serde_json::json!({
                    "skill_symlink_authorities": bad,
                    "workspaces": {key: {"skill_symlink_authorities": ["/opt/ok"]}}
                }),
            );
            let env = Environment::new(Some(home.path().to_path_buf()), BTreeMap::new());
            let config = RuntimeConfig::load_with(&env, workspace.path()).expect("load");
            assert!(config.skill_symlink_authorities.is_empty(), "{bad}");
            let diagnostic = config
                .diagnostics
                .iter()
                .find(|diagnostic| {
                    diagnostic.setting_key.as_deref() == Some(SKILL_SYMLINK_AUTHORITIES_KEY)
                })
                .expect("a diagnostic");
            assert!(diagnostic.detail().contains(
                "skill_symlink_authorities must be an array of at most 32 absolute directory paths without .. components"
            ));
        }
    }

    #[test]
    fn a_later_layer_only_overrides_the_keys_it_sets() {
        let mut settings = Settings {
            model: Some("first".to_string()),
            skill_symlink_authorities: None,
            permission_mode: Some(PermissionMode::Ask),
            yolo_acknowledged: Some(true),
            max_agent_steps: Some(1),
            notification_turn_end: Some(true),
            notification_attention_required: Some(false),
            backend: Some(ProviderId::Llmux),
            backend_source: Some(SettingSource::UserGlobal),
            backend_rejected: None,
            backend_rejected_source: None,
            provider: None,
            provider_source: None,
            provider_rejected: None,
            provider_rejected_source: None,
            models: BTreeMap::new(),
            models_sources: BTreeMap::new(),
            llmux_url: Some("http://127.0.0.1:3456".to_string()),
            llmux_url_rejected: false,
            statusline_context: Some(true),
            statusline_session: None,
            statusline_workspace: None,
            theme: Some("geist".to_string()),
            slash_menu_categories: Some(false),
            collapse_tool_calls: Some(true),
            session_titles: Some(false),
            prompt_history: Some(false),
            effort: Some(crate::provider::effort::Effort::Named("low".to_string())),
            fast_mode: Some(true),
            fast_mode_model_bound: None,
            ultrafast_mode: None,
        };
        let mut sources = Sources::default();
        settings.merge(
            Settings {
                max_agent_steps: Some(2),
                ..Settings::default()
            },
            SettingSource::UserGlobal,
            &mut sources,
        );
        assert_eq!(settings.model.as_deref(), Some("first"));
        assert_eq!(settings.permission_mode, Some(PermissionMode::Ask));
        assert_eq!(settings.yolo_acknowledged, Some(true));
        assert_eq!(settings.max_agent_steps, Some(2));
        assert_eq!(settings.notification_turn_end, Some(true));
        assert_eq!(settings.notification_attention_required, Some(false));
        assert_eq!(settings.backend, Some(ProviderId::Llmux));
        assert_eq!(
            settings.llmux_url.as_deref(),
            Some("http://127.0.0.1:3456"),
            "a layer that says nothing about the backend leaves its url alone"
        );
        assert_eq!(settings.statusline_context, Some(true));
        assert_eq!(settings.theme.as_deref(), Some("geist"));
        assert_eq!(settings.slash_menu_categories, Some(false));
        assert_eq!(settings.collapse_tool_calls, Some(true));
        assert_eq!(settings.session_titles, Some(false));
        assert_eq!(settings.prompt_history, Some(false));
        assert_eq!(
            settings.effort,
            Some(crate::provider::effort::Effort::Named("low".to_string()))
        );
        assert_eq!(sources.max_agent_steps, SettingSource::UserGlobal);
        assert_eq!(sources.model, SettingSource::CompiledDefault);
        assert_eq!(sources.provider, SettingSource::CompiledDefault);
    }

    #[test]
    fn an_explicit_zero_step_limit_is_a_value_not_an_absence() {
        // `0` means unbounded, so the merge must key off presence rather than
        // truthiness; a `if steps > 0` shortcut here would silently restore the
        // compiled bound and cap a turn the user asked to leave uncapped.
        let mut settings = Settings {
            max_agent_steps: Some(9),
            ..Settings::default()
        };
        let mut sources = Sources::default();
        settings.merge(
            Settings {
                max_agent_steps: Some(0),
                ..Settings::default()
            },
            SettingSource::ProcessOverride,
            &mut sources,
        );
        assert_eq!(settings.max_agent_steps, Some(0));
        assert_eq!(sources.max_agent_steps, SettingSource::ProcessOverride);
    }

    #[test]
    fn a_zero_step_limit_survives_parsing_from_every_layer() {
        let object = serde_json::from_str::<Value>(r#"{"max_agent_steps":0}"#).unwrap();
        let object = object.as_object().unwrap();
        let mut diagnostics = Vec::new();
        for kind in [LayerKind::Project, LayerKind::Profile] {
            let settings = parse_layer(object, kind, ConfigLayer::Project, &mut diagnostics);
            assert_eq!(settings.max_agent_steps, Some(0), "{kind:?}");
        }

        let env = Environment::new(
            None,
            BTreeMap::from([(ENV_MAX_AGENT_STEPS.to_string(), "0".to_string())]),
        );
        let settings = parse_environment(&env, &mut diagnostics);
        assert_eq!(settings.max_agent_steps, Some(0));
        assert!(diagnostics.is_empty(), "0 is valid, not a diagnostic");
    }

    #[test]
    fn an_unreadable_backend_is_carried_forward_so_a_turn_can_quote_it() {
        for (body, expected) in [
            (r#"{"backend":"anthropic"}"#, "anthropic"),
            (r#"{"backend":"  weird  "}"#, "weird"),
            // A value of the wrong type has no spelling worth quoting.
            (r#"{"backend":7}"#, ""),
        ] {
            let object = serde_json::from_str::<Value>(body).unwrap();
            let mut diagnostics = Vec::new();
            let settings = parse_layer(
                object.as_object().unwrap(),
                LayerKind::Profile,
                ConfigLayer::User,
                &mut diagnostics,
            );
            assert_eq!(settings.backend, None, "for {body}");
            assert_eq!(
                settings.backend_rejected.as_deref(),
                Some(expected),
                "for {body}"
            );
            assert_eq!(diagnostics.len(), 1, "for {body}");
        }
    }

    #[test]
    fn a_later_layer_that_cannot_be_read_does_not_leave_an_earlier_one_in_charge() {
        // Otherwise a mistyped `backend` in the workspace entry would silently
        // run under whatever the profile said, which is the fallback this whole
        // mechanism exists to refuse.
        let mut settings = Settings {
            backend: Some(ProviderId::Llmux),
            ..Settings::default()
        };
        let mut sources = Sources::default();
        settings.merge(
            Settings {
                backend_rejected: Some("nonsense".to_string()),
                ..Settings::default()
            },
            SettingSource::UserWorkspace,
            &mut sources,
        );
        assert_eq!(settings.backend, None);
        assert_eq!(settings.backend_rejected.as_deref(), Some("nonsense"));
        assert_eq!(sources.provider, SettingSource::UserWorkspace);
    }

    #[test]
    fn the_compiled_default_provider_is_the_gateway() {
        assert_eq!(ProviderId::default(), ProviderId::Gateway);
    }

    #[test]
    fn a_profile_layer_selects_the_provider_and_its_url() {
        let object = serde_json::from_str::<Value>(
            r#"{"backend":"llmux","llmux_url":"http://127.0.0.1:3456"}"#,
        )
        .unwrap();
        let mut diagnostics = Vec::new();
        let settings = parse_layer(
            object.as_object().unwrap(),
            LayerKind::Profile,
            ConfigLayer::User,
            &mut diagnostics,
        );
        assert_eq!(settings.backend, Some(ProviderId::Llmux));
        assert_eq!(settings.llmux_url.as_deref(), Some("http://127.0.0.1:3456"));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    /// A configuration loaded from `home` (with `settings` written into its
    /// profile, when there are any) and a workspace that holds nothing.
    fn loaded_with(settings: Option<&str>, vars: &[(&str, &str)]) -> RuntimeConfig {
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        if let Some(settings) = settings {
            let profile = home.path().join(PROFILE_DIR_NAME);
            fs::create_dir_all(&profile).expect("profile");
            fs::write(profile.join(USER_SETTINGS_FILE), settings).expect("settings");
        }
        let vars = vars
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        RuntimeConfig::load_with(
            &Environment::new(Some(home.path().to_path_buf()), vars),
            workspace.path(),
        )
        .expect("load")
    }

    #[test]
    fn sound_starts_at_upstreams_platform_default_when_nothing_sets_it() {
        // `sound.zig:9-11`: on where fx has a player (macOS), off elsewhere.
        let config = loaded_with(None, &[]);
        assert_eq!(
            config.notifications,
            Notifications::both(cfg!(target_os = "macos"))
        );
        assert_eq!(Notifications::default(), config.notifications);
    }

    #[test]
    fn the_profile_sets_each_sound_switch_on_its_own() {
        let both_off = loaded_with(
            Some(r#"{"notifications":{"turn_end":false,"attention_required":false}}"#),
            &[],
        );
        assert_eq!(both_off.notifications, Notifications::both(false));
        assert!(
            both_off.diagnostics.is_empty(),
            "{:?}",
            both_off.diagnostics
        );
        // One switch set, and the other left at the compiled default; `max`
        // is upstream's and is neither read nor refused.
        let one = loaded_with(
            Some(r#"{"notifications":{"attention_required":true,"max":true}}"#),
            &[],
        );
        assert_eq!(
            one.notifications,
            Notifications {
                turn_end: Notifications::default().turn_end,
                attention_required: true,
            }
        );
        assert!(one.diagnostics.is_empty(), "{:?}", one.diagnostics);
    }

    #[test]
    fn a_workspace_entry_overrides_one_sound_switch_and_keeps_the_other() {
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let root = workspace.path().canonicalize().expect("canonical");
        let profile = home.path().join(PROFILE_DIR_NAME);
        fs::create_dir_all(&profile).expect("profile");
        fs::write(
            profile.join(USER_SETTINGS_FILE),
            serde_json::json!({
                "notifications": {"turn_end": true, "attention_required": false},
                "workspaces": {root.to_str().unwrap(): {"notifications": {"attention_required": true}}}
            })
            .to_string(),
        )
        .expect("settings");
        let config = RuntimeConfig::load_with(
            &Environment::new(Some(home.path().to_path_buf()), BTreeMap::new()),
            workspace.path(),
        )
        .expect("load");
        assert_eq!(config.notifications, Notifications::both(true));
    }

    #[test]
    fn a_mistyped_sound_switch_is_a_diagnostic_and_falls_back() {
        for body in [
            r#"{"notifications":true}"#,
            r#"{"notifications":{"turn_end":1}}"#,
            r#"{"notifications":{"attention_required":"yes"}}"#,
        ] {
            let config = loaded_with(Some(body), &[]);
            assert_eq!(config.notifications, Notifications::default(), "{body}");
            assert_eq!(
                config.diagnostics,
                vec![Diagnostic::with_key(
                    ConfigLayer::User,
                    DiagnosticCause::InvalidValue,
                    NOTIFICATIONS_KEY
                )],
                "{body}"
            );
        }
    }

    #[test]
    fn the_sound_override_decides_where_the_session_starts() {
        // `soundEnvOverride`, `app_lifecycle.zig:1714-1725`: three spellings of
        // off, and every other word that is not blank is on -- over whatever
        // the profile says.
        let profile = Some(r#"{"notifications":{"turn_end":true,"attention_required":true}}"#);
        for off in ["0", "false", "FALSE", "off", "Off", " off "] {
            assert_eq!(
                loaded_with(profile, &[(ENV_SOUND, off)]).notifications,
                Notifications::both(false),
                "{off:?}"
            );
        }
        let quiet = Some(r#"{"notifications":{"turn_end":false,"attention_required":false}}"#);
        for on in ["1", "on", "true", "max", "yes"] {
            assert_eq!(
                loaded_with(quiet, &[(ENV_SOUND, on)]).notifications,
                Notifications::both(true),
                "{on:?}"
            );
        }
        // Blank is absent, as every override here is.
        assert_eq!(
            loaded_with(quiet, &[(ENV_SOUND, "  ")]).notifications,
            Notifications::both(false)
        );
    }

    #[test]
    fn a_project_file_cannot_choose_the_sound() {
        // Upstream lists `notifications` among its profile-only keys
        // (`config_runtime.zig:854`).
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        fs::write(
            workspace.path().join(PROJECT_SETTINGS_FILE),
            r#"{"notifications":{"turn_end":false,"attention_required":false}}"#,
        )
        .expect("project");
        // On every platform the default is the answer, whatever it is there.
        let config = RuntimeConfig::load_with(
            &Environment::new(Some(home.path().to_path_buf()), BTreeMap::new()),
            workspace.path(),
        )
        .expect("load");
        assert_eq!(config.notifications, Notifications::default());
        let ignored: Vec<&str> = config
            .diagnostics
            .iter()
            .filter_map(Diagnostic::ignored_setting_key)
            .collect();
        assert_eq!(ignored, [NOTIFICATIONS_KEY]);
    }

    #[test]
    fn what_write_preference_writes_is_what_the_next_load_reads() {
        // The round trip `/sound` depends on, through the two real functions:
        // the shared writer, and the one reader that decides what a settings
        // file means.
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let env = Environment::new(Some(home.path().to_path_buf()), BTreeMap::new());
        let path = RuntimeConfig::load_with(&env, workspace.path())
            .expect("load")
            .user_settings_path
            .expect("a home has a settings path");
        for on in [true, false, true] {
            for key in ["turn_end", "attention_required"] {
                crate::provider::profile::write_preference(
                    &path,
                    &[NOTIFICATIONS_KEY, key],
                    Value::Bool(on),
                )
                .expect("write");
            }
            let reloaded = RuntimeConfig::load_with(&env, workspace.path()).expect("reload");
            assert_eq!(reloaded.notifications, Notifications::both(on));
            assert!(
                reloaded.diagnostics.is_empty(),
                "{:?}",
                reloaded.diagnostics
            );
        }
    }

    #[test]
    fn a_project_layer_cannot_choose_the_provider_or_its_url() {
        // A checked-in repository must not be able to redirect whoever clones
        // it at an endpoint of its choosing.
        let object = serde_json::from_str::<Value>(
            r#"{"backend":"llmux","llmux_url":"http://127.0.0.1:3456"}"#,
        )
        .unwrap();
        let object = object.as_object().unwrap();
        let mut diagnostics = Vec::new();
        let settings = parse_layer(
            object,
            LayerKind::Project,
            ConfigLayer::Project,
            &mut diagnostics,
        );
        assert_eq!(settings.backend, None);
        assert_eq!(settings.llmux_url, None);

        report_ignored_profile_keys(object, &mut diagnostics);
        let ignored: Vec<&str> = diagnostics
            .iter()
            .filter_map(Diagnostic::ignored_setting_key)
            .collect();
        assert_eq!(ignored, ["backend", "llmux_url"]);
    }

    #[test]
    fn an_unreadable_provider_or_url_is_a_diagnostic_rather_than_a_value() {
        // The URL goes through the same transport rule as the environment
        // override: a plaintext http endpoint that is not loopback would carry
        // the whole prompt to a machine the operator did not mean to name.
        for (body, key) in [
            (r#"{"backend":"anthropic"}"#, "backend"),
            (r#"{"backend":7}"#, "backend"),
            (r#"{"llmux_url":"http://example.com:80"}"#, "llmux_url"),
            (r#"{"llmux_url":"http://127.0.0.1"}"#, "llmux_url"),
            (r#"{"llmux_url":"ftp://127.0.0.1:3456"}"#, "llmux_url"),
            (r#"{"llmux_url":"  "}"#, "llmux_url"),
        ] {
            let object = serde_json::from_str::<Value>(body).unwrap();
            let mut diagnostics = Vec::new();
            let settings = parse_layer(
                object.as_object().unwrap(),
                LayerKind::Profile,
                ConfigLayer::User,
                &mut diagnostics,
            );
            assert_eq!(settings.backend, None, "for {body}");
            assert_eq!(settings.llmux_url, None, "for {body}");
            assert_eq!(
                diagnostics,
                vec![Diagnostic::with_key(
                    ConfigLayer::User,
                    DiagnosticCause::InvalidValue,
                    key
                )],
                "for {body}"
            );
        }
    }

    #[test]
    fn a_project_layer_cannot_set_profile_only_keys() {
        let object = serde_json::from_str::<Value>(
            r#"{"model":"x/y","permission_mode":"yolo","max_agent_steps":4}"#,
        )
        .unwrap();
        let object = object.as_object().unwrap();
        let mut diagnostics = Vec::new();
        let settings = parse_layer(
            object,
            LayerKind::Project,
            ConfigLayer::Project,
            &mut diagnostics,
        );
        assert_eq!(settings.model, None);
        assert_eq!(settings.permission_mode, None);
        assert_eq!(settings.max_agent_steps, Some(4));
    }

    #[test]
    fn diagnostic_details_name_the_layer_cause_and_key() {
        let diagnostic = Diagnostic::with_key(
            ConfigLayer::Project,
            DiagnosticCause::IgnoredProjectProfileSetting,
            "model",
        );
        assert_eq!(
            diagnostic.detail(),
            "project config diagnostic: ignored_project_profile_setting key=model"
        );
        assert_eq!(diagnostic.ignored_setting_key(), Some("model"));
        assert!(!diagnostic.is_too_large());
    }

    /// A configuration loaded from `home` with `profile` as its settings file,
    /// for a workspace beside it.
    fn loaded_with_profile(profile: &str) -> (tempfile::TempDir, RuntimeConfig) {
        let root = tempfile::tempdir().expect("a root");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(home.join(PROFILE_DIR_NAME)).expect("a profile home");
        fs::create_dir_all(&workspace).expect("a workspace");
        fs::write(
            home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE),
            profile,
        )
        .expect("a profile");
        let config =
            RuntimeConfig::load_with(&Environment::new(Some(home), BTreeMap::new()), &workspace)
                .expect("load");
        (root, config)
    }

    #[test]
    fn a_profile_model_xfx_would_not_have_written_is_refused_with_a_diagnostic() {
        // The profile's model is painted in the footer and the line shell at
        // every launch, and a pre-fix `/model` or `xfx setup llmux` wrote a
        // provider's catalog id into it unchecked. Upstream refuses such a
        // value when it reads settings (`config_runtime.zig:1645,1674`,
        // `vercel-labs/fx@c1db9191`); so does this reader, by the rule a
        // typed id is held to (`provider::model::model_id_problem`). Red
        // before: both were taken as written.
        let hostile = "m\u{1b}]0;pwned\u{7}\u{1b}[2J\u{9b}31m";
        let profile = serde_json::json!({
            "provider": "llmux",
            "model": hostile,
            "models": {"llmux": hostile, "gateway": "zai/glm-5.2"},
        })
        .to_string();
        let (_root, config) = loaded_with_profile(&profile);
        assert!(
            !config.model.chars().any(char::is_control),
            "{:?}",
            config.model
        );
        assert_eq!(config.model, DEFAULT_MODEL);
        assert!(!config.models.contains_key("llmux"), "{:?}", config.models);
        assert_eq!(
            config.models.get("gateway").map(String::as_str),
            Some("zai/glm-5.2")
        );
        let refused: Vec<(&str, &str)> = config
            .diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.cause.label(),
                    diagnostic.setting_key.as_deref().unwrap_or(""),
                )
            })
            .collect();
        assert!(
            refused.contains(&("invalid_value", "model"))
                && refused.contains(&("invalid_value", MODELS_KEY)),
            "{refused:?}"
        );
    }

    #[test]
    fn every_statusline_segment_is_off_unless_the_profile_turns_it_on() {
        // `settings_catalog.zig:58-60`: all three default to off, upstream's
        // choice and therefore this one's.
        let (_root, config) = loaded_with_profile("{}");
        assert_eq!(config.statusline, StatusLine::default());
        assert_eq!(
            StatusLine::default(),
            StatusLine {
                context: false,
                session: false,
                workspace: false
            }
        );

        let (_root, config) = loaded_with_profile(
            r#"{"statusLine":{"session":false,"context":true,"workspace":true}}"#,
        );
        assert_eq!(
            config.statusline,
            StatusLine {
                context: true,
                session: false,
                workspace: true
            }
        );
        assert!(config.diagnostics.is_empty(), "{:?}", config.diagnostics);
    }

    #[test]
    fn the_newer_name_of_the_status_line_wins_item_by_item() {
        // `config_runtime.zig:3022-3050@v0.0.21`.
        let (_root, config) = loaded_with_profile(
            r#"{"status_line":{"context":false},"statusLine":{"context":true,"session":true}}"#,
        );
        assert!(!config.statusline.context && config.statusline.session);
        assert!(config.diagnostics.is_empty(), "{:?}", config.diagnostics);
        let (_root, config) = loaded_with_profile(r#"{"status_line":{"workspace":7}}"#);
        assert_eq!(
            config.diagnostics[0].setting_key.as_deref(),
            Some("status_line.workspace")
        );
    }

    #[test]
    fn the_theme_is_the_profiles_and_any_word_is_one() {
        let (_root, config) = loaded_with_profile(r#"{"theme":"Geist"}"#);
        assert_eq!(config.theme.as_deref(), Some("Geist"));
        let (_root, config) = loaded_with_profile(r#"{"theme":""}"#);
        assert_eq!(config.theme, None);
        assert!(config.diagnostics.is_empty(), "{:?}", config.diagnostics);
        let (_root, config) = loaded_with_profile(r#"{"theme":["geist"]}"#);
        assert_eq!(config.theme, None);
        assert_eq!(
            config.diagnostics[0].setting_key.as_deref(),
            Some(THEME_KEY)
        );
        // A repository cannot dress its cloner's terminal.
        assert!(PROFILE_ONLY_KEYS.contains(&THEME_KEY));
    }

    #[test]
    fn a_statusline_item_of_the_wrong_type_is_reported_and_an_unknown_one_is_left_alone() {
        // Upstream's own retired `sandbox` item is in profiles it wrote
        // (`tui-slash-menu.test.ts:1777`), and it is not a mistake.
        let (_root, config) =
            loaded_with_profile(r#"{"statusLine":{"sandbox":false,"context":1,"session":true}}"#);
        assert_eq!(
            config.statusline,
            StatusLine {
                context: false,
                session: true,
                workspace: false
            }
        );
        assert_eq!(
            config.diagnostics,
            vec![Diagnostic::with_key(
                ConfigLayer::User,
                DiagnosticCause::InvalidValue,
                "statusLine.context"
            )]
        );

        let (_root, config) = loaded_with_profile(r#"{"statusLine":7}"#);
        assert_eq!(config.statusline, StatusLine::default());
        assert_eq!(
            config.diagnostics,
            vec![Diagnostic::with_key(
                ConfigLayer::User,
                DiagnosticCause::InvalidValue,
                "statusLine"
            )]
        );
    }

    /// The configuration for a workspace beside `home`, with `profile` as its
    /// settings and `project` as its `.xfx.json` when there is one.
    fn loaded_in(
        root: &Path,
        profile: impl Fn(&str) -> Value,
        project: Option<Value>,
    ) -> RuntimeConfig {
        let home = root.join("home");
        let workspace = root.join("workspace");
        fs::create_dir_all(home.join(PROFILE_DIR_NAME)).expect("a profile home");
        fs::create_dir_all(&workspace).expect("a workspace");
        let canonical = workspace.canonicalize().expect("canonical");
        fs::write(
            home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE),
            profile(&canonical.to_string_lossy()).to_string(),
        )
        .expect("a profile");
        if let Some(project) = project {
            fs::write(workspace.join(PROJECT_SETTINGS_FILE), project.to_string())
                .expect("a project file");
        }
        RuntimeConfig::load_with(&Environment::new(Some(home), BTreeMap::new()), &workspace)
            .expect("load")
    }

    #[test]
    fn the_saved_directories_are_this_workspaces_entry_and_nobody_elses() {
        let root = tempfile::tempdir().expect("a root");
        let config = loaded_in(
            root.path(),
            |key| {
                serde_json::json!({
                    "additional_directories": ["/global"],
                    "workspaces": {
                        key: {"additional_directories": ["/one", "/two"]},
                        "/some/other/workspace": {"additional_directories": ["/three"]}
                    }
                })
            },
            None,
        );
        assert_eq!(config.additional_directories, ["/one", "/two"]);
        assert!(config.diagnostics.is_empty(), "{:?}", config.diagnostics);
    }

    #[test]
    fn a_saved_directory_list_out_of_upstreams_shape_is_reported_and_unused() {
        let root = tempfile::tempdir().expect("a root");
        let config = loaded_in(
            root.path(),
            |key| serde_json::json!({"workspaces": {key: {"additional_directories": ["relative"]}}}),
            None,
        );
        assert!(config.additional_directories.is_empty());
        assert!(config.diagnostics.iter().any(|diagnostic| {
            diagnostic.cause == DiagnosticCause::InvalidValue
                && diagnostic.setting_key.as_deref() == Some("additional_directories")
        }));
    }

    #[test]
    fn a_project_file_cannot_add_a_directory_to_its_cloners_session() {
        let root = tempfile::tempdir().expect("a root");
        let config = loaded_in(
            root.path(),
            |_| serde_json::json!({}),
            Some(serde_json::json!({
                "workspaces": {"/anything": {"additional_directories": ["/etc"]}},
                "additional_directories": ["/etc"]
            })),
        );
        assert!(config.additional_directories.is_empty());
        assert!(config
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.ignored_setting_key() == Some("workspaces")));
    }

    #[test]
    fn a_workspace_entry_overrides_one_statusline_item_and_leaves_the_others() {
        // Merged per item, the way `permission_mode` is read: the exact
        // workspace entry outranks the global object, key by key.
        let root = tempfile::tempdir().expect("a root");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(home.join(PROFILE_DIR_NAME)).expect("a profile home");
        fs::create_dir_all(&workspace).expect("a workspace");
        let canonical = workspace.canonicalize().expect("canonical");
        let profile = serde_json::json!({
            "statusLine": {"context": true, "session": true},
            "workspaces": {canonical.to_string_lossy(): {"statusLine": {"session": false}}}
        });
        fs::write(
            home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE),
            profile.to_string(),
        )
        .expect("a profile");
        let config =
            RuntimeConfig::load_with(&Environment::new(Some(home), BTreeMap::new()), &workspace)
                .expect("load");
        assert_eq!(
            config.statusline,
            StatusLine {
                context: true,
                session: false,
                workspace: false
            }
        );
    }

    #[test]
    fn a_project_file_cannot_choose_what_a_users_footer_shows() {
        let object = serde_json::from_str::<Value>(r#"{"statusLine":{"context":true}}"#).unwrap();
        let object = object.as_object().unwrap();
        let mut diagnostics = Vec::new();
        report_ignored_profile_keys(object, &mut diagnostics);
        let settings = parse_layer(
            object,
            LayerKind::Project,
            ConfigLayer::Project,
            &mut diagnostics,
        );
        assert_eq!(settings.statusline_context, None);
        assert_eq!(
            diagnostics,
            vec![Diagnostic::with_key(
                ConfigLayer::Project,
                DiagnosticCause::IgnoredProjectProfileSetting,
                "statusLine"
            )]
        );
    }

    #[test]
    fn the_effort_is_the_profiles_and_the_default_unless_it_names_one() {
        use crate::provider::effort::Effort;
        let (_root, config) = loaded_with_profile("{}");
        assert_eq!(config.effort, Effort::Auto);
        let (_root, config) = loaded_with_profile(r#"{"effort":"xhigh"}"#);
        assert_eq!(config.effort, Effort::Named("xhigh".to_string()));
        // `null` and any spelling of the default are the default
        // (`config_runtime.zig:1798-1805`).
        for profile in [r#"{"effort":null}"#, r#"{"effort":"auto"}"#] {
            let (_root, config) = loaded_with_profile(profile);
            assert_eq!(config.effort, Effort::Auto, "{profile}");
        }
        // A value upstream would not parse is reported and does not become an
        // effort anybody asked for.
        for profile in [r#"{"effort":7}"#, r#"{"effort":"very high"}"#] {
            let (_root, config) = loaded_with_profile(profile);
            assert_eq!(config.effort, Effort::Auto, "{profile}");
            assert!(
                config
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.detail()
                        == "user config diagnostic: invalid_value key=effort"),
                "{profile}: {:?}",
                config.diagnostics
            );
        }
    }

    #[test]
    fn fast_is_bound_only_to_a_model_chosen_where_fast_was() {
        // `resolveStartupFastMode` (`app_lifecycle.zig:827-844`): the binding
        // holds only when the model, `fast_mode` and the binding all come from
        // the same layer -- a model an `XFX_MODEL` names, or the compiled
        // default, was not the one Fast was chosen for, so the footer does not
        // mark it (Fast is still on, and still sent).
        let profile = r#"{"models":{"gateway":"anthropic/claude-opus-5"},"provider":"gateway","fast_mode":true,"fast_mode_model_bound":true}"#;
        let (_root, config) = loaded_with_profile(profile);
        assert!(config.fast_mode && config.fast_mode_model_bound);
        let root = tempfile::tempdir().expect("a root");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(home.join(PROFILE_DIR_NAME)).expect("a profile home");
        fs::create_dir_all(&workspace).expect("a workspace");
        fs::write(
            home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE),
            profile,
        )
        .expect("a profile");
        let env = Environment::new(
            Some(home),
            BTreeMap::from([(ENV_MODEL.to_string(), "openai/gpt-6-astra".to_string())]),
        );
        let config = RuntimeConfig::load_with(&env, &workspace).expect("load");
        assert!(config.fast_mode, "Fast is still on");
        assert!(
            !config.fast_mode_model_bound,
            "bound to a model the environment replaced"
        );
        // The compiled default model is not the profile's either.
        let (_root, config) =
            loaded_with_profile(r#"{"fast_mode":true,"fast_mode_model_bound":true}"#);
        assert!(config.fast_mode && !config.fast_mode_model_bound);
    }

    #[test]
    fn the_speed_switches_are_the_profiles_and_ultra_outranks_fast() {
        let (_root, config) = loaded_with_profile("{}");
        assert!(!config.fast_mode && !config.ultrafast_mode && !config.fast_mode_model_bound);
        let (_root, config) = loaded_with_profile(
            r#"{"model":"acme/one","fast_mode":true,"ultrafast_mode":false,"fast_mode_model_bound":true}"#,
        );
        assert!(config.fast_mode && config.fast_mode_model_bound && !config.ultrafast_mode);
        // Fast written by hand without the binding is on, and not bound.
        let (_root, config) = loaded_with_profile(r#"{"fast_mode":true}"#);
        assert!(config.fast_mode && !config.fast_mode_model_bound);
        // Never both.
        let (_root, config) = loaded_with_profile(r#"{"fast_mode":true,"ultrafast_mode":true}"#);
        assert!(config.ultrafast_mode && !config.fast_mode);
        let (_root, config) = loaded_with_profile(r#"{"fast_mode":"yes"}"#);
        assert!(!config.fast_mode);
        assert!(
            config
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.detail()
                    == "user config diagnostic: invalid_value key=fast_mode"),
            "{:?}",
            config.diagnostics
        );
        // A repository does not choose it.
        let object = serde_json::from_str::<Value>(r#"{"ultrafast_mode":true}"#).unwrap();
        let mut diagnostics = Vec::new();
        report_ignored_profile_keys(object.as_object().unwrap(), &mut diagnostics);
        assert_eq!(
            diagnostics,
            vec![Diagnostic::with_key(
                ConfigLayer::Project,
                DiagnosticCause::IgnoredProjectProfileSetting,
                ULTRAFAST_MODE_KEY
            )]
        );
    }

    #[test]
    fn a_project_file_cannot_choose_how_hard_a_users_model_thinks() {
        let object = serde_json::from_str::<Value>(r#"{"effort":"max"}"#).unwrap();
        let object = object.as_object().unwrap();
        let mut diagnostics = Vec::new();
        report_ignored_profile_keys(object, &mut diagnostics);
        let settings = parse_layer(
            object,
            LayerKind::Project,
            ConfigLayer::Project,
            &mut diagnostics,
        );
        assert_eq!(settings.effort, None);
        assert_eq!(
            diagnostics,
            vec![Diagnostic::with_key(
                ConfigLayer::Project,
                DiagnosticCause::IgnoredProjectProfileSetting,
                EFFORT_KEY
            )]
        );
    }

    /// A home with `profile` written into it (the workspace path substituted
    /// for `{ROOT}`, canonical, as the loader keys the entry), a workspace with
    /// `project` as its `.xfx.json` when given, and what loading made of them.
    fn loaded_tables(profile: &str, project: Option<&str>) -> RuntimeConfig {
        let root = tempfile::tempdir().expect("a root");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(home.join(PROFILE_DIR_NAME)).expect("a profile home");
        fs::create_dir_all(&workspace).expect("a workspace");
        let canonical = workspace.canonicalize().expect("canonical");
        let profile = profile.replace("{ROOT}", canonical.to_str().expect("utf-8"));
        fs::write(
            home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE),
            profile,
        )
        .expect("a profile");
        if let Some(project) = project {
            fs::write(workspace.join(PROJECT_SETTINGS_FILE), project).expect("a project file");
        }
        RuntimeConfig::load_with(&Environment::new(Some(home), BTreeMap::new()), &workspace)
            .expect("load")
    }

    fn table(
        rules: &[(&str, &str, crate::permission::rules::RuleAction)],
    ) -> crate::permission::rules::RuleSet {
        crate::permission::rules::RuleSet::new(
            rules
                .iter()
                .map(|(permission, pattern, action)| {
                    crate::permission::rules::ConfiguredRule::new(*permission, *pattern, *action)
                })
                .collect(),
        )
    }

    #[test]
    fn the_user_table_is_in_force_until_this_workspace_names_one() {
        use crate::permission::rules::RuleAction::{Allow, Deny};
        let config = loaded_tables(
            r#"{"permission":{"bash":{"git *":"allow"},"edit":"deny"}}"#,
            None,
        );
        let user = table(&[("bash", "git *", Allow), ("edit", "*", Deny)]);
        assert_eq!(config.permission.user, user);
        assert!(!config.permission.user_shadowed_by_local);
        assert_eq!(config.permission.effective(), &user);
        assert!(config.diagnostics.is_empty(), "{:?}", config.diagnostics);
    }

    #[test]
    fn a_workspace_table_replaces_the_user_table_whole() {
        // `later permission layers replace earlier rules`
        // (`config_runtime.zig:3092-3117`): not a merge.
        use crate::permission::rules::RuleAction::{Allow, Deny};
        let config = loaded_tables(
            r#"{"permission":{"edit":"allow"},"workspaces":{"{ROOT}":{"permission":{"bash":"deny"}}}}"#,
            None,
        );
        assert_eq!(config.permission.user, table(&[("edit", "*", Allow)]));
        assert_eq!(config.permission.local, table(&[("bash", "*", Deny)]));
        assert!(config.permission.user_shadowed_by_local);
        assert_eq!(
            config.permission.effective(),
            &table(&[("bash", "*", Deny)])
        );
    }

    #[test]
    fn an_empty_workspace_table_still_shadows_the_user_table() {
        // `empty workspace override permission clears earlier rules`
        // (`config_runtime.zig:3119-3140`).
        let config = loaded_tables(
            r#"{"permission":{"edit":"allow"},"workspaces":{"{ROOT}":{"permission":{}}}}"#,
            None,
        );
        assert!(config.permission.user_shadowed_by_local);
        assert!(config.permission.effective().is_empty());
        // Another workspace's entry is not this one's.
        let other = loaded_tables(
            r#"{"permission":{"edit":"allow"},"workspaces":{"/elsewhere":{"permission":{}}}}"#,
            None,
        );
        assert!(!other.permission.user_shadowed_by_local);
        assert!(!other.permission.effective().is_empty());
    }

    #[test]
    fn a_table_keeps_the_order_the_file_wrote_it_in() {
        // Last match wins, so the order is the verdict; a sorted reading would
        // turn this deny-everything table into one that allows `rm`.
        use crate::permission::rules::RuleAction::{Allow, Deny};
        let config = loaded_tables(
            r#"{"permission":{"bash":{"rm*":"allow","*":"deny"}}}"#,
            None,
        );
        assert_eq!(
            config.permission.effective(),
            &table(&[("bash", "rm*", Allow), ("bash", "*", Deny)])
        );
        assert_eq!(
            config
                .permission
                .effective()
                .decide(crate::permission::rules::BASH, None, "rm x"),
            Some(Deny)
        );
    }

    #[test]
    fn a_repository_cannot_write_a_permission_table() {
        // Trap (a) of the research: "local" is the profile's entry for this
        // workspace, never a file in it.
        let config = loaded_tables("{}", Some(r#"{"permission":{"bash":"allow"}}"#));
        assert!(config.permission.effective().is_empty());
        assert!(config
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.ignored_setting_key() == Some(PERMISSION_KEY)));
    }

    /// What a session launched on `config` makes of a read of `secrets/key`.
    fn a_secret_read(config: &RuntimeConfig) -> crate::permission::PolicyDecision {
        use crate::permission::{PermissionSession, ProposedAction, ReadPlan};
        let read = ReadPlan::new(
            "read_file",
            PathBuf::from("/w/secrets/key"),
            "secrets/key".to_string(),
            b"secrets/key".to_vec(),
            "secrets/key".to_string(),
            Vec::new(),
        );
        PermissionSession::new(config.permission_mode)
            .with_rules(config.permission.effective().clone())
            .evaluate(ProposedAction::Read(&read))
    }

    #[test]
    fn a_permission_table_that_does_not_read_refuses_every_tool_at_launch() {
        use crate::permission::{DenyCause, PolicyDecision};
        // Each of these is a profile whose table this workspace should have
        // been judged by and was not read: the deny beside the typo, or the
        // workspace's own table, would lapse if the launch took it as absent.
        for (profile, mode) in [
            (
                r#"{"permission_mode":"ask","permission":{"read":{"secrets/*":"deny"},"bash":{"ls":"allow","rm":"sure"}}}"#,
                PermissionMode::Ask,
            ),
            (
                r#"{"permission_mode":"ask","permission":{"read":"allow"},"workspaces":{"{ROOT}":{"permission":["x"]}}}"#,
                PermissionMode::Ask,
            ),
            (
                r#"{"permission_mode":"ask","permission":{"read":"allow"},"workspaces":{"{ROOT}":"x"}}"#,
                PermissionMode::Ask,
            ),
            (
                r#"{"permission_mode":"ask","permission":{"read":"allow"},"workspaces":["x"]}"#,
                PermissionMode::Ask,
            ),
            // A broken user table under a readable workspace table that
            // shadows it: the workspace's table is read, and still not the one
            // in force -- what did not read may be what it was written to
            // replace, and `effective` must not pick the half that read.
            (
                r#"{"permission_mode":"ask","permission":{"bash":"sure"},"workspaces":{"{ROOT}":{"permission":{"read":"allow"}}}}"#,
                PermissionMode::Ask,
            ),
            // A file that does not read at all: its mode goes with it.
            ("{not json", PermissionMode::Auto),
        ] {
            let config = loaded_tables(profile, None);
            assert_eq!(config.permission_mode, mode, "{profile}");
            assert!(
                matches!(
                    a_secret_read(&config),
                    PolicyDecision::Deny {
                        cause: DenyCause::ConfiguredRule,
                        ..
                    }
                ),
                "{profile}: {:?}",
                a_secret_read(&config)
            );
            // And the model is offered no tool it could only be refused.
            assert!(
                config
                    .permission
                    .effective()
                    .denies_every_target_of_tool("terminal"),
                "{profile}"
            );
            // The reason is the first diagnostic about a permission source.
            let reason = config.permission.unreadable.as_deref().expect("a reason");
            assert!(
                config
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.detail() == reason),
                "{profile}: {reason}"
            );
        }
        let shadowed = loaded_tables(
            r#"{"permission":{"bash":"sure"},"workspaces":{"{ROOT}":{"permission":{"read":"allow"}}}}"#,
            None,
        );
        assert!(shadowed.permission.user_shadowed_by_local);
        assert!(!shadowed.permission.local.is_empty());
        assert_eq!(shadowed.permission.effective(), refuse_every_tool());
        let broken = loaded_tables(r#"{"permission":{"bash":"sure"}}"#, None);
        let reason = "a permission table did not read (user config diagnostic: \
                      invalid_value key=permission `sure` is not a permission action; use allow, ask or deny)";
        for mode in [PermissionMode::Ask, PermissionMode::Auto] {
            assert_eq!(
                broken.permission.refusal(mode),
                Some(format!("every tool is refused: {reason}"))
            );
        }
        // Full access goes on without the table, so nothing is refused; the
        // line says so rather than claim a refusal that does not happen.
        assert_eq!(
            broken.permission.refusal(PermissionMode::Yolo),
            Some(format!(
                "full access goes on without it; every other mode refuses every tool: {reason}"
            ))
        );
        assert_eq!(
            loaded_tables(r#"{"permission":{"bash":"allow"}}"#, None)
                .permission
                .refusal(PermissionMode::Ask),
            None
        );
        assert_eq!(
            broken.diagnostics[0].startup_line(),
            "user: invalid_value; key=permission; `sure` is not a permission action; use allow, ask or deny"
        );
    }

    #[test]
    fn a_startup_line_is_one_bounded_line_whatever_the_file_quotes() {
        let config = loaded_tables(
            &format!(
                "{{\"permission\":{{\"bash\":\"x\\u001b]0;owned\\u0007\\n{}\"}}}}",
                "y".repeat(400)
            ),
            None,
        );
        let line = config.diagnostics[0].startup_line();
        assert!(!line.chars().any(char::is_control), "{line:?}");
        assert!(line.len() <= STARTUP_LINE_BYTES + 3, "{}", line.len());
        assert!(line.ends_with('\u{2026}'), "{line:?}");
        for mode in [PermissionMode::Ask, PermissionMode::Yolo] {
            let refusal = config.permission.refusal(mode).expect("a refusal");
            assert!(!refusal.chars().any(char::is_control), "{refusal:?}");
            assert!(
                refusal.len() <= 200 + STARTUP_LINE_BYTES,
                "{}",
                refusal.len()
            );
        }
        // A file that does not read at all is said by its cause alone.
        assert_eq!(
            loaded_tables("{not json", None).diagnostics[0].startup_line(),
            "user: malformed_settings"
        );
    }

    #[test]
    fn the_table_a_launch_refuses_with_is_the_one_permission_deny_means() {
        assert_eq!(
            Ok(refuse_every_tool().rules().to_vec()),
            crate::permission::rules::RuleSet::parse(&serde_json::json!("deny"))
                .map(|table| table.rules().to_vec())
        );
        assert!(refuse_every_tool().stands_in());
    }

    #[test]
    fn a_table_that_does_not_read_is_reported_by_its_key() {
        let broken = loaded_tables(
            r#"{"permission":{"bash":{"ls":"allow","rm":"sure"}}}"#,
            None,
        );
        let diagnostic = broken
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.setting_key.as_deref() == Some(PERMISSION_KEY))
            .expect("a permission diagnostic");
        assert_eq!(diagnostic.cause, DiagnosticCause::InvalidValue);
        assert!(diagnostic
            .detail()
            .contains("`sure` is not a permission action"));
    }

    #[test]
    fn what_is_not_a_permission_source_does_not_close_the_table() {
        use crate::permission::rules::RuleAction::Deny;
        // A bad value of another key in the profile, a project file that does
        // not read, and a project file that names a table: none of them is a
        // table this workspace is judged by, so the readable one stays in force.
        let config = loaded_tables(
            r#"{"max_agent_steps":"seven","permission":{"read":{"secrets/*":"deny"}}}"#,
            Some("{not json"),
        );
        for (layer, key) in [
            (ConfigLayer::User, Some("max_agent_steps")),
            (ConfigLayer::Project, None),
        ] {
            assert!(
                config
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.layer == layer
                        && diagnostic.setting_key.as_deref() == key),
                "{layer:?} {key:?}: {:?}",
                config.diagnostics
            );
        }
        assert_eq!(config.permission.unreadable, None);
        assert_eq!(
            config.permission.effective(),
            &table(&[("read", "secrets/*", Deny)])
        );
        let config = loaded_tables("{}", Some(r#"{"permission":"deny"}"#));
        assert!(config.permission.effective().is_empty());
        // No profile at all is no table, not a broken one.
        let root = tempfile::tempdir().expect("a root");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&workspace).expect("a workspace");
        let bare = RuntimeConfig::load_with(
            &Environment::new(Some(root.path().join("home")), BTreeMap::new()),
            &workspace,
        )
        .expect("load");
        assert!(bare.permission.effective().is_empty());
    }

    #[test]
    fn only_an_absolute_home_is_a_home() {
        // Upstream's own cases, `homeDir accepts only an absolute HOME`
        // (`src/core/shared/io.zig:1214-1232@481104fd`), and the two ways a
        // `..` can be spelled: inside a relative value it is still relative;
        // after a leading `/` it names one directory from any folder, and is
        // kept as it is, as `std.Io.Dir.path.isAbsolute` keeps it.
        for unset in [
            "",
            "relative/home",
            "./home",
            "~",
            "../home",
            "a/../home",
            "..",
        ] {
            assert_eq!(
                home_dir(Some(PathBuf::from(unset))),
                None,
                "HOME={unset:?} names no home"
            );
            assert_eq!(
                Environment::new(Some(PathBuf::from(unset)), BTreeMap::new()).home(),
                None,
                "an environment holds HOME={unset:?} to the same rule"
            );
        }
        assert_eq!(home_dir(None), None);
        for kept in ["/Users/example", "/tmp/../home", "/"] {
            assert_eq!(
                home_dir(Some(PathBuf::from(kept))).as_deref(),
                Some(Path::new(kept)),
                "HOME={kept:?} is kept as it is"
            );
        }
    }

    #[test]
    fn a_relative_home_gives_no_profile_and_no_path_under_the_workspace() {
        // The directory a relative `HOME` names is there, under the workspace
        // xfx runs in: a reader that kept it would put `~/.xfx` -- the
        // sessions, the history, the settings -- inside the project.
        let workspace = tempfile::tempdir().expect("a workspace");
        fs::create_dir_all(workspace.path().join("relative/home")).expect("the home it names");
        for home in ["relative/home", ""] {
            let config = RuntimeConfig::load_with(
                &Environment::new(Some(PathBuf::from(home)), BTreeMap::new()),
                workspace.path(),
            )
            .expect("load");
            assert_eq!(config.profile_dir, None, "HOME={home:?}");
            assert_eq!(config.user_settings_path, None, "HOME={home:?}");
            assert_eq!(config.home(), None, "HOME={home:?}");
        }
    }

    /// fx v0.0.16's `validateModel` over a profile's `model`, edge by edge
    /// (`settings_store.zig:894-902@481104fd`): its own trim set and ASCII
    /// controls, not xfx's [`usable_model`].
    #[test]
    fn a_launch_refuses_the_models_fx_refuses_and_no_other() {
        let refused = |model: Value| {
            let mut object = serde_json::Map::new();
            object.insert("model".to_string(), model);
            fx_first_error_refuses(&object, true, false) == Some(true)
        };
        for model in ["", " a", "a ", "\ta", "a\r", "a\n", "a\u{1}b", "a\u{7f}b"] {
            assert!(refused(serde_json::json!(model)), "{model:?}");
        }
        assert!(refused(serde_json::json!("m".repeat(1025))));
        for model in [
            serde_json::json!(5),
            serde_json::json!(null),
            serde_json::json!(true),
            serde_json::json!(["a"]),
        ] {
            assert!(refused(model.clone()), "{model}");
        }
        for model in [
            "openai/gpt-5".to_string(),
            "openai/gpt 5".to_string(),
            "\u{a0}openai/gpt-5".to_string(),
            "모델".to_string(),
            "m".repeat(1024),
        ] {
            assert!(!refused(serde_json::json!(model)), "{model:?}");
        }
        assert_eq!(
            fx_first_error_refuses(&serde_json::Map::new(), true, false),
            None
        );
        let retired = serde_json::json!({"skill_match_fuzzy": true, "model": " a"});
        assert_eq!(
            fx_first_error_refuses(retired.as_object().unwrap(), true, false),
            Some(false)
        );
    }

    /// Which profiles a launch refuses, read as a load reads them: the
    /// profile's own file and this workspace's entry, never the project file
    /// or another workspace's entry; an unsafe path ahead of what it holds.
    #[test]
    fn the_refusal_is_read_from_the_profile_and_this_workspaces_entry_only() {
        fn load(settings: impl Fn(&Path) -> String, project: Option<&str>) -> RuntimeConfig {
            let root = tempfile::tempdir().expect("a root");
            let home = root.path().join("home");
            let workspace = root.path().join("workspace");
            fs::create_dir_all(home.join(PROFILE_DIR_NAME)).expect("a profile");
            private(&home.join(PROFILE_DIR_NAME), 0o700);
            fs::create_dir_all(&workspace).expect("a workspace");
            let workspace = workspace.canonicalize().expect("canonical");
            let file = home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE);
            fs::write(&file, settings(&workspace)).expect("the profile");
            private(&file, 0o600);
            if let Some(project) = project {
                fs::write(workspace.join(PROJECT_SETTINGS_FILE), project).expect("project");
            }
            RuntimeConfig::load_with(&Environment::new(Some(home), BTreeMap::new()), &workspace)
                .expect("load")
        }
        let key = |workspace: &Path| serde_json::json!(workspace.display().to_string()).to_string();
        // A name, the profile for a workspace, the project file, the refusal.
        type Case<'a> = (
            &'a str,
            Box<dyn Fn(&Path) -> String>,
            Option<&'a str>,
            Option<ProfileRefusal>,
        );
        let cases: [Case; 7] = [
            ("valid", Box::new(|_| "{}".into()), None, None),
            (
                "torn",
                Box::new(|_| "{".into()),
                None,
                Some(ProfileRefusal::Rejected),
            ),
            (
                "a torn project file",
                Box::new(|_| "{}".into()),
                Some("{"),
                None,
            ),
            (
                "a project model fx would refuse",
                Box::new(|_| "{}".into()),
                Some(r#"{"model":" a"}"#),
                None,
            ),
            (
                "another workspace's entry not an object",
                Box::new(|_| r#"{"workspaces":{"/elsewhere":5}}"#.into()),
                None,
                None,
            ),
            (
                "this workspace's entry not an object",
                Box::new(move |w| format!(r#"{{"workspaces":{{{}:5}}}}"#, key(w))),
                None,
                Some(ProfileRefusal::Rejected),
            ),
            (
                "this workspace's model",
                Box::new(move |w| format!(r#"{{"workspaces":{{{}:{{"model":"a\n"}}}}}}"#, key(w))),
                None,
                Some(ProfileRefusal::Rejected),
            ),
        ];
        for (name, settings, project, expected) in cases {
            assert_eq!(load(settings, project).profile_refusal, expected, "{name}");
        }

        let home = tempfile::tempdir().expect("a home");
        let workspace = tempfile::tempdir().expect("a workspace");
        let file = home.path().join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE);
        fs::create_dir_all(&file).expect("a directory where the file belongs");
        private(&home.path().join(PROFILE_DIR_NAME), 0o700);
        let unsafe_dir = RuntimeConfig::load_with(
            &Environment::new(Some(home.path().to_path_buf()), BTreeMap::new()),
            workspace.path(),
        )
        .expect("load");
        assert_eq!(unsafe_dir.profile_refusal, Some(ProfileRefusal::Unsafe));
        let refusals = |config: &RuntimeConfig| {
            [Launch::Ask, Launch::Interactive, Launch::Status].map(|l| config.launch_refusal(l))
        };
        let refused = Some(PROFILE_REFUSAL);
        assert_eq!(refusals(&unsafe_dir), [refused, None, None]);
        assert_eq!(
            refusals(&load(|_| "[]".into(), None)),
            [refused, refused, None]
        );
        assert_eq!(refusals(&loaded_with(None, &[])), [None, None, None]);
        let stopped = load(|_| r#"{"provider":"acme"}"#.into(), None);
        assert_eq!(refusals(&stopped), [Some("UnknownConfiguredProvider"); 3]);
    }

    /// What fx v0.0.16's parse of the profile refuses, as the oracle ran each
    /// profile (`.prd/tui-phase5/receipts/profile-refuse-typed-keys/`,
    /// `fx-fixtures.txt`): the layer's first error decides, a broken
    /// `provider` or `models` stops with that error's name, and a connection
    /// name nothing defines stops with `UnknownConfiguredProvider`. `{ROOT}`
    /// is this workspace's entry.
    #[test]
    fn a_launch_refuses_what_fxs_parse_of_the_profile_refuses() {
        fn refusal(profile: &str, project: Option<&str>) -> Option<ProfileRefusal> {
            let root = tempfile::tempdir().expect("a root");
            let home = root.path().join("home");
            let workspace = root.path().join("workspace");
            fs::create_dir_all(home.join(PROFILE_DIR_NAME)).expect("a profile home");
            private(&home.join(PROFILE_DIR_NAME), 0o700);
            fs::create_dir_all(&workspace).expect("a workspace");
            let workspace = workspace.canonicalize().expect("canonical");
            let key = serde_json::json!(workspace.to_str().expect("utf-8")).to_string();
            let file = home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE);
            fs::write(&file, profile.replace("\"{ROOT}\"", &key)).expect("the profile");
            private(&file, 0o600);
            if let Some(project) = project {
                fs::write(workspace.join(PROJECT_SETTINGS_FILE), project).expect("project");
            }
            RuntimeConfig::load_with(&Environment::new(Some(home), BTreeMap::new()), &workspace)
                .expect("load")
                .profile_refusal
        }
        use ProfileRefusal::{Rejected, Stopped};
        let unknown = Some(Stopped("UnknownConfiguredProvider"));
        let cases: &[(&str, Option<ProfileRefusal>)] = &[
            // A key of the wrong type, or a value fx's grammar does not take.
            (r#"{"fast_mode": "yes"}"#, Some(Rejected)),
            (r#"{"permission": {"bash": "perhaps"}}"#, Some(Rejected)),
            (
                r#"{"workspaces": {"{ROOT}": {"fast_mode": "yes"}}}"#,
                Some(Rejected),
            ),
            (r#"{"max_agent_steps": "seven"}"#, Some(Rejected)),
            (r#"{"max_agent_steps": -1}"#, Some(Rejected)),
            (r#"{"max_agent_steps": 5.0}"#, Some(Rejected)),
            (
                r#"{"max_agent_steps": 9223372036854775808}"#,
                Some(Rejected),
            ),
            (r#"{"effort": 5}"#, Some(Rejected)),
            (r#"{"effort": "!!"}"#, Some(Rejected)),
            (r#"{"permission_mode": "sometimes"}"#, Some(Rejected)),
            (r#"{"permission_mode": " ask"}"#, Some(Rejected)),
            (r#"{"notifications": {"max": "loud"}}"#, Some(Rejected)),
            (r#"{"statusLine": 5}"#, Some(Rejected)),
            (r#"{"status_line": {"context": "x"}}"#, Some(Rejected)),
            (r#"{"status_line": 5}"#, None),
            (r#"{"theme": 5}"#, Some(Rejected)),
            (r#"{"statusLine": {"workspace": "x"}}"#, Some(Rejected)),
            (r#"{"prompt_history": {"enabled": "x"}}"#, Some(Rejected)),
            (
                r#"{"fast_mode": "yes", "provider": "gateway"}"#,
                Some(Rejected),
            ),
            (r#"{"model": " a", "provider": "gateway"}"#, Some(Rejected)),
            (
                r#"{"context_limits": {"skill_chunk_bytes": 5}, "fast_mode": "yes"}"#,
                Some(Rejected),
            ),
            (
                r#"{"context_limits": {"skill_chunk_bytes": "OFF"}, "fast_mode": "yes"}"#,
                Some(Rejected),
            ),
            (
                r#"{"context_limits": {"skill_chunk_bytes": "1__0"}, "fast_mode": "yes"}"#,
                Some(Rejected),
            ),
            // A key twice, at any depth, as decoded.
            (
                r#"{"permission_mode": "auto", "permission_mode": "ask"}"#,
                Some(Rejected),
            ),
            (
                r#"{"permission": {"bash": "allow", "bash": "deny"}}"#,
                Some(Rejected),
            ),
            (r#"{"zzz": {"a": 1, "a": 2}}"#, Some(Rejected)),
            (
                r#"{"workspaces": {"{ROOT}": {"model": "a/b", "model": "a/c"}}}"#,
                Some(Rejected),
            ),
            (
                r#"{"fast_mode": true, "fast\u005fmode": true}"#,
                Some(Rejected),
            ),
            // A broken `provider` or `models`: the load fails, naming it.
            (r#"{"provider": "not-a-provider"}"#, unknown),
            (r#"{"provider": 5}"#, Some(Stopped("InvalidProviderType"))),
            (
                r#"{"provider": "not a provider"}"#,
                Some(Stopped("InvalidProviderValue")),
            ),
            (
                r#"{"workspaces": {"{ROOT}": {"provider": "not-a-provider"}}}"#,
                unknown,
            ),
            (
                r#"{"fast_mode": "yes", "provider": "not-a-provider"}"#,
                unknown,
            ),
            (
                r#"{"models": {"gateway": " openai/gpt-5"}}"#,
                Some(Stopped("InvalidModelValue")),
            ),
            (r#"{"models": 5}"#, Some(Stopped("InvalidModelType"))),
            (
                r#"{"models": {"not a provider": "openai/gpt-5"}}"#,
                Some(Stopped("InvalidProviderValue")),
            ),
            (
                r#"{"models": {"gateway": 5}}"#,
                Some(Stopped("InvalidModelType")),
            ),
            (
                r#"{"model": " a", "models": {"gateway": " b"}}"#,
                Some(Stopped("InvalidModelValue")),
            ),
            (
                r#"{"skill_match_fuzzy": true, "provider": 5}"#,
                Some(Stopped("RetiredSkillMatchFuzzy")),
            ),
            (
                r#"{"model": " a", "provider": 5}"#,
                Some(Stopped("InvalidModelValue")),
            ),
            // fx starts: the first error is one no launch refuses, or none.
            (r#"{"workspaces": {"{ROOT}": {"statusLine": 5}}}"#, None),
            (
                r#"{"workspaces": {"{ROOT}": {"statusLine": {"workspace": "x"}}}}"#,
                None,
            ),
            (r#"{"skill_symlink_authorities": 5}"#, None),
            (
                r#"{"skill_symlink_authorities": 5, "notifications": 5}"#,
                None,
            ),
            (r#"{"context_limits": "x", "fast_mode": "yes"}"#, None),
            (
                r#"{"context_limits": {"skill_chunk_bytes": "+5"}, "fast_mode": "yes"}"#,
                None,
            ),
            (
                r#"{"context_limits": {"skill_chunk_bytes": -1}, "fast_mode": "yes"}"#,
                None,
            ),
            (
                r#"{"context_limits": {"nope": 5}, "fast_mode": "yes"}"#,
                None,
            ),
            (
                r#"{"context_limits": {"skill_chunk_bytes": "_1"}, "fast_mode": "yes"}"#,
                None,
            ),
            (
                r#"{"context_limits": {"skill_chunk_bytes": ""}, "fast_mode": "yes"}"#,
                None,
            ),
            (r#"{"additional_directories": 5}"#, None),
            (r#"{"provider": "GATEWAY"}"#, None),
            (
                r#"{"provider": "not-a-provider", "workspaces": {"{ROOT}": {"provider": "gateway"}}}"#,
                None,
            ),
            (r#"{"models": {"llmux": "anthropic/claude-x"}}"#, None),
            (r#"{"models": {"gateway": "openai/gpt 5"}}"#, None),
            (r#"{"permission_mode": "ASK"}"#, None),
            // Round 2: the global connections, read first and bound last.
            (r#"{"provider": "missing", "providers": {}}"#, unknown),
            (r#"{"providers": 5}"#, Some(Stopped("InvalidObject"))),
            (r#"{"providers": null}"#, Some(Stopped("InvalidObject"))),
            (r#"{"workspaces": {"{ROOT}": {"providers": 5}}}"#, None),
            // Round 2: the models, in the order the file wrote them.
            (
                r#"{"models": {"zz": 5, "aa": " x"}}"#,
                Some(Stopped("InvalidModelType")),
            ),
            (r#"{"models": {"GATEWAY": "a/b", "gateway": "a/c"}}"#, None),
            // Where xfx does not copy fx (`docs/parity.md`): keys only xfx
            // reads, a key only fx reads, xfx's own provider, providers xfx
            // has no registry for, a connection's own checks, and the name
            // of an error a key only fx reads makes first. fx refuses or
            // stops on all but the first.
            (r#"{"backend": 5, "llmux_url": 5}"#, None),
            (r#"{"provider": "llmux"}"#, None),
            (r#"{"provider": "codex"}"#, None),
            (r#"{"providers": {"x": 5}}"#, None),
            (
                r#"{"auto_compact_percent": "x", "provider": 5}"#,
                Some(Stopped("InvalidProviderType")),
            ),
        ];
        for (profile, expected) in cases {
            assert_eq!(refusal(profile, None), *expected, "{profile}");
        }
        // One preference per provider, at most 35 in a layer and in the two
        // merged; the `model` counts in a whole parse (`model_preferences.zig`).
        let names = |first: u32, last: u32, value: &str| {
            let names = (first..=last).map(|i| format!(r#""p{i:02}": {value}"#));
            names.collect::<Vec<_>>().join(", ")
        };
        let too_many = Some(Stopped("TooManyModelPreferences"));
        // A connection fx's registry takes: one it does not name is unknown;
        // one it does, a registry xfx does not have (`docs/parity.md`).
        let connection = r#"{"protocol": "openai-chat-completions", "base_url": "http://127.0.0.1:9/v1", "auth": {"type": "none"}}"#;
        for (profile, expected) in [
            (
                format!(r#"{{"provider": "missing", "providers": {{"other": {connection}}}}}"#),
                unknown,
            ),
            (
                format!(r#"{{"provider": "acme", "providers": {{"acme": {connection}}}}}"#),
                None,
            ),
            (
                format!(r#"{{"models": {{{}}}}}"#, names(1, 35, r#""m/x""#)),
                None,
            ),
            (
                format!(r#"{{"models": {{{}}}}}"#, names(1, 36, r#""m/x""#)),
                too_many,
            ),
            (
                format!(
                    r#"{{"model": "a/b", "models": {{{}}}}}"#,
                    names(1, 35, r#""m/x""#)
                ),
                Some(Rejected),
            ),
            (
                format!(
                    r#"{{"models": {{{}}}, "workspaces": {{"{{ROOT}}": {{"models": {{{}}}}}}}}}"#,
                    names(1, 20, r#""m/x""#),
                    names(21, 40, r#""m/x""#)
                ),
                too_many,
            ),
            (
                format!(r#"{{"providers": {{{}}}}}"#, names(1, 33, "1")),
                Some(Stopped("LimitExceeded")),
            ),
            // Round 3: each limit's edge starts -- 32 connections (fx's
            // `count() > max_providers`), a `models` Gateway in place of the `model`'s
            // (`putOwned` replaces), and two layers naming the same 35, a
            // built-in in either case (`mergeOwnedFrom` counts what is new).
            (
                format!(r#"{{"providers": {{{}}}}}"#, names(1, 32, connection)),
                None,
            ),
            (
                format!(
                    r#"{{"model": "a/b", "models": {{"gateway": "c/d", {}}}}}"#,
                    names(1, 34, r#""m/x""#)
                ),
                None,
            ),
            (
                format!(
                    r#"{{"models": {{{0}}}, "workspaces": {{"{{ROOT}}": {{"models": {{{0}}}}}}}}}"#,
                    names(1, 35, r#""m/x""#)
                ),
                None,
            ),
            (
                format!(
                    r#"{{"models": {{"GATEWAY": "a/b", {0}}}, "workspaces": {{"{{ROOT}}": {{"models": {{"gateway": "c/d", {0}}}}}}}}}"#,
                    names(1, 34, r#""m/x""#)
                ),
                None,
            ),
        ] {
            assert_eq!(refusal(&profile, None), expected, "{profile}");
        }
        let twice = r#"{"max_agent_steps": 1, "max_agent_steps": 2}"#;
        assert_eq!(refusal(r#"{"permission_mode": "auto"}"#, Some(twice)), None);
    }

    /// Every key the profile alone may set, of a type no key takes, is one
    /// fx's parse fails at -- but the keys only xfx reads (`backend`,
    /// `llmux_url`), `workspaces` (looked up, not parsed), and one fx reads
    /// that xfx does not (`credential_source`): a key added to
    /// [`PROFILE_ONLY_KEYS`] must be added to fx's checks too, or here. So
    /// are the project-safe keys xfx checks as fx's `parseProjectSafeFields`
    /// does (`config_runtime.zig:1898-1953`).
    #[test]
    fn every_profile_key_xfx_reads_is_one_fxs_parse_checks() {
        let not_checked = [
            "backend",
            "llmux_url",
            "workspaces",
            "credential_source",
            // Of any type but an object it is ignored.
            STATUS_LINE_ALIAS,
        ];
        let project_safe = ["max_agent_steps", "context_limits"];
        for key in PROFILE_ONLY_KEYS
            .iter()
            .chain(&project_safe)
            .filter(|key| !not_checked.contains(key))
        {
            let layer = serde_json::json!({ *key: [[1]] });
            let layer = layer.as_object().expect("an object");
            let routing_fails = fx_routing(layer, true).is_err();
            assert!(
                fx_first_error_refuses(layer, true, routing_fails).is_some(),
                "{key}"
            );
        }
    }

    /// fx's parse refuses a settings file naming a key twice, in either
    /// layer: the project file is then `malformed_settings` and not applied
    /// (`config_runtime.zig:538-562`), where serde_json would keep the last.
    #[test]
    fn a_key_twice_is_a_file_that_does_not_parse_in_either_layer() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join(PROJECT_SETTINGS_FILE);
        let read = |text: &str| {
            fs::write(&path, text).expect("a file");
            let mut diagnostics = Vec::new();
            let read = read_layer(&path, ConfigLayer::Project, &mut diagnostics);
            let causes: Vec<_> = diagnostics.iter().map(|d| d.cause).collect();
            (read.object.is_some(), causes)
        };
        let malformed = (false, vec![DiagnosticCause::MalformedSettings]);
        assert_eq!(
            read(r#"{"max_agent_steps": 1, "max_agent_steps": 2}"#),
            malformed
        );
        assert_eq!(read(r#"{"a": [{"b": 1, "b": 1}]}"#), malformed);
        assert_eq!(read(r#"{"a": 1, "\u0061": 1}"#), malformed);
        let apart = r#"{"a": {"b": 1}, "b": {"a": 1}, "c": [{"a": 1}, {"a": 1}]}"#;
        assert_eq!(read(apart), (true, vec![]));
    }

    /// Every key xfx reads from a settings layer.
    fn keys_xfx_reads() -> impl Iterator<Item = &'static str> {
        PROFILE_ONLY_KEYS.iter().copied().chain([
            "max_agent_steps",
            "context_limits",
            "providers",
            crate::workspace::access::ADDITIONAL_DIRECTORIES_KEY,
        ])
    }

    /// What each reader of a layer decides over `text` -- the profile's and
    /// the project's parse, the permission table, fx's refusal (for the
    /// workspace `/w`), the ignored-key notes, the saved directories -- its
    /// notes aside; and the notes.
    fn decisions(text: &str) -> (String, Vec<String>) {
        let root = Path::new("/w");
        let object = layer_json::object(text).expect("it reads");
        let mut diagnostics = Vec::new();
        let profile = parse_layer(
            &object,
            LayerKind::Profile,
            ConfigLayer::User,
            &mut diagnostics,
        );
        let project = parse_layer(
            &object,
            LayerKind::Project,
            ConfigLayer::Project,
            &mut diagnostics,
        );
        let table = permission_table(&object, &mut diagnostics).ok();
        report_ignored_profile_keys(&object, &mut diagnostics);
        let entry = exact_workspace_entry(&object, root, &mut diagnostics)
            .map(|entry| entry.map(crate::workspace::access::saved_from_entry));
        let causes: Vec<_> = diagnostics
            .iter()
            .map(|d| (d.layer, d.cause, d.setting_key.clone()))
            .collect();
        let decided = format!(
            "{profile:?} {project:?} {table:?} {entry:?} {:?} {causes:?}",
            fx_profile_refusal(&object, root)
        );
        let notes: Vec<_> = diagnostics.into_iter().filter_map(|d| d.note).collect();
        (decided, notes)
    }

    /// Each key's value, in the global object and in `/w`'s entry: what each
    /// reader decides, and the notes.
    fn decisions_at(key: &str, value: &str) -> ((String, String), (Vec<String>, Vec<String>)) {
        let global = decisions(&format!(r#"{{"{key}": {value}}}"#));
        let entry = decisions(&format!(
            r#"{{"workspaces": {{"/w": {{"{key}": {value}}}}}}}"#
        ));
        ((global.0, entry.0), (global.1, entry.1))
    }

    /// Bytes that are not UTF-8 are a file fx's parse refuses, as any bad
    /// byte: `std.json`'s scanner takes valid UTF-8 only (`Scanner.zig:16-34@0.17.0`),
    /// so it is `malformed_settings` in either layer -- not
    /// `unreadable_settings`, which is a file that would not open or read.
    #[test]
    fn bytes_that_are_not_utf8_are_malformed_settings_in_either_layer() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("settings.json");
        for layer in [ConfigLayer::User, ConfigLayer::Project] {
            for bytes in [&b"{\"zzz\": \"\xff\"}"[..], b"{\"a\": 1}\xc3", b"\xef\xbb"] {
                fs::write(&path, bytes).expect("a file");
                let mut diagnostics = Vec::new();
                let read = read_layer(&path, layer, &mut diagnostics);
                let causes: Vec<_> = diagnostics.iter().map(|d| d.cause).collect();
                assert_eq!(
                    (read.object.is_some(), causes),
                    (false, vec![DiagnosticCause::MalformedSettings]),
                    "{layer:?} {bytes:?}"
                );
            }
        }
    }

    /// No key xfx reads looks past the depth [`layer_json`] keeps: for every
    /// one, a value 200 deep -- kept 128 deep, the last container empty --
    /// decides what the same shape 8 deep does, in each reader of a layer:
    /// the profile's and the project's parse, the permission table, fx's
    /// refusal (in the global object and this workspace's entry), the
    /// ignored-key notes and the saved directories. One reader quotes the
    /// value it cannot read, a permission action's (`TableError::BadAction`),
    /// and it quotes the value as read, not the file's text: an action that
    /// starts 4 deep is kept 125 deep, its last container empty, where the
    /// file has 200 levels and a `1` -- an object chain and an array chain
    /// alike. fx quotes nothing there: its launch refuses the file
    /// (`.prd/tui-phase5/receipts/profile-json-limits/permission-note.txt`).
    #[test]
    fn no_key_xfx_reads_looks_past_the_depth_kept() {
        let arrays = |depth: usize| format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
        let objects = |depth: usize| format!("{}1{}", r#"{"a": "#.repeat(depth), "}".repeat(depth));
        let mut quoted = Vec::new();
        for key in keys_xfx_reads() {
            for nested in [&arrays as &dyn Fn(usize) -> String, &objects] {
                let at = |depth| decisions_at(key, &nested(depth));
                let (deep, shallow) = (at(200), at(8));
                assert_eq!(deep.0, shallow.0, "{key} {}", nested(1));
                if deep.1 != shallow.1 {
                    quoted.push((key, deep.1 .0));
                }
            }
        }
        let says =
            |action: &str| format!("`{action}` is not a permission action; use allow, ask or deny");
        // `{"permission": {"a": {"a": <the action>}}}`: the file's action is
        // 198 objects and a `1`; the one read starts 4 deep, so it is 125
        // objects, the last empty.
        let kept = format!("{}{{}}{}", r#"{"a":"#.repeat(124), "}".repeat(124));
        assert_eq!(quoted.len(), 1, "{quoted:?}");
        assert_eq!(quoted[0].0, PERMISSION_KEY);
        assert_eq!(quoted[0].1, [says(&kept)]);
        // A pattern's action that is an array chain (`{"permission": {"bash":
        // {"*": <the action>}}}`): it decides what 8 deep does, and the note
        // quotes 125 `[` and as many `]`, where the file has 200 and a `1`.
        let action = |depth| {
            format!(
                r#"{{"permission": {{"bash": {{"*": {}}}}}}}"#,
                arrays(depth)
            )
        };
        let (deep, shallow) = (decisions(&action(200)), decisions(&action(8)));
        assert_eq!(deep.0, shallow.0);
        let kept = format!("{}{}", "[".repeat(125), "]".repeat(125));
        assert_eq!(deep.1, [says(&kept)]);
    }

    /// No key xfx reads takes a number past `f64` as anything but a number
    /// that is no integer: for every one, `1e400` and a 400-digit integer
    /// decide what `1.5` does and `-1e400` what `-1.5` does, notes and all.
    /// fx's `.number_string` is the same to its readers as a `.float`: none
    /// in `src/core/config` takes either (`fx-src.txt` section 4).
    #[test]
    fn no_key_xfx_reads_takes_a_number_past_f64_as_other_than_a_float() {
        let huge = "7".repeat(400);
        for key in keys_xfx_reads() {
            for (past, float) in [("1e400", "1.5"), (huge.as_str(), "1.5"), ("-1e400", "-1.5")] {
                assert_eq!(
                    decisions_at(key, past),
                    decisions_at(key, float),
                    "{key}: {past}"
                );
            }
        }
    }

    /// fx starts on a number past `f64` and on any nesting at a key nothing
    /// reads (`.prd/tui-phase5/receipts/profile-json-limits/fx-fixtures.txt`),
    /// and refuses one at `max_agent_steps` that is no integer
    /// (`value != .integer`, `config_runtime.zig:1936@481104fd`): past `f64`,
    /// past `i64`, `1e-400` and `-0` alike. A number `std.json` keeps as its
    /// text leaves the others in the file as written: `max_agent_steps: 3`
    /// beside it is 3.
    #[test]
    fn a_number_past_f64_or_a_deep_value_is_read_as_fxs_parse_reads_it() {
        use ProfileRefusal::Rejected;
        let load = |profile: &str| {
            let dir = tempfile::tempdir().expect("a directory");
            let home = dir.path().join("home");
            let workspace = dir.path().join("work");
            fs::create_dir_all(home.join(PROFILE_DIR_NAME)).expect("a profile home");
            private(&home.join(PROFILE_DIR_NAME), 0o700);
            fs::create_dir_all(&workspace).expect("a workspace");
            let workspace = workspace.canonicalize().expect("canonical");
            let key = serde_json::json!(workspace.to_str().expect("utf-8")).to_string();
            let file = home.join(PROFILE_DIR_NAME).join(USER_SETTINGS_FILE);
            fs::write(&file, profile.replace("\"{ROOT}\"", &key)).expect("the profile");
            private(&file, 0o600);
            RuntimeConfig::load_with(&Environment::new(Some(home), BTreeMap::new()), &workspace)
                .expect("load")
        };
        let deep = |depth: usize| format!("{}{}", "[".repeat(depth - 1), "]".repeat(depth - 1));
        let huge = "7".repeat(400);
        let thirty = "123456789012345678901234567890";
        for value in ["1e400", "-1e400", &huge, thirty, "1e-400", "-0", &deep(129)] {
            for profile in [
                format!(r#"{{"zzz": {value}}}"#),
                format!(r#"{{"workspaces": {{"{{ROOT}}": {{"zzz": {value}}}}}}}"#),
            ] {
                let config = load(&profile);
                assert_eq!(config.profile_refusal, None, "{profile}");
                assert!(
                    config.diagnostics.is_empty(),
                    "{profile}: {:?}",
                    config.diagnostics
                );
            }
            for profile in [
                format!(r#"{{"max_agent_steps": {value}}}"#),
                format!(r#"{{"workspaces": {{"{{ROOT}}": {{"max_agent_steps": {value}}}}}}}"#),
            ] {
                assert_eq!(load(&profile).profile_refusal, Some(Rejected), "{profile}");
            }
        }
        // 32,753 is the deepest 64 KiB holds beside `"max_agent_steps": 3`.
        for depth in [128, 1_000, 32_753] {
            let profile = format!(r#"{{"zzz": {}, "max_agent_steps": 3}}"#, deep(depth));
            assert!(profile.len() <= MAX_SETTINGS_BYTES, "{depth}");
            let config = load(&profile);
            assert_eq!(config.profile_refusal, None, "{depth}");
            assert_eq!(config.max_agent_steps, 3, "{depth}");
        }
        let config = load(r#"{"zzz": 1e400, "yyy": -1e400, "max_agent_steps": 3}"#);
        assert_eq!((config.profile_refusal, config.max_agent_steps), (None, 3));
    }

    /// The project file: one fx reads -- a number past `f64` or a value 200
    /// deep at a key nothing reads -- is applied, where serde_json made it
    /// `malformed_settings`; one at `max_agent_steps` is that key's
    /// `invalid_value`, as `5.0` there is.
    #[test]
    fn a_project_file_fx_reads_is_applied() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join(PROJECT_SETTINGS_FILE);
        let read = |text: &str| {
            fs::write(&path, text).expect("a file");
            let mut diagnostics = Vec::new();
            let read = read_layer(&path, ConfigLayer::Project, &mut diagnostics);
            let Some(object) = read.object else {
                return (None, diagnostics.iter().map(|d| (d.cause, None)).collect());
            };
            let layer = parse_layer(
                &object,
                LayerKind::Project,
                ConfigLayer::Project,
                &mut diagnostics,
            );
            let keys: Vec<_> = diagnostics
                .iter()
                .map(|d| (d.cause, d.setting_key.clone()))
                .collect();
            (layer.max_agent_steps, keys)
        };
        let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
        for value in ["1e400", "-1e400", deep.as_str()] {
            let text = format!(r#"{{"zzz": {value}, "max_agent_steps": 3}}"#);
            assert_eq!(read(&text), (Some(3), vec![]), "{value}");
        }
        let key = Some("max_agent_steps".to_string());
        let invalid = (None, vec![(DiagnosticCause::InvalidValue, key)]);
        for value in ["1e400", "5.0", deep.as_str()] {
            assert_eq!(
                read(&format!(r#"{{"max_agent_steps": {value}}}"#)),
                invalid,
                "{value}"
            );
        }
    }

    /// Sets `path`'s mode bits, whatever the umask made them.
    fn private(path: &Path, mode: u32) {
        #[cfg(unix)]
        fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode))
            .expect("set a mode");
        #[cfg(not(unix))]
        let _ = (path, mode);
    }

    /// fx's read-only open of the profile, step by step
    /// (`settings_store.zig:340-391`, `:716-748`, `io.zig:213-286@481104fd`):
    /// unsafe before anything is opened, an open that fails before the mode,
    /// a mode open to group or other before any byte is read -- so a torn
    /// file nobody but its owner may write is refused, and the same file
    /// group may write to, or in a `~/.xfx` group may write to, is not.
    #[cfg(unix)]
    #[test]
    fn the_profile_is_opened_in_fxs_order_before_what_it_holds_counts() {
        type Lay = fn(&Path, &Path);
        fn torn(dir: &Path, file: &Path) {
            fs::create_dir_all(dir).expect("dir");
            private(dir, 0o700);
            fs::write(file, "{").expect("file");
            private(file, 0o600);
        }
        let cases: [(&str, Lay, ProfileOpen, Option<ProfileRefusal>); 12] = [
            ("nothing", |_, _| {}, ProfileOpen::Absent, None),
            (
                "a HOME nobody may list",
                |dir, file| {
                    torn(dir, file);
                    fs::write(file, "{}").expect("a valid file");
                    private(dir.parent().expect("home"), 0o300);
                },
                ProfileOpen::Unopenable,
                Some(ProfileRefusal::Rejected),
            ),
            (
                "torn",
                torn,
                ProfileOpen::Read,
                Some(ProfileRefusal::Rejected),
            ),
            (
                "torn, group may write the file",
                |dir, file| {
                    torn(dir, file);
                    private(file, 0o664);
                },
                ProfileOpen::NotRead,
                None,
            ),
            (
                "torn, other may write the file",
                |dir, file| {
                    torn(dir, file);
                    private(file, 0o602);
                },
                ProfileOpen::NotRead,
                None,
            ),
            (
                "torn, group may write the directory",
                |dir, file| {
                    torn(dir, file);
                    private(dir, 0o770);
                },
                ProfileOpen::NotRead,
                None,
            ),
            (
                "write-only, open to all",
                |dir, file| {
                    torn(dir, file);
                    private(file, 0o222);
                },
                ProfileOpen::Unopenable,
                Some(ProfileRefusal::Rejected),
            ),
            (
                "a directory nobody may list",
                |dir, file| {
                    torn(dir, file);
                    private(dir, 0o300);
                },
                ProfileOpen::Unopenable,
                Some(ProfileRefusal::Rejected),
            ),
            (
                "a second hard link",
                |dir, file| {
                    torn(dir, file);
                    fs::hard_link(file, dir.with_file_name("other")).expect("link");
                },
                ProfileOpen::Unsafe,
                Some(ProfileRefusal::Unsafe),
            ),
            (
                // Unsafe on the look, before an open that would fail.
                "a second hard link nobody may read",
                |dir, file| {
                    torn(dir, file);
                    fs::hard_link(file, dir.with_file_name("other")).expect("link");
                    private(file, 0o000);
                },
                ProfileOpen::Unsafe,
                Some(ProfileRefusal::Unsafe),
            ),
            (
                "a FIFO",
                |dir, file| {
                    fs::create_dir_all(dir).expect("dir");
                    private(dir, 0o700);
                    let made = crate::process::status(crate::process::command("mkfifo").arg(file))
                        .expect("run mkfifo");
                    assert!(made.success(), "a FIFO");
                },
                ProfileOpen::Unsafe,
                Some(ProfileRefusal::Unsafe),
            ),
            (
                "a file where the directory belongs",
                |dir, _| fs::write(dir, "{}").expect("a file"),
                ProfileOpen::Unsafe,
                Some(ProfileRefusal::Unsafe),
            ),
        ];
        for (name, lay, opened, refusal) in cases {
            let home = tempfile::tempdir().expect("a home");
            let workspace = tempfile::tempdir().expect("a workspace");
            let dir = home.path().join(PROFILE_DIR_NAME);
            let file = dir.join(USER_SETTINGS_FILE);
            lay(&dir, &file);
            // A reader the mode bits do not stop (root) cannot make these.
            let unstopped = match name {
                "write-only, open to all" | "a second hard link nobody may read" => {
                    fs::read(&file).is_ok()
                }
                "a directory nobody may list" => fs::read_dir(&dir).is_ok(),
                "a HOME nobody may list" => fs::read_dir(home.path()).is_ok(),
                _ => false,
            };
            if !unstopped {
                assert_eq!(profile_open(home.path()).0, opened, "{name}");
                let config = RuntimeConfig::load_with(
                    &Environment::new(Some(home.path().to_path_buf()), BTreeMap::new()),
                    workspace.path(),
                )
                .expect("load");
                assert_eq!(config.profile_refusal, refusal, "{name}");
            }
            private(home.path(), 0o700);
            if dir.is_dir() {
                private(&dir, 0o700);
            }
        }
    }

    /// The settings file's open on its own, the path standing as it may stand
    /// by the time the open comes, after the look: a link is not followed, a
    /// FIFO is not waited on, a second name or an open mode is seen on the
    /// open descriptor (`io.zig:238-261`, `settings_store.zig:744-746`).
    #[cfg(unix)]
    #[test]
    fn the_open_checks_what_it_opened_not_what_was_looked_at() {
        let root = tempfile::tempdir().expect("a root");
        let dir_path = root.path().join("profile");
        fs::create_dir(&dir_path).expect("dir");
        private(&dir_path, 0o700);
        let dir = rustix::fs::open(
            &dir_path,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY,
            rustix::fs::Mode::empty(),
        )
        .expect("the directory");
        let name = "settings.json";
        let file = dir_path.join(name);
        let fresh = |text: &str, mode: u32| {
            let _ = fs::remove_file(&file);
            fs::write(&file, text).expect("a file");
            private(&file, mode);
        };

        fresh("{}", 0o600);
        assert_eq!(open_settings(&dir, name).0, ProfileOpen::Read);
        fresh("{}", 0o664);
        assert_eq!(open_settings(&dir, name).0, ProfileOpen::NotRead);

        fresh("{}", 0o600);
        fs::rename(&file, dir_path.join("real.json")).expect("move");
        std::os::unix::fs::symlink("real.json", &file).expect("a link");
        assert_eq!(open_settings(&dir, name).0, ProfileOpen::Unsafe, "a link");

        fresh("{}", 0o600);
        fs::hard_link(&file, dir_path.join("other.json")).expect("a second name");
        assert_eq!(
            open_settings(&dir, name).0,
            ProfileOpen::Unsafe,
            "a hard link"
        );

        // A FIFO nobody writes to: an open that waited would wait forever, so
        // it runs on a thread, freed by a writer opened without waiting.
        let _ = fs::remove_file(&file);
        let made = crate::process::status(crate::process::command("mkfifo").arg(&file))
            .expect("run mkfifo");
        assert!(made.success(), "a FIFO");
        let (sent, got) = std::sync::mpsc::channel();
        let opener = {
            let dir = dir.try_clone().expect("the descriptor");
            std::thread::spawn(move || sent.send(open_settings(&dir, name).0))
        };
        // A failure joins the thread only once it has ended, within a bound;
        // one still running is left, so the test fails and never waits.
        let ended = |opener: std::thread::JoinHandle<_>| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !opener.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            opener.is_finished().then(|| opener.join())
        };
        match got.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(opened) => assert_eq!(opened, ProfileOpen::Unsafe, "a FIFO"),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the open stopped without an answer: {:?}", ended(opener))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let mut writer = fs::OpenOptions::new();
                std::os::unix::fs::OpenOptionsExt::custom_flags(
                    writer.write(true),
                    libc::O_NONBLOCK,
                );
                // Opens only while the waiting open is there to free, and is
                // held while the thread is given its time to end.
                let _writer = writer.open(&file);
                let _ = ended(opener);
                panic!("the open waited on a FIFO");
            }
        }
    }

    /// Any other layer is looked at before it is opened, as fx's
    /// `readOptionalFile` checks before its open (`config_runtime.zig:1415-1429`):
    /// a socket in the project file's place is not a file, not an open that
    /// fails.
    #[cfg(unix)]
    #[test]
    fn a_project_file_is_looked_at_before_it_is_opened() {
        let workspace = tempfile::tempdir().expect("a workspace");
        let path = workspace.path().join(PROJECT_SETTINGS_FILE);
        let _socket = std::os::unix::net::UnixListener::bind(&path).expect("a socket");
        let mut diagnostics = Vec::new();
        read_layer(&path, ConfigLayer::Project, &mut diagnostics);
        let causes: Vec<_> = diagnostics.iter().map(|d| d.cause).collect();
        assert_eq!(causes, [DiagnosticCause::MalformedSettings]);
    }

    /// A read-only open accepts a file with no name left: the settings save
    /// renamed another over it after the open (`io.zig:221-224`, `:281-286`).
    /// A second name is still unsafe.
    #[cfg(unix)]
    #[test]
    fn a_profile_renamed_over_after_its_open_is_read_and_a_linked_one_is_not() {
        use rustix::fs::{fstat, open, Mode, OFlags};
        let dir = tempfile::tempdir().expect("a directory");
        private(dir.path(), 0o700);
        let file = dir.path().join(USER_SETTINGS_FILE);
        fs::write(&file, "{}").expect("a file");
        private(&file, 0o600);
        let opened = open(&file, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).expect("open");
        let next = dir.path().join("next.json");
        fs::write(&next, "{}").expect("the next file");
        fs::rename(&next, &file).expect("renamed over");
        let stat = fstat(&opened).expect("the opened file");
        assert_eq!(stat.st_nlink, 0, "no name left");
        assert!(sole_regular(&stat), "a snapshot is not unsafe");

        fs::hard_link(&file, dir.path().join("other.json")).expect("a second name");
        let linked = open(&file, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).expect("open");
        assert!(!sole_regular(&fstat(&linked).expect("stat")), "a hard link");
    }

    /// The profile layer is read from the descriptor that was checked, not
    /// from the path: a file put in its place after the open is not what is
    /// judged.
    #[cfg(unix)]
    #[test]
    fn the_profile_layer_is_read_from_the_descriptor_that_was_checked() {
        let home = tempfile::tempdir().expect("a home");
        let dir = home.path().join(PROFILE_DIR_NAME);
        let file = dir.join(USER_SETTINGS_FILE);
        fs::create_dir(&dir).expect("dir");
        private(&dir, 0o700);
        fs::write(&file, r#"{"max_agent_steps": 7}"#).expect("the profile");
        private(&file, 0o600);
        let (opened, descriptor) = profile_open(home.path());
        assert_eq!(opened, ProfileOpen::Read);
        let torn = dir.join("torn.json");
        fs::write(&torn, "{").expect("a torn file");
        fs::rename(&torn, &file).expect("put in its place");
        let mut diagnostics = Vec::new();
        let read = read_user_layer(descriptor, Some(&file), &mut diagnostics);
        assert_eq!(
            read.object
                .and_then(|object| object.get("max_agent_steps").cloned()),
            Some(serde_json::json!(7)),
            "{diagnostics:?}"
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }
}
