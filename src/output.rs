//! Immutable snapshots and the renderers that turn them into bytes.
//!
//! Three output shapes exist and never mix:
//!
//! - human text, one `[surface] key=value` line per fact;
//! - a JSON document, exactly one newline-terminated line;
//! - a JSONL event stream, one newline-terminated object per event.
//!
//! Snapshots are built once from typed data and then only read. No snapshot
//! field holds xfx's own Gateway credential: a renderer cannot reach the token,
//! only the name of the environment variable it came from.
//!
//! What a tool returned is the opposite case, and it is rendered rather than
//! withheld. `SessionStepRow::Tool`'s `output` field carries a file's contents
//! or a command's output out of the session log, clipped to
//! `MAX_DETAIL_TEXT_BYTES`, and `xfx session <id>` prints it in the text shape
//! and serializes it into the JSON one. The clip bounds how much of a secret
//! the model was asked to read reaches the terminal, not whether any of it
//! does; README's "Safety, in plain terms" says what to do about that.

use std::borrow::Cow;
use std::io::{self, Write};

use serde::Serialize;

use crate::config::{Credential, ProviderRejection, RuntimeConfig};
use crate::provider::resolve_credential_for;
use crate::provider::ProviderId;
use crate::session::{SessionDetail, SessionList, SteerSource, TurnStep};
use crate::tools::{LineChanges, Outcome, Shown};

/// The help text shown when no credential is configured.
///
/// It names only what xfx actually supports. Upstream points at `fx login` and
/// `fx setup` (`vercel-labs/fx@580a0c5d tests/e2e/cli.test.ts:39-40`); xfx defers
/// both, so pointing at them would advertise a command that does not exist.
pub const MISSING_AUTH_HELP: &str =
    "xfx needs access to Vercel AI Gateway. Set VERCEL_OIDC_TOKEN or AI_GATEWAY_API_KEY.";

/// The label used when no credential resolved.
pub const MISSING_AUTH_LABEL: &str = "missing";

/// What the `provider` field says when no provider was validly chosen.
///
/// Not `gateway`. The compiled default is what xfx falls back to when *nothing*
/// selects a provider; a value it could not read is not nothing, and reporting it
/// as the default described a healthy gateway machine while every turn refused.
pub const REJECTED_PROVIDER_LABEL: &str = "rejected";

/// What the `auth` field says on the llmux provider.
///
/// It names an arrangement rather than a credential source, because on this
/// provider there is no source: llmux answers a loopback request without one, and
/// xfx sends none. `missing` would be the wrong word for that -- nothing is
/// absent and nothing needs to be set.
pub const LLMUX_AUTH_LABEL: &str = crate::provider::LLMUX_LOOPBACK_LABEL;

/// The sandbox xfx reports.
///
/// xfx does not confine commands in v0.1, so it reports `none`. Reporting a
/// sandbox it does not have would be the most dangerous lie in the product.
pub const SANDBOX_LABEL: &str = "none";

/// Whether the caller asked for text or JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Text,
    Json,
}

impl OutputFormat {
    /// `--json` selects JSON; its absence selects text.
    pub fn from_json_flag(json: bool) -> Self {
        if json {
            Self::Json
        } else {
            Self::Text
        }
    }
}

/// The authentication facts a snapshot may show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthSnapshot {
    /// The environment variable that supplied the credential, or `missing`.
    pub source: String,
    /// Whether the credential can be renewed without user action. xfx has no
    /// refreshable credential source yet, so this is always false.
    pub refreshable: bool,
    /// Guidance shown only when no credential resolved.
    pub help: Option<String>,
}

impl AuthSnapshot {
    /// Builds the snapshot from an optional credential, taking the source label
    /// and nothing else.
    pub fn from_credential(credential: Option<&Credential>) -> Self {
        match credential {
            Some(credential) => Self {
                source: credential.source_label().to_string(),
                refreshable: false,
                help: None,
            },
            None => Self {
                source: MISSING_AUTH_LABEL.to_string(),
                refreshable: false,
                help: Some(MISSING_AUTH_HELP.to_string()),
            },
        }
    }

    /// The same, but answering for the provider a turn will actually use.
    ///
    /// llmux answers a loopback request without any bearer value, so `missing`
    /// would be the wrong word there: nothing is absent and nothing needs to be
    /// set. Saying it anyway -- and pointing at two Vercel environment variables
    /// -- would diagnose a provider the operator deliberately configured away
    /// from, and would make `doctor` fail a machine that is working.
    ///
    /// The two unrunnable states answer differently again, and the `help` line
    /// is where they say so. Credential advice for a provider nobody validly
    /// chose is advice about the wrong problem, and on a machine where every
    /// turn refuses, silence here is the lie.
    pub fn for_config(config: &RuntimeConfig) -> Self {
        if let Some(rejected) = &config.provider_rejected {
            return Self {
                source: MISSING_AUTH_LABEL.to_string(),
                refreshable: false,
                help: Some(rejected_provider_help(rejected)),
            };
        }
        match resolve_credential_for(config.provider, config) {
            Some(credential) => Self {
                source: credential.source().label().to_string(),
                // No refreshable source exists in this build: no login is
                // implemented, so nothing here can be refreshed. Landing one
                // flips this field and rewrites `UPSTREAM.md` deviation #5 in
                // the same change -- the ledger is the contract, not this line.
                refreshable: false,
                help: None,
            },
            None => Self {
                source: MISSING_AUTH_LABEL.to_string(),
                refreshable: false,
                help: Some(match config.provider {
                    ProviderId::Gateway => MISSING_AUTH_HELP.to_string(),
                    ProviderId::Llmux => crate::llmux::MISSING_URL_HELP.to_string(),
                }),
            },
        }
    }
}

/// A recorded mode as a person reads it: fx's `permissionModeDisplayLabel`
/// (`permissions.zig:109-115@481104fd`), `full access` for `yolo`, on the
/// `[status]` and `[doctor]` lines and the `/status` rows
/// (`output_contracts.zig:765`, `:839`, `:1806`). `--json` keeps the wire word
/// (`:944-945`), as this snapshot does.
fn display_mode(label: &str) -> String {
    crate::config::PermissionMode::parse(label).map_or_else(
        || label.to_string(),
        |mode| mode.display_label().to_string(),
    )
}

/// What `xfx status` reports.
#[derive(Debug, Clone, Serialize)]
pub struct StatusSnapshot {
    pub kind: &'static str,
    pub model: String,
    /// Which provider a turn here would talk to. Always present: "which model"
    /// is only half an answer without "asked of what".
    pub provider: String,
    /// The daemon the llmux provider will use, when one resolved. Absent on the
    /// gateway provider, which has no configured url to report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_url: Option<String>,
    /// A provider selection xfx could not read, when a layer wrote one: as
    /// written when it has a provider name's shape
    /// ([`looks_like_a_provider_name`]), any other value by its length only
    /// (`<N characters, not shown>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_rejected: Option<String>,
    /// [`crate::BuildInfo::version`]: `0.2.0 (preview 2026-11-10-0019-
    /// ec40c7ad2e50)`, the line `--version` and the welcome line say. The
    /// channel and the revision follow it on their own, because a formula's
    /// test reads them (`build_channel`, `build_revision`). The `/status`
    /// panel's `Build` row stays upstream's `<channel> · <rev>`.
    pub version: String,
    pub build_channel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_revision: Option<String>,
    pub auth: String,
    pub auth_refreshable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_help: Option<String>,
    pub permission_mode: String,
    pub sandbox: String,
    pub workspace: String,
    pub history_turns: u64,
    pub session_permission_grants: u64,
    pub agent_step_limit: u32,
    /// How large the instructions ahead of the conversation are: xfx's own
    /// text, the user's file, the project's files and the context block, by
    /// the estimate compaction decides with
    /// ([`crate::agent::instructions::measured`]). Not the skills, the MCP
    /// servers or the tools.
    pub instruction_tokens: usize,
    /// Why the user's own `~/.xfx/AGENTS.md` is there and not among them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions_help: Option<String>,
    /// Whether the next turn asks for Ultra mode (`/ultrafast`), which the
    /// serving model may still not grant. Only the TUI's `/status` panel shows
    /// it (`Ultrafast`, `output_contracts.zig:773@481104fd`); the `status`
    /// command's lines and JSON are unchanged.
    #[serde(skip)]
    pub ultrafast_requested: bool,
    /// The interactive shell's session, which only the `/status` panel shows
    /// (`StatusSnapshot.session`, `output_contracts.zig:702-704@481104fd`).
    /// `None` outside a shell: `xfx status` runs in no session.
    #[serde(skip)]
    pub session: Option<ShellSession>,
}

/// The shell's session as the `/status` panel says it
/// (`StatusSnapshot.ShellSession`, `output_contracts.zig:719-727@481104fd`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellSession {
    /// The store refused this shell a session, so it saves nothing.
    Unavailable,
    /// The session this shell records into, or will at its first prompt.
    Open {
        id: String,
        /// `xfx --resume <id>` opens it now: its log is on disk.
        saved: bool,
    },
}

/// What the `/status` panel's `Settings` row says, in place of `Auth`, when
/// the profile settings could not be read at open
/// (`settings_error`, `output_contracts.zig:705-707@481104fd`).
const SETTINGS_UNREADABLE: &str = "couldn't be read: ";

/// What `status` reports about the session a turn here would continue.
///
/// Zero when there is none, which is a measured fact about the store rather
/// than a reserved field: `xfx status` in a directory that has never been asked
/// a question has nothing to continue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionFacts {
    pub history_turns: u64,
    pub permission_grants: u64,
}

impl StatusSnapshot {
    /// Builds the snapshot from resolved configuration and build metadata.
    pub fn new(config: &RuntimeConfig, build: crate::BuildInfo, session: SessionFacts) -> Self {
        let auth = AuthSnapshot::for_config(config);
        let (instruction_tokens, instructions_help) = crate::agent::instructions::measured(config);
        Self {
            kind: "status",
            model: config.model.clone(),
            provider: provider_label(config),
            provider_url: provider_url(config),
            provider_rejected: config
                .provider_rejected
                .as_ref()
                .map(|r| shown_provider_value(&r.value)),
            version: build.version(),
            build_channel: build.channel.to_string(),
            build_revision: build.revision().map(str::to_string),
            auth: auth.source,
            auth_refreshable: auth.refreshable,
            auth_help: auth.help,
            permission_mode: config.permission_mode.label().to_string(),
            sandbox: SANDBOX_LABEL.to_string(),
            workspace: config.workspace_root.display().to_string(),
            history_turns: session.history_turns,
            session_permission_grants: session.permission_grants,
            agent_step_limit: config.max_agent_steps,
            instruction_tokens,
            instructions_help,
            ultrafast_requested: config.ultrafast_mode,
            session: None,
        }
    }

    /// The `/status` panel's rows, a label and a value each, in upstream's
    /// order with the session first (`StatusSnapshot.panelRows`,
    /// `vercel-labs/fx@481104fd src/core/output/output_contracts.zig:731-783`).
    ///
    /// `settings_error` is why the profile settings did not read when the
    /// panel opened, if they did not: a `Settings` row then stands where the
    /// credential's rows would (`:754-764`).
    ///
    /// Where xfx has other facts than upstream, the rows follow xfx's
    /// (`docs/parity.md`, `/status`): `Provider` and `Endpoint` for a provider
    /// that is not the Gateway -- the llmux daemon, or a selection xfx could
    /// not read -- and no `Connected` row, which lists signed-in providers xfx
    /// has none of; a `Sandbox` row after `Permissions`, the confinement in
    /// force being a safety fact; an `Instructions` row, how much xfx says
    /// ahead of the conversation; and no `Updates` row, xfx having no updater.
    ///
    /// The values are not made terminal-safe here: the panel's rows are, at
    /// the door, whoever builds them (`crate::tui`'s `info_panel::Row`).
    pub fn panel_rows(&self, settings_error: Option<&str>) -> Vec<(&'static str, String)> {
        let mut rows = Vec::with_capacity(16);
        if let Some(session) = &self.session {
            rows.push((
                "Session",
                match session {
                    ShellSession::Unavailable => {
                        "none \u{b7} this shell can't save sessions".to_string()
                    }
                    ShellSession::Open { id, saved } => format!(
                        "{id} \u{b7} {}",
                        if *saved { "saved" } else { "not saved yet" }
                    ),
                },
            ));
        }
        rows.push(("Model", self.model.clone()));
        if self.provider != ProviderId::Gateway.label() {
            rows.push((
                "Provider",
                ProviderId::parse(&self.provider)
                    .map_or_else(|| self.provider.clone(), |id| id.entry().name.to_string()),
            ));
        }
        if let Some(url) = &self.provider_url {
            rows.push(("Endpoint", url.clone()));
        }
        match settings_error {
            Some(error) => rows.push(("Settings", format!("{SETTINGS_UNREADABLE}{error}"))),
            None => {
                let mut auth = self.auth.clone();
                if self.auth_refreshable {
                    auth.push_str(" \u{b7} refreshable");
                }
                rows.push(("Auth", auth));
                if let Some(help) = &self.auth_help {
                    rows.push(("Auth help", help.clone()));
                }
            }
        }
        rows.push(("Permissions", display_mode(&self.permission_mode)));
        rows.push(("Sandbox", self.sandbox.clone()));
        rows.push(("Workspace", self.workspace.clone()));
        rows.push(("Turns", self.history_turns.to_string()));
        rows.push(("Session grants", self.session_permission_grants.to_string()));
        let mut instructions = format!("~{} tokens", self.instruction_tokens);
        if let Some(help) = &self.instructions_help {
            instructions.push_str(&format!(" \u{b7} {help}"));
        }
        rows.push(("Instructions", instructions));
        rows.push((
            "Step limit",
            match self.agent_step_limit {
                0 => "unlimited".to_string(),
                limit => limit.to_string(),
            },
        ));
        rows.push((
            "Ultrafast",
            if self.ultrafast_requested {
                "requested"
            } else {
                "not requested"
            }
            .to_string(),
        ));
        rows.push((
            "Build",
            match &self.build_revision {
                Some(revision) if !revision.is_empty() => {
                    format!("{} \u{b7} {revision}", self.build_channel)
                }
                _ => self.build_channel.clone(),
            },
        ));
        rows
    }

    /// One `[status] key=value` line per fact, in a fixed order.
    pub fn render_text(&self) -> String {
        self.lines("[status] ")
    }

    /// The same facts in the same order, one bare `key=value` row each.
    ///
    /// The body of the TUI's `» status:` notice, which is upstream's shape for
    /// the same report (`StatusSnapshot.renderInteractiveBody`,
    /// `vercel-labs/fx@c1db9191 src/core/output/output_contracts.zig:554-584`):
    /// the notice's glyph and topic say what `[status] ` says on a line of its
    /// own, so the rows carry no prefix. One list with two readers, so the
    /// command line and the band cannot disagree about which facts there are
    /// or what order they come in.
    pub fn notice_body(&self) -> String {
        self.lines("")
    }

    /// Every fact as `<prefix>key=value`, one per line.
    fn lines(&self, prefix: &str) -> String {
        let mut out = String::new();
        let mut line = |key: &str, value: &str| {
            out.push_str(prefix);
            out.push_str(key);
            out.push('=');
            out.push_str(value);
            out.push('\n');
        };
        line("model", &self.model);
        // Directly after the model, which is the fact it qualifies: a model name
        // means nothing without the endpoint it is asked of.
        line("provider", &self.provider);
        if let Some(url) = &self.provider_url {
            line("provider_url", url);
        }
        if let Some(rejected) = &self.provider_rejected {
            line("provider_rejected", rejected);
        }
        line("version", &self.version);
        line("build_channel", &self.build_channel);
        if let Some(revision) = &self.build_revision {
            line("build_revision", revision);
        }
        line("auth", &self.auth);
        line("auth_refreshable", &self.auth_refreshable.to_string());
        if let Some(help) = &self.auth_help {
            line("auth_help", help);
        }
        line("permission_mode", &display_mode(&self.permission_mode));
        line("sandbox", &self.sandbox);
        line("workspace", &self.workspace);
        line("history_turns", &self.history_turns.to_string());
        line(
            "session_permission_grants",
            &self.session_permission_grants.to_string(),
        );
        line("agent_step_limit", &self.agent_step_limit.to_string());
        line("instruction_tokens", &self.instruction_tokens.to_string());
        if let Some(help) = &self.instructions_help {
            line("instructions_help", help);
        }
        out
    }

    /// Exactly one newline-terminated JSON document.
    pub fn render_json(&self) -> String {
        render_json_document(self)
    }

    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }
}

/// What `status` and `doctor` say about a provider selection xfx could not read.
///
/// It names the setting, because the operator has to be able to find it in a
/// file xfx will not edit for them, and quotes the value as written when it
/// has a provider name's shape ([`looks_like_a_provider_name`]); any other
/// value it gives by its length only.
pub fn rejected_provider_help(rejected: &ProviderRejection) -> String {
    let quoted = if rejected.value.is_empty() {
        "a value that is not a string".to_string()
    } else if looks_like_a_provider_name(&rejected.value) {
        format!("`{}`", rejected.value)
    } else {
        format!(
            "a value of {} characters that is not a provider name (not shown)",
            rejected.value.chars().count()
        )
    };
    format!(
        "provider=rejected: the `{}` setting is {quoted}, which xfx cannot read; set it to `{}` or `{}`. \
         Until then every turn refuses, because guessing would send the prompt to an \
         endpoint you did not choose",
        rejected.key,
        ProviderId::Gateway.label(),
        ProviderId::Llmux.label()
    )
}

/// The longest rejected provider value shown as written.
const SHOWN_PROVIDER_VALUE_MAX: usize = 16;

/// Whether a provider value xfx could not read has the shape it shows as
/// written: a lowercase word of at most 16 characters, `[a-z0-9._-]` with a
/// letter first -- the shape of a misspelt provider name, `anthropc`. Any
/// other value -- a key pasted into the setting by mistake, say, which
/// `status`, `doctor`, `/status` and every refused turn would otherwise print,
/// and which no terminal escaping hides -- is given by its length only. A
/// value in the shape is shown whatever it is.
fn looks_like_a_provider_name(value: &str) -> bool {
    let mut chars = value.chars();
    value.len() <= SHOWN_PROVIDER_VALUE_MAX
        && chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// A rejected provider value as the `provider_rejected` field carries it:
/// the value when it looks like a provider name ([`looks_like_a_provider_name`]),
/// otherwise how long it is and that it is not shown.
fn shown_provider_value(value: &str) -> String {
    if value.is_empty() || looks_like_a_provider_name(value) {
        value.to_string()
    } else {
        format!("<{} characters, not shown>", value.chars().count())
    }
}

/// The label a snapshot uses for the configured provider.
fn provider_label(config: &RuntimeConfig) -> String {
    match config.provider_rejected {
        Some(_) => REJECTED_PROVIDER_LABEL.to_string(),
        None => config.provider.label().to_string(),
    }
}

/// The endpoint a snapshot reports, when the provider has one to report.
///
/// Only the llmux provider does. The gateway's endpoint is a compiled default an
/// environment variable may override, and printing it would put a URL nothing in
/// the profile chose next to one that was chosen -- which is exactly the
/// distinction these two fields exist to make.
fn provider_url(config: &RuntimeConfig) -> Option<String> {
    if config.provider_rejected.is_some() {
        return None;
    }
    match config.provider {
        ProviderId::Gateway => None,
        ProviderId::Llmux => config.llmux_url.as_deref().map(one_line),
    }
}

/// What `xfx setup <provider>` reports.
///
/// For providers with a catalog, `models` is the catalog size rather than the catalog.
/// A setup receipt is something a person reads to confirm what happened, and a
/// document that grew with a daemon's model list would be unbounded output for a fact
/// nobody asked for; `xfx status` names the one model that was actually chosen.
#[derive(Debug, Clone, Serialize)]
pub struct SetupSnapshot {
    pub kind: &'static str,
    pub provider: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<usize>,
    pub model: String,
    /// Why that model, so a replaced one is a decision the operator can see
    /// rather than something they discover later.
    pub model_reason: String,
    pub auth: String,
    pub settings_path: String,
    /// What will still outrank the file that was just written, when anything
    /// does. Absent when the profile is the last word, which is the usual case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overridden_by: Option<String>,
    /// A warning about missing credential or configuration.
    /// Warnings are stderr-only; this field is never serialized to JSON.
    #[serde(skip)]
    pub credential_warning: Option<String>,
}

impl SetupSnapshot {
    pub fn new(report: &crate::provider::setup::SetupReport) -> Self {
        let auth = report
            .credential
            .as_ref()
            .map(|cred| cred.label())
            .unwrap_or_else(|| MISSING_AUTH_LABEL.to_string());

        Self {
            kind: "setup",
            provider: report.provider.label(),
            url: report.url.as_ref().map(|s| one_line(s)),
            models: report.models,
            model: one_line(&report.model),
            model_reason: one_line(&report.model_reason),
            auth,
            settings_path: report.settings_path.display().to_string(),
            overridden_by: report.overridden_by.as_ref().map(|s| one_line(s)),
            credential_warning: report.credential_warning.clone(),
        }
    }

    /// A warning about missing credential or configuration.
    ///
    /// It is a fact about their setup rather than about the override layer,
    /// so it goes to stderr in both output modes.
    pub fn credential_warning(&self) -> Option<String> {
        self.credential_warning.clone()
    }

    /// The warning an operator has to see even when they asked for JSON.
    ///
    /// It is a fact about their shell rather than about the setup, so it goes to
    /// stderr in both output modes: a `--json` caller's stdout stays exactly one
    /// document, and a person watching the terminal is still told that what they
    /// just configured is not what the next turn will use.
    pub fn override_warning(&self) -> Option<String> {
        self.overridden_by.as_ref().map(|source| {
            format!(
                "xfx: {source} outranks the profile, so this configuration is not what \
                 the next turn in this shell will use"
            )
        })
    }

    /// One `[setup] key=value` line per fact, in a fixed order.
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        let mut line = |key: &str, value: &str| {
            out.push_str("[setup] ");
            out.push_str(key);
            out.push('=');
            out.push_str(value);
            out.push('\n');
        };
        line("provider", self.provider);
        if let Some(url) = &self.url {
            line("url", url);
        }
        if let Some(models) = self.models {
            line("models", &models.to_string());
        }
        line("model", &self.model);
        line("model_reason", &self.model_reason);
        line("auth", &self.auth);
        line("settings_path", &self.settings_path);
        if let Some(source) = &self.overridden_by {
            line("overridden_by", source);
        }
        out
    }

    /// Exactly one newline-terminated JSON document.
    pub fn render_json(&self) -> String {
        render_json_document(self)
    }

    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }
}

/// The outcome of one diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

impl CheckStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

/// One named diagnostic result.
#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
}

impl DoctorCheck {
    pub fn new(name: impl Into<String>, status: CheckStatus, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status,
            detail: detail.into(),
        }
    }
}

/// What `xfx doctor` reports.
#[derive(Debug, Clone, Serialize)]
pub struct DoctorSnapshot {
    pub kind: &'static str,
    pub ok_count: usize,
    pub warn_count: usize,
    pub fail_count: usize,
    pub workspace: String,
    pub model: String,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_rejected: Option<String>,
    pub auth: String,
    pub auth_refreshable: bool,
    pub permission_mode: String,
    pub agent_step_limit: u32,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorSnapshot {
    /// Builds the snapshot, deriving the aggregate counts from the checks so the
    /// two can never disagree.
    pub fn new(config: &RuntimeConfig, checks: Vec<DoctorCheck>) -> Self {
        let auth = AuthSnapshot::for_config(config);
        let count = |status: CheckStatus| checks.iter().filter(|c| c.status == status).count();
        Self {
            kind: "doctor",
            ok_count: count(CheckStatus::Ok),
            warn_count: count(CheckStatus::Warn),
            fail_count: count(CheckStatus::Fail),
            workspace: config.workspace_root.display().to_string(),
            model: config.model.clone(),
            provider: provider_label(config),
            provider_url: provider_url(config),
            provider_rejected: config
                .provider_rejected
                .as_ref()
                .map(|r| shown_provider_value(&r.value)),
            auth: auth.source,
            auth_refreshable: auth.refreshable,
            permission_mode: config.permission_mode.label().to_string(),
            agent_step_limit: config.max_agent_steps,
            checks,
        }
    }

    /// Aggregate counts first, then the resolved facts, then one line per check.
    pub fn render_text(&self) -> String {
        let mut out = format!(
            "[doctor] ok={} warn={} fail={}\n",
            self.ok_count, self.warn_count, self.fail_count
        );
        out.push_str(&format!("[doctor] workspace={}\n", self.workspace));
        out.push_str(&format!("[doctor] model={}\n", self.model));
        out.push_str(&format!("[doctor] provider={}\n", self.provider));
        if let Some(url) = &self.provider_url {
            out.push_str(&format!("[doctor] provider_url={url}\n"));
        }
        if let Some(rejected) = &self.provider_rejected {
            out.push_str(&format!("[doctor] provider_rejected={rejected}\n"));
        }
        out.push_str(&format!("[doctor] auth={}\n", self.auth));
        out.push_str(&format!(
            "[doctor] auth_refreshable={}\n",
            self.auth_refreshable
        ));
        out.push_str(&format!(
            "[doctor] permission_mode={}\n",
            display_mode(&self.permission_mode)
        ));
        out.push_str(&format!(
            "[doctor] agent_step_limit={}\n",
            self.agent_step_limit
        ));
        for check in &self.checks {
            out.push_str(&format!(
                "[{}] {}: {}\n",
                check.status.label(),
                check.name,
                check.detail
            ));
        }
        out
    }

    /// Exactly one newline-terminated JSON document.
    pub fn render_json(&self) -> String {
        render_json_document(self)
    }

    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }
}

// ---------------------------------------------------------------------------
// sessions
// ---------------------------------------------------------------------------

/// How many turns `session` shows before it says it stopped.
pub(crate) const MAX_DETAIL_TURNS: usize = 50;

/// How many bytes of one recorded text `session` shows.
///
/// A session detail is a summary a person reads, not an export: a turn that
/// read a 200 KiB file must not put 200 KiB on a terminal.
const MAX_DETAIL_TEXT_BYTES: usize = 2_000;

/// What `xfx sessions` reports.
///
/// # Every session-controlled value is flattened
///
/// A manifest is a file, and a file is something an attacker or a mistake can
/// write. The text renderer promises one labelled fact per line, so a workspace
/// path or a model name containing a newline would let a session forge a row --
/// a second `[session] id=...` line naming a session that does not exist, or a
/// `[turn]` line claiming an outcome nobody recorded. Every value that comes
/// from a session therefore goes through [`one_line`] on its way to text, not
/// only the ones that obviously carry prose.
#[derive(Debug, Clone, Serialize)]
pub struct SessionsSnapshot {
    pub kind: &'static str,
    /// `workspace` or `all`.
    pub scope: &'static str,
    pub count: usize,
    /// Whether the caller's limit cut the list short.
    pub has_more: bool,
    /// Whether the store holds more sessions than one scan considers, so there
    /// are rows this listing never looked at.
    pub truncated: bool,
    /// Session directories that could not be trusted and were skipped.
    pub skipped_invalid: usize,
    pub sessions: Vec<SessionRow>,
}

/// One line of a listing.
#[derive(Debug, Clone, Serialize)]
pub struct SessionRow {
    pub id: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub workspace: String,
    pub origin_workspace: String,
    pub history_turns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl SessionsSnapshot {
    pub fn new(list: &SessionList) -> Self {
        Self {
            kind: "sessions",
            scope: list.scope,
            count: list.sessions.len(),
            has_more: list.has_more,
            truncated: list.truncated,
            skipped_invalid: list.skipped_invalid,
            sessions: list
                .sessions
                .iter()
                .map(|summary| SessionRow {
                    id: one_line(&summary.id),
                    created_at_ms: summary.created_at_ms,
                    updated_at_ms: summary.updated_at_ms,
                    workspace: one_line(&summary.workspace_root),
                    origin_workspace: one_line(&summary.origin_workspace_root),
                    history_turns: summary.history_turns,
                    title: summary.title.as_deref().map(one_line),
                })
                .collect(),
        }
    }

    /// A header line, then one line per session, in the same order as the JSON.
    pub fn render_text(&self) -> String {
        let mut out = format!(
            "[sessions] scope={} count={} has_more={} truncated={} skipped_invalid={}\n",
            self.scope, self.count, self.has_more, self.truncated, self.skipped_invalid
        );
        for row in &self.sessions {
            // Every field here was flattened when the row was built, so a
            // recorded newline cannot end this line early and start a forged one.
            out.push_str(&format!(
                "[session] id={} updated_at_ms={} turns={} workspace={} title={}\n",
                row.id,
                row.updated_at_ms,
                row.history_turns,
                row.workspace,
                row.title.as_deref().unwrap_or("")
            ));
        }
        out
    }

    pub fn render_json(&self) -> String {
        render_json_document(self)
    }

    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }
}

/// One step of a recorded turn, bounded for display.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum SessionStepRow {
    Assistant {
        text: String,
        /// The tools the step asked for, by name and in order.
        tool_calls: Vec<String>,
    },
    Tool {
        call_id: String,
        tool: String,
        ok: bool,
        /// What the tool actually returned, clipped to `MAX_DETAIL_TEXT_BYTES`.
        ///
        /// A file's contents or a command's output, verbatim up to the clip, so
        /// this is the one snapshot field a reader's own secret can reach. It is
        /// printed by the text renderer and serialized into the JSON document
        /// alike: `xfx session <id>` shows what the model was shown.
        output: String,
    },
    /// What the user said when they answered the approval one call needed.
    Feedback {
        /// Which call they said it about. On the wire the sentence sits after
        /// every result of its step, so this correlation is the only thing left
        /// that says which call it was about.
        call_id: String,
        /// What they said, clipped to `MAX_DETAIL_TEXT_BYTES` like every other
        /// recorded text. Shown rather than withheld: unlike `Tool::output`
        /// this is the user's own sentence, and a session view that hid it
        /// would hide the half of the exchange the user wrote.
        text: String,
    },
    /// A prompt the person sent into the turn while it ran, which the turn
    /// took (`crate::agent::steering`).
    Steer {
        /// What they typed, clipped like every other recorded text.
        text: String,
    },
    /// xfx's own request to go on with a goal (`crate::goal`).
    FollowUp { text: String },
}

/// One recorded turn, bounded for display.
#[derive(Debug, Clone, Serialize)]
pub struct SessionTurnRow {
    pub user: String,
    pub steps: Vec<SessionStepRow>,
    /// Absent for a turn whose conclusion never reached the log, which is what
    /// a crash mid-turn looks like.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<crate::session::TurnConclusion>,
}

/// One standing approval, exactly as it will be reused.
#[derive(Debug, Clone, Serialize)]
pub struct SessionGrantRow {
    pub tool: String,
    pub target: String,
}

/// What `xfx session` reports.
#[derive(Debug, Clone, Serialize)]
pub struct SessionDetailSnapshot {
    pub kind: &'static str,
    pub id: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub workspace: String,
    pub origin_workspace: String,
    pub model: String,
    pub permission_mode: String,
    pub history_turns: u64,
    pub permission_grants: u64,
    /// Every standing approval, by tool and exact target.
    ///
    /// A count is not enough. These are approvals that outlive the process that
    /// gave them: the next `ask --resume-id` will act on them without asking
    /// again, so the only honest way to show them is the same `tool` + `target`
    /// pair the policy will match on. "3 grants" tells a user they have lost
    /// track of something without telling them what.
    pub grants: Vec<SessionGrantRow>,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    /// The project-instruction files in force at the last recorded turn. Kept
    /// as provenance only: the next turn rediscovers them.
    pub context_sources: Vec<String>,
    /// Whether older turns were left out of `turns`.
    pub truncated: bool,
    pub turns: Vec<SessionTurnRow>,
}

impl SessionDetailSnapshot {
    pub fn new(detail: &SessionDetail) -> Self {
        let state = &detail.state;
        let skipped = state.turns.len().saturating_sub(MAX_DETAIL_TURNS);
        let turns = state
            .turns
            .iter()
            .skip(skipped)
            .map(|turn| SessionTurnRow {
                user: clip_text(&turn.user),
                steps: turn
                    .steps
                    .iter()
                    .map(|step| match step {
                        // `raw_content` is deliberately not read: a session
                        // renderer shows what the user and the tools said, and
                        // reasoning is preserved for the wire, never displayed.
                        TurnStep::Assistant {
                            text, tool_calls, ..
                        } => SessionStepRow::Assistant {
                            text: clip_text(text),
                            // A tool name is a string out of the log, and the
                            // log is read as untrusted whatever a live provider
                            // would have produced. The text renderer joins these
                            // onto one line, so a newline in one would end that
                            // row and start a forged one.
                            tool_calls: tool_calls
                                .iter()
                                .map(|call| clip_text(&one_line(&call.name)))
                                .collect(),
                        },
                        TurnStep::ToolResult {
                            call_id,
                            tool,
                            ok,
                            output,
                            ..
                        } => SessionStepRow::Tool {
                            call_id: clip_text(&one_line(call_id)),
                            tool: clip_text(&one_line(tool)),
                            ok: *ok,
                            output: clip_text(output),
                        },
                        // Bounded and flattened like every other recorded text,
                        // and by the same two functions: a sentence out of a log
                        // is read as untrusted however it got there, so it can
                        // neither fill a terminal nor end its own row and forge
                        // the next one. Neither changes what was stored.
                        TurnStep::ToolFeedback { call_id, text } => SessionStepRow::Feedback {
                            call_id: clip_text(&one_line(call_id)),
                            text: clip_text(text),
                        },
                        TurnStep::Steered { text, source } => match source {
                            SteerSource::User => SessionStepRow::Steer {
                                text: clip_text(text),
                            },
                            SteerSource::Goal => SessionStepRow::FollowUp {
                                text: clip_text(text),
                            },
                        },
                    })
                    .collect(),
                outcome: turn.outcome.as_ref().map(flatten_conclusion),
            })
            .collect();

        Self {
            kind: "session",
            id: one_line(&state.id),
            created_at_ms: state.created_at_ms,
            updated_at_ms: state.updated_at_ms,
            workspace: one_line(&state.workspace_root),
            origin_workspace: one_line(&state.origin_workspace_root),
            model: one_line(&state.model),
            permission_mode: state.permission_mode.label().to_string(),
            history_turns: state.turns.len() as u64,
            permission_grants: state.grants.len() as u64,
            grants: state
                .grants
                .iter()
                .map(|grant| SessionGrantRow {
                    tool: one_line(&grant.tool),
                    target: clip_text(&one_line(&grant.target)),
                })
                .collect(),
            total_input_tokens: state.total_input_tokens,
            total_output_tokens: state.total_output_tokens,
            context_sources: state
                .context_sources
                .iter()
                .map(|source| clip_text(&one_line(source)))
                .collect(),
            truncated: skipped > 0,
            turns,
        }
    }

    /// The session's facts, then one line per recorded step.
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        let mut line = |key: &str, value: &str| {
            out.push_str("[session] ");
            out.push_str(key);
            out.push('=');
            out.push_str(value);
            out.push('\n');
        };
        line("id", &self.id);
        line("created_at_ms", &self.created_at_ms.to_string());
        line("updated_at_ms", &self.updated_at_ms.to_string());
        line("workspace", &self.workspace);
        line("origin_workspace", &self.origin_workspace);
        line("model", &self.model);
        line("permission_mode", &self.permission_mode);
        line("history_turns", &self.history_turns.to_string());
        line("permission_grants", &self.permission_grants.to_string());
        line("total_input_tokens", &self.total_input_tokens.to_string());
        line("total_output_tokens", &self.total_output_tokens.to_string());
        line("truncated", &self.truncated.to_string());
        for source in &self.context_sources {
            line("context_source", source);
        }
        // The exact standing approvals, not just how many. Each one is what a
        // later resume will act on without asking.
        for grant in &self.grants {
            out.push_str(&format!(
                "[grant] tool={} target={}\n",
                grant.tool, grant.target
            ));
        }

        for (index, turn) in self.turns.iter().enumerate() {
            out.push_str(&format!(
                "[turn] index={index} role=user text={}\n",
                one_line(&turn.user)
            ));
            for step in &turn.steps {
                match step {
                    SessionStepRow::Assistant { text, tool_calls } => out.push_str(&format!(
                        "[turn] index={index} role=assistant tools={} text={}\n",
                        tool_calls.join(","),
                        one_line(text)
                    )),
                    SessionStepRow::Tool {
                        call_id,
                        tool,
                        ok,
                        output,
                    } => out.push_str(&format!(
                        "[turn] index={index} role=tool call_id={call_id} tool={tool} ok={ok} output={}\n",
                        one_line(output)
                    )),
                    // Shown, and shown as the user's own row: the call it was
                    // said about is named, because on the wire the sentence
                    // sits behind every result of its step and the correlation
                    // is all that is left of which one it answered.
                    SessionStepRow::Feedback { call_id, text } => out.push_str(&format!(
                        "[turn] index={index} role=feedback call_id={call_id} text={}\n",
                        one_line(text)
                    )),
                    // The person's own row, as a prompt is.
                    SessionStepRow::Steer { text } => out.push_str(&format!(
                        "[turn] index={index} role=steer text={}\n",
                        one_line(text)
                    )),
                    SessionStepRow::FollowUp { text } => out.push_str(&format!(
                        "[turn] index={index} role=follow_up text={}\n",
                        one_line(text)
                    )),
                }
            }
            let outcome = match &turn.outcome {
                Some(crate::session::TurnConclusion::Final {
                    finish_reason,
                    steps,
                }) => format!("final finish_reason={finish_reason} steps={steps}"),
                Some(crate::session::TurnConclusion::Interrupted { reason, .. }) => {
                    format!("interrupted reason={}", one_line(reason))
                }
                None => "unfinished".to_string(),
            };
            out.push_str(&format!("[turn] index={index} outcome={outcome}\n"));
        }
        out
    }

    pub fn render_json(&self) -> String {
        render_json_document(self)
    }

    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }
}

/// A recorded conclusion with every string of it made safe to render.
///
/// `finish_reason` looks like a closed vocabulary -- `stop`, `length`,
/// `tool-calls` -- and it is, coming from a live provider. It is not a closed
/// vocabulary coming off the disk, which is where this one came from. The reader
/// treats the log as untrusted input rather than as something xfx wrote, because
/// on any run where that distinction matters, xfx did not write it.
fn flatten_conclusion(outcome: &crate::session::TurnConclusion) -> crate::session::TurnConclusion {
    use crate::session::TurnConclusion;
    match outcome {
        TurnConclusion::Final {
            finish_reason,
            steps,
        } => TurnConclusion::Final {
            finish_reason: clip_text(&one_line(finish_reason)),
            steps: *steps,
        },
        TurnConclusion::Interrupted {
            reason,
            terminal_reason,
            cancellation_origin,
        } => TurnConclusion::Interrupted {
            reason: clip_text(&one_line(reason)),
            terminal_reason: *terminal_reason,
            cancellation_origin: *cancellation_origin,
        },
    }
}

/// `text` clipped to [`MAX_DETAIL_TEXT_BYTES`], on a character boundary, with a
/// sentinel that says it was clipped.
fn clip_text(text: &str) -> String {
    if text.len() <= MAX_DETAIL_TEXT_BYTES {
        return text.to_string();
    }
    let mut end = MAX_DETAIL_TEXT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}... [clipped at {MAX_DETAIL_TEXT_BYTES} bytes]",
        &text[..end]
    )
}

/// `text` with every control character turned into a space.
///
/// The text renderer promises one fact per line, and a recorded prompt is the
/// one place a newline can arrive from outside xfx.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

/// Serializes to exactly one line and terminates it.
///
/// Every JSON surface goes through here so "one newline-terminated document" is
/// a property of the module rather than of each call site.
fn render_json_document<T: Serialize>(value: &T) -> String {
    let mut document = serde_json::to_string(value).expect("snapshots are always serializable");
    document.push('\n');
    document
}

/// A streamed turn event.
///
/// The variants are the closed set the design fixes for `ask --json`
/// (`docs/superpowers/specs/2026-08-21-xfx-rust-port-design.md`, "Output
/// contracts"). Task 1 defines and renders them; the agent loop that produces
/// them arrives with the Gateway turn.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// A fragment of assistant text, in arrival order.
    AssistantDelta { text: String },
    /// The answer was cut and starts over. `discarded` is what had arrived of
    /// it, the last fragments before this event, and is no part of the answer.
    AssistantRestarted { discarded: String },
    /// A tool call was admitted and is about to run.
    ToolStart {
        call_id: String,
        tool: String,
        /// What the terminal's transcript names the call by.
        ///
        /// **Not serialized**, and that is a decision about the `--json`
        /// contract rather than an oversight: the closed set above is what a
        /// consumer of `ask --json` was promised, and a field added to it is a
        /// change to that promise. The interactive surface is the one that
        /// draws rows, and it reads this in-process (`crate::tui::bridge`).
        #[serde(skip)]
        shown: Shown,
    },
    /// A tool call finished, correlated to its start by `call_id`.
    ToolResult {
        call_id: String,
        tool: String,
        ok: bool,
        detail: String,
        /// How it ended, for a row ([`Outcome`]). Not serialized, for the
        /// reason `ToolStart`'s `shown` is not.
        #[serde(skip)]
        outcome: Outcome,
        /// The lines a file change added and removed. Not serialized either.
        #[serde(skip)]
        changes: Option<LineChanges>,
        /// What else its row says. Nor is this.
        #[serde(skip)]
        end: crate::tools::row::End,
    },
    /// What the user said when they answered the approval one call needed.
    ///
    /// Emitted at the **same flush** as the journal frame and the user message
    /// that carry it (`crate::agent::machine`'s `flush_amendments`), so a
    /// consumer sees it exactly when the model does: after every result of the
    /// step, in call order, and never for a turn the user interrupted.
    ///
    /// Correlated by `call_id`, because by the time it is delivered the
    /// sentence sits behind every result of its step and the position no longer
    /// says which call it answered. `text` is the user's own words, unbounded
    /// and unflattened here -- what a *display* does with them is the sink's
    /// (`TextSink` clips and flattens; `JsonlSink` escapes by serializing).
    ToolFeedback { call_id: String, text: String },
    /// The turn completed. Emitted exactly once on a successful turn.
    Final {
        output: String,
        /// `length` when the answer stopped at the output limit, so its end is
        /// missing. Left out for one that finished: a consumer of `ask --json`
        /// reads the line it always has, and a cut answer is the one it must
        /// not take for whole.
        #[serde(skip_serializing_if = "Option::is_none")]
        finish_reason: Option<&'static str>,
    },
    /// The turn failed. Emitted exactly once instead of `Final`.
    Error { message: String },
}

/// What a turn that ended on an answer cut at its output limit says, once and
/// on every surface (`emitProviderLengthNotice`, `assistant_stream.zig:1080-1083`
/// at v0.0.21).
pub const CUT_SHORT: &str = "The response hit the provider's length limit and may be incomplete.";

/// The answer that was cut is gone, and this one is another (upstream's words,
/// `beginRecoveryAttempt`, `assistant_stream.zig` at v0.0.21).
pub const RESTARTED: &str = "\u{21bb} Restarted the answer";

/// A request that failed and will be sent again ([`EventSink::resending`]).
#[derive(Debug)]
pub struct Resend<'a> {
    pub error: &'a crate::gateway::ProviderError,
    /// Which send the wait is for, counted from 1.
    pub attempt: u32,
    pub delay: std::time::Duration,
    /// The model, when it has refused the same way often enough, and never
    /// answered, that waiting is not going to change it.
    pub refused: Option<&'a str>,
}

/// The most of a provider's own words one line of a wait quotes.
const CAUSE_BYTES: usize = 512;

impl Resend<'_> {
    /// What failed, in upstream's words for it (`causeName`,
    /// `vercel-labs/fx@v0.0.21 src/core/recovery/recovery.zig`) with the
    /// provider's own name in them -- or, for a model that is not going to
    /// answer, the provider's words.
    pub fn cause(&self) -> String {
        let words = match self.refused {
            Some(model) => format!("{model} refused: {}", self.error.words()),
            None => self.error.trouble_name().to_string(),
        };
        safe_one_line(&words, CAUSE_BYTES)
    }
}

/// `Gateway error \u{b7} retrying in 2s (try 3)`, the wait left out once it is
/// over (`waitingStatus` and `retryingStatus`, in the same file).
pub fn resend_line(cause: &str, wait: std::time::Duration, attempt: u32) -> String {
    let seconds = wait.as_millis().div_ceil(1_000);
    let wait = match seconds {
        0 => String::new(),
        seconds => format!(" in {seconds}s"),
    };
    format!("{cause} \u{b7} retrying{wait} (try {attempt})")
}

/// Where turn events go.
///
/// The trait exists so the agent loop can be driven by a deterministic recorder
/// in tests and by a real stream in the binary, without either knowing the other.
pub trait EventSink {
    /// Writes one event. Implementations flush whatever a consumer needs to see
    /// the event now, because a stream that arrives after the turn is useless.
    fn emit(&mut self, event: &Event) -> io::Result<()>;

    /// A request failed in a way that can pass, and the turn is about to wait
    /// before it sends it again.
    ///
    /// **A hook, not an [`Event`]**, and that is the whole of why it is a
    /// method with a body: the event set is a published wire (`xfx ask --json`
    /// writes every one of them), and a wait is not part of what the turn
    /// produced. What it reports changes nothing: the turn has decided before
    /// it calls this, and waits the same whatever this does.
    fn resending(&mut self, resend: &Resend<'_>) {
        let _ = resend;
    }

    /// The turn took these prompts the person sent into it while it ran
    /// (`crate::agent::steering`), and the model is about to be told them. A
    /// hook rather than an [`Event`] for the reason [`Self::retrying`] is: only
    /// the full-screen session can send a prompt into a running turn, and only
    /// it shows one arriving.
    fn steered(&mut self, steers: &[crate::agent::Steer]) {
        let _ = steers;
    }

    /// The turn's out has moved, as its summary row counts it
    /// ([`crate::agent::tokens::Progress`]). A hook for the same reason as the
    /// others: the full-screen session's row is the one consumer, and what
    /// the turn produced is unchanged by whether anybody counted it.
    fn output_tokens(&mut self, progress: crate::agent::tokens::Progress) {
        let _ = progress;
    }

    /// The model has begun to reason, in an answer it has written nothing of
    /// yet. A hook for the same reason as the others.
    fn reasoning(&mut self) {}

    /// The model has written the call `call_id`, or enough of a file change to
    /// say which file, and it has not begun. It may never begin: an answer
    /// that breaks off takes its calls with it. A hook for the same reason as
    /// the others, and because a consumer of the event set is told of calls
    /// that run ([`Event::ToolStart`]).
    fn tool_written(&mut self, call_id: &str, shown: &Shown) {
        let _ = (call_id, shown);
    }

    /// A sentence of xfx's about how the turn is going, beside the answer and
    /// no part of it. A hook for the reason [`Self::resending`] is.
    fn remark(&mut self, sentence: &str) {
        let _ = sentence;
    }

    /// The answer is whole and the turn goes on to another with no tool call
    /// between them, as a goal does: the next text is a paragraph of its own.
    /// A [`Event::ToolStart`] says the same by itself.
    fn answer_follows(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// The marker that closed a goal's answer (`crate::goal::closing`), as the
    /// model wrote it. It is said to xfx and not to the reader, so a sink
    /// shows nothing of it; the JSONL stream is a record and writes it.
    fn goal_marker(&mut self, text: &str) -> io::Result<()> {
        let _ = text;
        Ok(())
    }
}

/// What stands between two answers on one stream: one blank line, counting the
/// line breaks the last text ended with and those the next one starts with
/// (`pushRawAssistantText`, `src/core/cli/cli_ask.zig:4851-4869` at v0.0.21).
/// Line breaks alone go out as they are and count for the text after them.
#[derive(Debug, Clone, Default)]
struct Paragraphs {
    /// Whether anything was written.
    written: bool,
    /// The line breaks it ends with, at most two.
    breaks: usize,
    /// Whether the next text belongs to another answer.
    another: bool,
}

impl Paragraphs {
    /// The next text belongs to another answer than what was written.
    fn another(&mut self) {
        self.another = self.written;
    }

    /// Counts `text`, and says what has to be written ahead of it.
    fn before(&mut self, text: &str) -> &'static str {
        const BREAKS: [char; 2] = ['\r', '\n'];
        if text.is_empty() {
            return "";
        }
        let count = |breaks: &str| breaks.matches('\n').count();
        let content = text.trim_start_matches(BREAKS);
        let mut apart = "";
        if self.another && !content.is_empty() {
            let leading = count(&text[..text.len() - content.len()]);
            apart = &"\n\n"[(self.breaks + leading).min(2)..];
            self.another = false;
        }
        let trailing = count(&text[text.trim_end_matches(BREAKS).len()..]);
        let earlier = if content.is_empty() { self.breaks } else { 0 };
        self.breaks = (earlier + trailing).min(2);
        self.written = true;
        apart
    }
}

/// The answers of one turn as one text, a paragraph each.
#[derive(Debug, Default)]
pub(crate) struct Answers {
    text: String,
    paragraphs: Paragraphs,
}

impl Answers {
    /// Adds an answer that is whole, or the end of one: what comes after it is
    /// another.
    pub(crate) fn add(&mut self, answer: &str) {
        self.add_half(answer);
        self.paragraphs.another();
    }

    /// Adds an answer the next one goes on from.
    pub(crate) fn add_half(&mut self, answer: &str) {
        self.text.push_str(self.paragraphs.before(answer));
        self.text.push_str(answer);
    }

    pub(crate) fn take(&mut self) -> String {
        std::mem::take(self).text
    }
}

/// Emits one newline-terminated JSON object per event.
pub struct JsonlSink<W: Write> {
    writer: W,
    /// The fragments written, whose sum is the final output: what stands
    /// between two answers is a fragment too.
    paragraphs: Paragraphs,
    /// [`Self::paragraphs`] where the answer being written began, and what was
    /// written ahead of it: a restart takes both back with the answer.
    began: Paragraphs,
    apart: &'static str,
    /// Whether the stream is written to a terminal, and so carries no code
    /// point raw that a terminal hides or obeys ([`json_for_a_terminal`]).
    terminal: bool,
}

impl<W: Write> JsonlSink<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            paragraphs: Paragraphs::default(),
            began: Paragraphs::default(),
            apart: "",
            terminal: false,
        }
    }

    /// The same sink, told whether its stream is a terminal.
    ///
    /// `ask --json` on a terminal still asks on it, after the stream: on one,
    /// every line is [`json_for_a_terminal`]; anywhere else it is exactly what
    /// serde_json wrote.
    pub fn on_terminal(mut self, terminal: bool) -> Self {
        self.terminal = terminal;
        self
    }

    pub fn into_inner(self) -> W {
        self.writer
    }

    fn write(&mut self, event: &Event) -> io::Result<()> {
        let line = serde_json::to_string(event).expect("events are always serializable");
        let line = if self.terminal {
            json_for_a_terminal(&line)
        } else {
            Cow::Borrowed(line.as_str())
        };
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()
    }
}

/// Whether a terminal would obey `character`, reorder text around it, or draw
/// nothing for it: `DEL`, the C1 controls (a single `U+009B` is a `CSI` to a
/// terminal that decodes it), the line and paragraph separators, and every
/// default-ignorable code point -- the bidirectional controls among them.
fn hidden_from_a_reader(character: char) -> bool {
    matches!(
        u32::from(character),
        0x7f..=0x9f
            | 0xad
            | 0x34f
            | 0x61c
            | 0x115f..=0x1160
            | 0x17b4..=0x17b5
            | 0x180b..=0x180f
            | 0x200b..=0x200f
            | 0x2028..=0x202e
            | 0x2060..=0x206f
            | 0x3164
            | 0xfe00..=0xfe0f
            | 0xfeff
            | 0xffa0
            | 0xfff0..=0xfff8
            | 0x1bca0..=0x1bca3
            | 0x1d173..=0x1d17a
            | 0xe0000..=0xe0fff
    )
}

/// A serialized JSON line with every [`hidden_from_a_reader`] code point
/// written as its JSON escape, `\u009b` for `U+009B` (a surrogate pair past
/// the BMP).
///
/// **The same JSON**: those code points can only stand inside a string, and an
/// escape there decodes to the very character it replaces, so every reader
/// parses the line it would have parsed. serde_json already escapes C0; this
/// is the rest of what a terminal would act on or hide, which serde_json
/// writes as raw UTF-8 -- and on a terminal the stream comes before the
/// approval question, so none of it may be left in force there. Nothing in
/// the set is part of JSON's own syntax or of an escape serde_json wrote, so
/// nothing it wrote is rewritten.
fn json_for_a_terminal(line: &str) -> Cow<'_, str> {
    if !line.chars().any(hidden_from_a_reader) {
        return Cow::Borrowed(line);
    }
    let mut safe = String::with_capacity(line.len() + 16);
    for character in line.chars() {
        if hidden_from_a_reader(character) {
            let mut units = [0u16; 2];
            for unit in character.encode_utf16(&mut units) {
                safe.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            safe.push(character);
        }
    }
    Cow::Owned(safe)
}

impl<W: Write> EventSink for JsonlSink<W> {
    fn emit(&mut self, event: &Event) -> io::Result<()> {
        match event {
            Event::AssistantDelta { text } => {
                let apart = self.paragraphs.before(text);
                if !apart.is_empty() {
                    self.apart = apart;
                    self.write(&Event::AssistantDelta { text: apart.into() })?;
                }
            }
            Event::AssistantRestarted { discarded } => {
                let discarded = format!("{}{discarded}", std::mem::take(&mut self.apart));
                self.paragraphs = self.began.clone();
                return self.write(&Event::AssistantRestarted { discarded });
            }
            Event::ToolStart { .. } => self.answer_follows()?,
            _ => {}
        }
        self.write(event)
    }

    fn answer_follows(&mut self) -> io::Result<()> {
        self.paragraphs.another();
        self.began = self.paragraphs.clone();
        self.apart = "";
        Ok(())
    }

    fn goal_marker(&mut self, text: &str) -> io::Result<()> {
        self.emit(&Event::AssistantDelta {
            text: text.to_string(),
        })
    }
}

/// Streams assistant text for a human reader and drops the machine-only events.
///
/// Two writers, not one. Assistant text is the command's answer and belongs on
/// stdout; a failure is a diagnostic and belongs on stderr, so a shell pipeline
/// that captures the answer never captures an error message as part of it.
pub struct TextSink<W: Write, D: Write> {
    writer: W,
    diagnostics: D,
    /// What was written to [`Self::writer`] and how it ended. A streamed answer
    /// rarely ends in a newline, and a shell prompt landing mid-sentence looks
    /// like truncated output.
    paragraphs: Paragraphs,
    /// Whether tool activity is announced on the diagnostic stream.
    tool_notices: bool,
    /// Whether the answer is written to a terminal, and so reaches it inert
    /// ([`inert_answer`]) rather than byte for byte.
    terminal: bool,
}

/// An answer as a terminal may receive it: every control character blanked to
/// a space but the three a reader's text is made of -- the line break, the
/// carriage return of a `CRLF`, and the tab of an indented code block.
///
/// **Why the answer at all.** On the line surfaces (`xfx ask` on a terminal,
/// the interactive shell) the answer and the approval question share one
/// terminal, and the answer is written first. A control sequence in it is not
/// text but state, and it is still in force when the question is printed: a
/// conceal (`SGR 8`) or a black-on-black colour hides the question, a scroll
/// region pins it out of view, and the person answers a question they cannot
/// see under one the model drew above it. Spelling the question's own bytes
/// cannot reach state set before it was written.
///
/// The TUI channel's rule (`crate::tui::bridge`'s `inert`: the whole control
/// class becomes a space, `\n` and `\r` survive), with the tab kept too: a tab
/// moves the cursor across cells without drawing on them, so it can neither
/// hide nor forge anything, and blanking it would flatten every indented code
/// block an answer carries. A space rather than a deletion, so the reader is
/// shown where a control was; the C1 range is in the class, so the one-scalar
/// `CSI` goes with `ESC`.
fn inert_answer(text: &str) -> Cow<'_, str> {
    let obeyed =
        |character: char| character.is_control() && !matches!(character, '\n' | '\r' | '\t');
    if !text.chars().any(obeyed) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .map(|character| if obeyed(character) { ' ' } else { character })
            .collect(),
    )
}

/// How much of a failed tool's report is echoed beside its notice.
///
/// The whole report goes to the model, which is where it is useful. A watching
/// human needs the first line and a bound, so that a tool refusing to read a
/// 200 KiB file does not repaint the terminal to say so.
const MAX_TOOL_NOTICE_DETAIL: usize = 120;

/// How much of an amendment is echoed beside its label.
///
/// Larger than a tool's detail, because this one is a **sentence a person wrote
/// on purpose** and the point of showing it is that they can check it; and
/// still bounded, because the draft that produced it is capped at four
/// kibibytes (`crate::tui::approval_amendment::MAX_FEEDBACK_BYTES`) and a
/// terminal is not the place to reprint the whole of one.
const MAX_AMENDMENT_NOTICE: usize = 240;

impl<W: Write, D: Write> TextSink<W, D> {
    pub fn new(writer: W, diagnostics: D) -> Self {
        Self {
            writer,
            diagnostics,
            paragraphs: Paragraphs::default(),
            tool_notices: false,
            terminal: false,
        }
    }

    /// The same sink, told whether its answer stream is a terminal.
    ///
    /// On one, the answer arrives inert ([`inert_answer`]); anywhere else --
    /// a pipe, a file -- it is a program's input and arrives exactly as the
    /// model wrote it. Off by default, so a sink that was not told writes
    /// bytes, which is what every in-memory writer wants.
    pub fn on_terminal(mut self, terminal: bool) -> Self {
        self.terminal = terminal;
        self
    }

    /// The same sink, announcing each tool call as it starts and finishes.
    ///
    /// Off by default, because the output of `xfx ask` is its answer and
    /// nothing else. On in the interactive shell, where the alternative is a
    /// terminal that sits silent for a minute while the model reads files, and
    /// a user who cannot tell "working" from "hung".
    pub fn with_tool_notices(mut self) -> Self {
        self.tool_notices = true;
        self
    }

    pub fn into_inner(self) -> (W, D) {
        (self.writer, self.diagnostics)
    }

    /// Terminates the assistant line, once, if it needs it.
    fn end_line(&mut self) -> io::Result<()> {
        if !self.paragraphs.written || self.paragraphs.breaks > 0 {
            return Ok(());
        }
        self.paragraphs.breaks = 1;
        self.writer.write_all(b"\n")?;
        self.writer.flush()
    }

    /// Writes one `[tool] ...` line on the diagnostic stream.
    fn notice(&mut self, line: &str) -> io::Result<()> {
        self.end_line()?;
        self.diagnostics.write_all(line.as_bytes())?;
        self.diagnostics.write_all(b"\n")?;
        self.diagnostics.flush()
    }
}

/// `text` as one bounded line that is safe to print on a terminal.
///
/// The one place xfx quotes something it did not write. Two rules, and both are
/// about a terminal rather than about tidiness:
///
/// - **Every control character becomes a space.** A newline could forge a second
///   line of xfx's own output; an `ESC` could paint the screen, retitle the
///   window, or move the cursor. Text that arrived from a file, a command, a
///   model, or a keyboard has no business doing any of that, so the whole class
///   goes rather than a list of the sequences someone thought of.
/// - **The result is clipped to `max_bytes`**, on a character boundary, with an
///   ellipsis when anything was dropped. The full text is for whoever needs it
///   in full -- usually the model -- and never for the scrollback.
///
/// The ellipsis is appended after the bound, so a clipped result is at most
/// `max_bytes + 3` bytes.
pub fn safe_one_line(text: &str, max_bytes: usize) -> String {
    let flattened = one_line(text);
    let trimmed = flattened.trim();
    let mut out = String::new();
    for character in trimmed.chars() {
        if out.len() + character.len_utf8() > max_bytes {
            out.push('…');
            break;
        }
        out.push(character);
    }
    out
}

impl<W: Write, D: Write> EventSink for TextSink<W, D> {
    fn emit(&mut self, event: &Event) -> io::Result<()> {
        match event {
            Event::AssistantDelta { text } => {
                if text.is_empty() {
                    return Ok(());
                }
                let apart = self.paragraphs.before(text);
                self.writer.write_all(apart.as_bytes())?;
                if self.terminal {
                    self.writer.write_all(inert_answer(text).as_bytes())?;
                } else {
                    self.writer.write_all(text.as_bytes())?;
                }
                self.writer.flush()
            }
            // **The user's own sentence, read back to them.** Not behind
            // `tool_notices`: that flag exists to quieten the *tool* traffic a
            // watcher may not want, and this is neither the tool's report nor
            // xfx's -- it is what the person at the keyboard said, echoed once,
            // where they can check that what they typed is what was sent. It
            // cannot arise without an interactive approval channel, so a
            // pipeline never sees one.
            //
            // On the diagnostic stream, because the answer is
            // [`Self::writer`]'s alone; bounded and flattened by
            // [`safe_one_line`], because a newline here would forge a second
            // line of xfx's own output and an `ESC` would repaint the screen.
            // The **record** is untouched: what the journal and the model got
            // is the sentence, and this is a display of it.
            Event::ToolFeedback { text, .. } => self.notice(&format!(
                "[you] {}",
                safe_one_line(text, MAX_AMENDMENT_NOTICE)
            )),
            // In the answer's own stream, where the half answer already is:
            // whoever captured it reads where the whole one begins (upstream's
            // raw output, `cli_ask.zig` at v0.0.21).
            Event::AssistantRestarted { .. } => {
                self.end_line()?;
                self.paragraphs.another = false;
                self.paragraphs.breaks = 2;
                writeln!(self.writer, "\n{RESTARTED}\n")
            }
            // The final output is the concatenation of the deltas already
            // written, so repeating it would duplicate the answer. Upstream
            // likewise emits only a closing newline
            // (`vercel-labs/fx@580a0c5d src/core/agent/runtime/orchestrator.zig:4654`).
            Event::Final {
                finish_reason: None,
                ..
            } => self.end_line(),
            // On the diagnostic stream: whoever captures the answer captures
            // the answer alone.
            Event::Final { .. } => self.notice(CUT_SHORT),
            Event::ToolStart { tool, .. } => {
                self.answer_follows()?;
                if !self.tool_notices {
                    return Ok(());
                }
                self.notice(&format!("[tool] {tool} running"))
            }
            Event::ToolResult {
                tool, ok, detail, ..
            } => {
                if !self.tool_notices {
                    return Ok(());
                }
                if *ok {
                    self.notice(&format!("[tool] {tool} ok"))
                } else {
                    self.notice(&format!(
                        "[tool] {tool} refused: {}",
                        safe_one_line(detail, MAX_TOOL_NOTICE_DETAIL)
                    ))
                }
            }
            // **Flattened, on any stream.** A failure quotes what it failed
            // on, and that is often the model's -- a tool name it invented, a
            // call id it reused -- or a server's. Raw, a conceal or a scroll
            // region in it would outlive the turn and be in force when the
            // next one asks a question; a line break would forge a line of
            // xfx's own. xfx's own sentences carry no control, so blanking the
            // class ([`one_line`]) changes nothing a person was meant to read.
            Event::Error { message } => {
                self.end_line()?;
                self.diagnostics.write_all(one_line(message).as_bytes())?;
                self.diagnostics.write_all(b"\n")?;
                self.diagnostics.flush()
            }
        }
    }

    fn answer_follows(&mut self) -> io::Result<()> {
        self.paragraphs.another();
        Ok(())
    }

    fn resending(&mut self, resend: &Resend<'_>) {
        self.remark(&resend_line(&resend.cause(), resend.delay, resend.attempt));
    }

    fn remark(&mut self, sentence: &str) {
        // Nothing waits on it: a diagnostic stream that has gone costs a line.
        let _ = self.notice(&format!("[notice] {sentence}"));
    }
}

/// Records events in order. Deterministic tests assert against this instead of
/// parsing bytes.
#[derive(Debug, Default)]
pub struct RecordingSink {
    events: Vec<Event>,
}

impl RecordingSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }
}

impl EventSink for RecordingSink {
    fn emit(&mut self, event: &Event) -> io::Result<()> {
        self.events.push(event.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jsonl(events: &[Event]) -> String {
        let mut sink = JsonlSink::new(Vec::new());
        for event in events {
            sink.emit(event).unwrap();
        }
        String::from_utf8(sink.into_inner()).unwrap()
    }

    #[test]
    fn missing_credentials_produce_the_missing_label_and_help() {
        let auth = AuthSnapshot::from_credential(None);
        assert_eq!(auth.source, MISSING_AUTH_LABEL);
        assert!(!auth.refreshable);
        assert_eq!(auth.help.as_deref(), Some(MISSING_AUTH_HELP));
    }

    #[test]
    fn the_missing_auth_help_names_only_supported_credentials() {
        assert!(MISSING_AUTH_HELP.contains("VERCEL_OIDC_TOKEN"));
        assert!(MISSING_AUTH_HELP.contains("AI_GATEWAY_API_KEY"));
        for deferred in ["login", "setup", "logout", "models", "provider"] {
            assert!(
                !MISSING_AUTH_HELP.contains(deferred),
                "help must not point at the deferred `{deferred}` command"
            );
        }
    }

    /// A configuration for an empty temporary workspace with no environment.
    fn empty_config() -> (tempfile::TempDir, RuntimeConfig) {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let config = RuntimeConfig::load_with(
            &crate::config::Environment::new(None, std::collections::BTreeMap::new()),
            workspace.path(),
        )
        .expect("load config");
        (workspace, config)
    }

    #[test]
    fn doctor_counts_are_derived_from_the_checks() {
        let (_workspace, config) = empty_config();
        let snapshot = DoctorSnapshot::new(
            &config,
            vec![
                DoctorCheck::new("a", CheckStatus::Ok, "fine"),
                DoctorCheck::new("b", CheckStatus::Warn, "hmm"),
                DoctorCheck::new("c", CheckStatus::Warn, "hmm"),
                DoctorCheck::new("d", CheckStatus::Fail, "no"),
            ],
        );
        assert_eq!(snapshot.ok_count, 1);
        assert_eq!(snapshot.warn_count, 2);
        assert_eq!(snapshot.fail_count, 1);
        assert_eq!(snapshot.checks.len(), 4);
        assert!(
            snapshot
                .render_text()
                .starts_with("[doctor] ok=1 warn=2 fail=1\n"),
            "{}",
            snapshot.render_text()
        );
    }

    #[test]
    fn a_status_snapshot_without_credentials_reports_missing_and_no_secret_field() {
        let (_workspace, config) = empty_config();
        let snapshot = StatusSnapshot::new(&config, crate::build_info(), SessionFacts::default());
        assert_eq!(snapshot.auth, MISSING_AUTH_LABEL);
        assert!(!snapshot.auth_refreshable);
        assert_eq!(snapshot.auth_help.as_deref(), Some(MISSING_AUTH_HELP));
        assert_eq!(snapshot.sandbox, SANDBOX_LABEL);
        assert_eq!(snapshot.kind, "status");
    }

    #[test]
    fn status_reports_the_session_facts_it_was_given_rather_than_a_fixed_zero() {
        let (_workspace, config) = empty_config();
        let snapshot = StatusSnapshot::new(
            &config,
            crate::build_info(),
            SessionFacts {
                history_turns: 4,
                permission_grants: 2,
            },
        );
        assert_eq!(snapshot.history_turns, 4);
        assert_eq!(snapshot.session_permission_grants, 2);
        assert!(snapshot
            .render_text()
            .contains("[status] history_turns=4\n"));
        assert!(snapshot
            .render_text()
            .contains("[status] session_permission_grants=2\n"));
    }

    /// A gateway configuration with a key, so `Auth` names its variable.
    fn keyed_config() -> (tempfile::TempDir, RuntimeConfig) {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let config = RuntimeConfig::load_with(
            &crate::config::Environment::new(
                None,
                std::collections::BTreeMap::from([(
                    "AI_GATEWAY_API_KEY".to_string(),
                    "fake-key-not-real".to_string(),
                )]),
            ),
            workspace.path(),
        )
        .expect("load config");
        (workspace, config)
    }

    /// `snapshot`'s panel rows with `settings_error`, as `label=value` text.
    fn panel(snapshot: &StatusSnapshot, settings_error: Option<&str>) -> Vec<String> {
        snapshot
            .panel_rows(settings_error)
            .into_iter()
            .map(|(label, value)| format!("{label}={value}"))
            .collect()
    }

    #[test]
    fn the_status_panel_rows_are_upstreams_in_its_order_with_xfxs_two_and_no_updates() {
        // `cap/panels/new/fx-p5-panels-status-40x120-open`: Session, Model,
        // Auth, Permissions, Workspace, Turns, Session grants, Step limit,
        // Ultrafast, Updates, Build -- with xfx's Sandbox after Permissions,
        // its Instructions after Session grants, and no Updates
        // (`docs/parity.md`, `/status`).
        let (_workspace, config) = keyed_config();
        let mut snapshot = StatusSnapshot::new(
            &config,
            crate::build_info(),
            SessionFacts {
                history_turns: 2,
                permission_grants: 1,
            },
        );
        snapshot.model = "fake/model-a".to_string();
        snapshot.workspace = "/w/work".to_string();
        snapshot.agent_step_limit = 0;
        snapshot.instruction_tokens = 640;
        snapshot.build_channel = "stable".to_string();
        snapshot.build_revision = Some("481104fdbc24".to_string());
        snapshot.session = Some(ShellSession::Open {
            id: "1730000000000-0123456789abcdef".to_string(),
            saved: false,
        });
        assert_eq!(
            panel(&snapshot, None),
            [
                "Session=1730000000000-0123456789abcdef \u{b7} not saved yet",
                "Model=fake/model-a",
                "Auth=AI_GATEWAY_API_KEY",
                "Permissions=auto",
                "Sandbox=none",
                "Workspace=/w/work",
                "Turns=2",
                "Session grants=1",
                "Instructions=~640 tokens",
                "Step limit=unlimited",
                "Ultrafast=not requested",
                "Build=stable \u{b7} 481104fdbc24",
            ]
        );

        snapshot.session = Some(ShellSession::Open {
            id: "s1".to_string(),
            saved: true,
        });
        assert_eq!(panel(&snapshot, None)[0], "Session=s1 \u{b7} saved");
        snapshot.session = Some(ShellSession::Unavailable);
        assert_eq!(
            panel(&snapshot, None)[0],
            "Session=none \u{b7} this shell can't save sessions"
        );
        // No shell, no row: `xfx status` runs in no session.
        snapshot.session = None;
        assert_eq!(panel(&snapshot, None)[0], "Model=fake/model-a");
    }

    #[test]
    fn the_status_panel_says_full_access_a_step_limit_ultrafast_and_a_bare_channel() {
        let (_workspace, config) = keyed_config();
        let mut snapshot =
            StatusSnapshot::new(&config, crate::build_info(), SessionFacts::default());
        snapshot.permission_mode = crate::config::PermissionMode::Yolo.label().to_string();
        snapshot.agent_step_limit = 40;
        snapshot.ultrafast_requested = true;
        snapshot.build_channel = "debug".to_string();
        snapshot.build_revision = None;
        let rows = panel(&snapshot, None);
        for row in [
            "Permissions=full access",
            "Step limit=40",
            "Ultrafast=requested",
            "Build=debug",
        ] {
            assert!(rows.contains(&row.to_string()), "{row}: {rows:?}");
        }
    }

    #[test]
    fn the_status_panel_names_a_provider_that_is_not_the_gateway_and_its_endpoint() {
        // `:741-753@481104fd`: Provider, then Endpoint, after Model -- for the
        // llmux daemon, and for a selection xfx could not read, which has no
        // endpoint and whose `Auth help` quotes the value.
        let (_workspace, mut config) = keyed_config();
        config.provider = ProviderId::Llmux;
        config.llmux_url = Some("http://127.0.0.1:3456".to_string());
        config.model = "fake/model-a".to_string();
        let snapshot = StatusSnapshot::new(&config, crate::build_info(), SessionFacts::default());
        let rows = panel(&snapshot, None);
        assert_eq!(
            rows[..4],
            [
                "Model=fake/model-a".to_string(),
                "Provider=llmux".to_string(),
                "Endpoint=http://127.0.0.1:3456".to_string(),
                format!("Auth={LLMUX_AUTH_LABEL}"),
            ],
            "{rows:?}"
        );
        assert!(!rows.iter().any(|row| row.starts_with("Connected=")));

        config.provider_rejected = Some(ProviderRejection {
            key: "provider",
            value: "codexx".to_string(),
        });
        let snapshot = StatusSnapshot::new(&config, crate::build_info(), SessionFacts::default());
        let rows = panel(&snapshot, None);
        assert_eq!(rows[1], "Provider=rejected", "{rows:?}");
        assert_eq!(rows[2], format!("Auth={MISSING_AUTH_LABEL}"), "{rows:?}");
        assert!(
            rows[3].starts_with("Auth help=") && rows[3].contains("codexx"),
            "{rows:?}"
        );
    }

    #[test]
    fn a_key_pasted_into_provider_is_said_by_its_length_and_never_printed() {
        // Review P-status-b item 2: a credential-shaped `provider` reaches no
        // renderer -- `status` text and JSON, `doctor`, the `/status` panel's
        // Auth help, a refused turn's sentence -- through real loading.
        const PASTED: &str = "sk-fake-0123456789ABCDEFabcdef0123456789";
        let home = tempfile::tempdir().expect("a home");
        let workspace = tempfile::tempdir().expect("a workspace");
        let profile = home.path().join(".xfx");
        std::fs::create_dir_all(&profile).expect("a profile");
        std::fs::write(
            profile.join("settings.json"),
            format!("{{\"provider\":\"{PASTED}\"}}"),
        )
        .expect("settings");
        let config = RuntimeConfig::load_with(
            &crate::config::Environment::new(
                Some(home.path().to_path_buf()),
                std::collections::BTreeMap::new(),
            ),
            workspace.path(),
        )
        .expect("load config");
        assert_eq!(
            config.provider_rejected.as_ref().map(|r| r.value.as_str()),
            Some(PASTED),
            "the loader no longer keeps the value this test is about"
        );
        let status = StatusSnapshot::new(&config, crate::build_info(), SessionFacts::default());
        let doctor = DoctorSnapshot::new(&config, Vec::new());
        let help = rejected_provider_help(config.provider_rejected.as_ref().expect("rejected"));
        let panel = panel(&status, None).join("\n");
        let refused = crate::provider::Bundle::select(&config, &crate::gateway::CancelToken::new())
            .err()
            .expect("a rejected provider runs no turn");
        for (what, text) in [
            ("status text", status.render_text()),
            ("status json", status.render_json()),
            ("doctor text", doctor.render_text()),
            ("doctor json", doctor.render_json()),
            ("help", help.clone()),
            ("panel", panel.clone()),
            ("refused turn", refused),
        ] {
            assert!(!text.contains(PASTED), "{what} printed the value: {text}");
            assert!(
                !text.contains("0123456789"),
                "{what} printed part of it: {text}"
            );
        }
        assert!(
            status
                .render_text()
                .contains("[status] provider_rejected=<40 characters, not shown>\n"),
            "{}",
            status.render_text()
        );
        assert!(
            help.contains("is a value of 40 characters that is not a provider name (not shown)"),
            "{help}"
        );
        assert!(panel.contains("Provider=rejected"), "{panel}");
    }

    #[test]
    fn a_misspelt_provider_name_is_still_quoted_as_written() {
        let rejection = |value: &str| ProviderRejection {
            key: "provider",
            value: value.to_string(),
        };
        for name in ["anthropc", "codexx", "llmux2", "open-ai", "a.b_c"] {
            assert!(
                rejected_provider_help(&rejection(name)).contains(&format!("is `{name}`")),
                "{name}"
            );
            assert_eq!(shown_provider_value(name), name);
        }
        for pasted in [
            "Gateway",
            "0abc",
            "seventeen-letters",
            "two words",
            "sk_live_51H",
            "gw\u{1b}[2J",
        ] {
            assert!(
                !rejected_provider_help(&rejection(pasted)).contains(pasted),
                "{pasted:?}"
            );
            assert!(!shown_provider_value(pasted).contains(pasted), "{pasted:?}");
        }
        assert!(rejected_provider_help(&rejection("")).contains("a value that is not a string"));
    }

    #[test]
    fn the_status_panel_shows_settings_it_could_not_read_where_the_credential_was() {
        // `:754-764@481104fd`: `Settings  couldn't be read: <error>` in place
        // of Auth and Auth help, everything else as before.
        let (_workspace, config) = empty_config();
        let snapshot = StatusSnapshot::new(&config, crate::build_info(), SessionFacts::default());
        let without = panel(&snapshot, None);
        assert!(without.contains(&format!("Auth={MISSING_AUTH_LABEL}")));
        assert!(without.contains(&format!("Auth help={MISSING_AUTH_HELP}")));
        let with = panel(&snapshot, Some("InvalidSettingsFormat"));
        assert_eq!(with[1], "Settings=couldn't be read: InvalidSettingsFormat");
        assert!(!with.iter().any(|row| row.starts_with("Auth")), "{with:?}");
        assert_eq!(with.len(), without.len() - 1, "{with:?}");
    }

    #[test]
    fn the_panels_session_and_ultrafast_change_nothing_the_status_command_prints() {
        // An id no other field can hold. `workspace` is a temporary directory
        // (`.tmp` and six random letters and digits) and `build_revision` is
        // hex; the dashes are in neither. The id was `s1`, which the random
        // part spelled about once in 770 runs (PR #66's CI, 2026-11-06).
        const ID: &str = "session-id-under-test-7f3a";
        let (_workspace, config) = keyed_config();
        let plain = StatusSnapshot::new(&config, crate::build_info(), SessionFacts::default());
        let mut shown = plain.clone();
        shown.session = Some(ShellSession::Open {
            id: ID.to_string(),
            saved: true,
        });
        shown.ultrafast_requested = !plain.ultrafast_requested;
        assert_eq!(shown.render_text(), plain.render_text());
        assert_eq!(shown.render_json(), plain.render_json());
        let json = shown.render_json();
        assert!(!json.contains(ID), "{json}");
        let fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&json).expect("one JSON object");
        assert!(
            !fields
                .keys()
                .any(|key| key == "session" || key.contains("ultrafast")),
            "{json}"
        );
    }

    // -- sessions ----------------------------------------------------------

    fn turn(user: &str, steps: Vec<crate::session::TurnStep>) -> crate::session::HistoryTurn {
        crate::session::HistoryTurn {
            user: user.to_string(),
            images: Vec::new(),
            goal: false,
            steps,
            outcome: Some(crate::session::TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 1,
            }),
            timing: crate::session::TurnTiming::default(),
            seqs: crate::session::TurnSeqs::default(),
        }
    }

    fn state(turns: Vec<crate::session::HistoryTurn>) -> crate::session::DurableState {
        crate::session::DurableState {
            id: "s1".to_string(),
            created_at_ms: 10,
            updated_at_ms: 20,
            origin_workspace_root: "/w".to_string(),
            workspace_root: "/w".to_string(),
            model: "m".to_string(),
            provider: None,
            permission_mode: crate::config::PermissionMode::Auto,
            last_event_seq: 1,
            total_input_tokens: 3,
            total_output_tokens: 4,
            grants: Vec::new(),
            context_sources: vec!["/w/AGENTS.md".to_string()],
            turns,
            in_log: 0,
            renamed: None,
            goal: None,
            turn_settings: None,
            checkpoint: None,
            context_used: None,
            calibration: None,
        }
    }

    fn detail_of(state: crate::session::DurableState) -> SessionDetail {
        SessionDetail {
            summary: crate::session::SessionSummary {
                id: state.id.clone(),
                created_at_ms: state.created_at_ms,
                updated_at_ms: state.updated_at_ms,
                workspace_root: state.workspace_root.clone(),
                origin_workspace_root: state.origin_workspace_root.clone(),
                history_turns: state.turns.len() as u64,
                title: state.title(),
            },
            manifest: crate::session::SessionManifest {
                schema_version: crate::session::MANIFEST_SCHEMA_VERSION,
                storage_format: crate::session::STORAGE_FORMAT.to_string(),
                id: state.id.clone(),
                log_generation: "a".repeat(32),
                created_at_ms: state.created_at_ms,
                updated_at_ms: state.updated_at_ms,
                origin_workspace_root: state.origin_workspace_root.clone(),
                workspace_root: state.workspace_root.clone(),
                model: state.model.clone(),
                permission_mode: state.permission_mode.label().to_string(),
                title: state.title(),
                history_turns: state.turns.len() as u64,
                permission_grants: 0,
                total_input_tokens: state.total_input_tokens,
                total_output_tokens: state.total_output_tokens,
                last_event_seq: state.last_event_seq,
                event_log_bytes: 1,
                event_log_sha256: "0".repeat(64),
            },
            state,
        }
    }

    #[test]
    fn a_session_detail_clips_a_long_recorded_text_and_says_that_it_did() {
        let long = "x".repeat(MAX_DETAIL_TEXT_BYTES * 2);
        let snapshot = SessionDetailSnapshot::new(&detail_of(state(vec![turn(
            &long,
            vec![crate::session::TurnStep::ToolResult {
                ending: None,
                lines: None,
                change: None,
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                ok: true,
                output: long.clone(),
                images: Vec::new(),
            }],
        )])));
        assert!(snapshot.turns[0].user.ends_with("bytes]"), "the user text");
        assert!(
            snapshot.turns[0].user.len() < long.len(),
            "a recorded prompt is bounded"
        );
        let json = snapshot.render_json();
        assert_eq!(json.matches('\n').count(), 1, "one document");
        assert!(json.contains("clipped at"), "{json}");
    }

    #[test]
    fn a_session_detail_shows_the_most_recent_turns_and_reports_the_ones_it_dropped() {
        let turns: Vec<crate::session::HistoryTurn> = (0..MAX_DETAIL_TURNS + 5)
            .map(|index| turn(&format!("turn {index}"), Vec::new()))
            .collect();
        let snapshot = SessionDetailSnapshot::new(&detail_of(state(turns)));
        assert_eq!(snapshot.history_turns as usize, MAX_DETAIL_TURNS + 5);
        assert_eq!(snapshot.turns.len(), MAX_DETAIL_TURNS);
        assert!(snapshot.truncated);
        assert_eq!(snapshot.turns[0].user, "turn 5", "the newest are kept");
        assert!(snapshot
            .render_text()
            .contains("[session] truncated=true\n"));
    }

    #[test]
    fn a_recorded_newline_cannot_break_the_one_fact_per_line_contract() {
        let snapshot =
            SessionDetailSnapshot::new(&detail_of(state(vec![turn("first\nsecond", Vec::new())])));
        let text = snapshot.render_text();
        assert!(
            text.contains("[turn] index=0 role=user text=first second\n"),
            "{text}"
        );
        // The real property: every line is a labelled fact, so a recorded
        // newline cannot produce a line a parser would not recognize.
        for line in text.lines() {
            assert!(
                line.starts_with("[session] ") || line.starts_with("[turn] "),
                "unlabelled line {line:?} in {text}"
            );
        }
    }

    #[test]
    fn a_listing_renders_the_same_facts_as_text_and_as_one_document() {
        let list = SessionList {
            scope: "workspace",
            sessions: vec![crate::session::SessionSummary {
                id: "s1".to_string(),
                created_at_ms: 10,
                updated_at_ms: 20,
                workspace_root: "/w".to_string(),
                origin_workspace_root: "/w".to_string(),
                history_turns: 2,
                title: Some("a question".to_string()),
            }],
            has_more: true,
            truncated: false,
            skipped_invalid: 1,
        };
        let snapshot = SessionsSnapshot::new(&list);
        let text = snapshot.render_text();
        assert!(
            text.starts_with(
                "[sessions] scope=workspace count=1 has_more=true truncated=false skipped_invalid=1\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "[session] id=s1 updated_at_ms=20 turns=2 workspace=/w title=a question\n"
            ),
            "{text}"
        );
        let json = snapshot.render_json();
        assert_eq!(json.matches('\n').count(), 1);
        let parsed: serde_json::Value = serde_json::from_str(json.trim_end()).unwrap();
        assert_eq!(parsed["kind"], "sessions");
        assert_eq!(parsed["skipped_invalid"], 1);
        assert_eq!(parsed["sessions"][0]["title"], "a question");
    }

    #[test]
    fn an_untitled_session_omits_the_field_rather_than_inventing_one() {
        let list = SessionList {
            scope: "all",
            sessions: vec![crate::session::SessionSummary {
                id: "s1".to_string(),
                created_at_ms: 10,
                updated_at_ms: 20,
                workspace_root: "/w".to_string(),
                origin_workspace_root: "/w".to_string(),
                history_turns: 0,
                title: None,
            }],
            has_more: false,
            truncated: false,
            skipped_invalid: 0,
        };
        let json = SessionsSnapshot::new(&list).render_json();
        assert!(!json.contains("title"), "{json}");
    }

    #[test]
    fn clipping_never_splits_a_character() {
        let text = "한".repeat(MAX_DETAIL_TEXT_BYTES);
        let clipped = clip_text(&text);
        assert!(clipped.starts_with('한'));
        assert!(clipped.ends_with("bytes]"));
        assert_eq!(clip_text("short"), "short");
    }

    #[test]
    fn an_amendment_row_is_bounded_and_flattened_like_every_other_recorded_text() {
        // The approval channel is a public trait, so a sentence reaching this
        // renderer is only as bounded as whoever implemented it. It goes
        // through the same two functions every other recorded text does: one
        // row, on one line, of bounded length -- and the record itself is not
        // rewritten to achieve either.
        let row = SessionStepRow::Feedback {
            call_id: clip_text(&one_line("c1")),
            text: clip_text(&"x".repeat(MAX_DETAIL_TEXT_BYTES * 3)),
        };
        let SessionStepRow::Feedback { text, .. } = &row else {
            panic!("built a feedback row");
        };
        assert!(text.ends_with("bytes]"), "an unbounded sentence: {text}");
        assert!(text.len() < MAX_DETAIL_TEXT_BYTES + 64);
        assert_eq!(one_line("stop\n[turn] index=0").matches('\n').count(), 0);
    }

    #[test]
    fn an_absent_build_revision_is_omitted_rather_than_rendered_empty() {
        let (_workspace, config) = empty_config();
        let mut snapshot =
            StatusSnapshot::new(&config, crate::build_info(), SessionFacts::default());
        snapshot.build_revision = None;
        assert!(!snapshot.render_json().contains("build_revision"));
        assert!(!snapshot.render_text().contains("build_revision"));

        snapshot.build_revision = Some("0123456789ab".to_string());
        assert!(snapshot
            .render_json()
            .contains("\"build_revision\":\"0123456789ab\""));
        assert!(snapshot
            .render_text()
            .contains("[status] build_revision=0123456789ab\n"));
    }

    #[test]
    fn the_version_line_comes_before_the_build_facts_it_is_made_of() {
        let (_workspace, config) = empty_config();
        let build = crate::BuildInfo {
            channel: "preview",
            id: Some("2026-11-10-0019-ec40c7ad2e50"),
        };
        let snapshot = StatusSnapshot::new(&config, build, SessionFacts::default());
        let version = format!("{} (preview 2026-11-10-0019-ec40c7ad2e50)", crate::VERSION);
        assert!(snapshot.render_text().contains(&format!(
            "[status] version={version}\n[status] build_channel=preview\n[status] build_revision=ec40c7ad2e50\n"
        )));
        assert!(snapshot.render_json().contains(&format!(
            "\"version\":\"{version}\",\"build_channel\":\"preview\",\"build_revision\":\"ec40c7ad2e50\""
        )));

        let unnamed = StatusSnapshot::new(
            &config,
            crate::BuildInfo {
                channel: "debug",
                id: None,
            },
            SessionFacts::default(),
        );
        assert!(unnamed.render_text().contains(&format!(
            "[status] version={} (debug)\n[status] build_channel=debug\n[status] auth=",
            crate::VERSION
        )));
    }

    #[test]
    fn a_json_document_is_exactly_one_terminated_line() {
        #[derive(Serialize)]
        struct Sample {
            value: &'static str,
        }
        let rendered = render_json_document(&Sample {
            value: "with \"quotes\" and a \n newline",
        });
        assert!(rendered.ends_with('\n'));
        assert_eq!(rendered.matches('\n').count(), 1);
        serde_json::from_str::<serde_json::Value>(rendered.trim_end()).unwrap();
    }

    #[test]
    fn jsonl_emits_one_tagged_object_per_event() {
        let rendered = jsonl(&[
            Event::AssistantDelta {
                text: "hi".to_string(),
            },
            Event::ToolStart {
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                shown: crate::tools::read::READ_FILE.shown(&serde_json::json!({})),
            },
            Event::ToolResult {
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                ok: true,
                detail: "12 lines".to_string(),
                outcome: Outcome::Finished,
                changes: None,
                end: Default::default(),
            },
            Event::Final {
                output: "hi".to_string(),
                finish_reason: None,
            },
        ]);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 4);
        let kinds: Vec<String> = lines
            .iter()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(
            kinds,
            ["assistant_delta", "tool_start", "tool_result", "final"]
        );
        assert!(
            jsonl(&[Event::ToolFeedback {
                call_id: "c1".to_string(),
                text: "said".to_string(),
            }])
            .contains("\"kind\":\"tool_feedback\""),
            "the amendment is not part of the closed event set"
        );
        assert!(rendered.ends_with('\n'));
    }

    #[test]
    fn jsonl_escapes_a_newline_inside_an_event_rather_than_splitting_it() {
        let rendered = jsonl(&[Event::AssistantDelta {
            text: "one\ntwo".to_string(),
        }]);
        assert_eq!(rendered.lines().count(), 1, "got {rendered:?}");
    }

    fn text_sink_output(events: &[Event]) -> (String, String) {
        let mut sink = TextSink::new(Vec::new(), Vec::new());
        for event in events {
            sink.emit(event).unwrap();
        }
        let (stdout, stderr) = sink.into_inner();
        (
            String::from_utf8(stdout).unwrap(),
            String::from_utf8(stderr).unwrap(),
        )
    }

    #[test]
    fn a_json_stream_on_a_terminal_spells_what_a_terminal_would_hide_as_the_same_json() {
        // DEL, the C1 CSI, a right-to-left override, a soft hyphen, a variation
        // selector and a tag past the BMP -- all raw UTF-8 from serde_json --
        // beside the C0 it already escapes and a payload backslash.
        let text = "a\u{7f}\u{9b}8m\u{202e}b\u{ad}\u{fe0f}\u{e0041}\u{1b}\\u0041 \u{d55c}";
        let delta = Event::AssistantDelta {
            text: text.to_string(),
        };

        let mut terminal = JsonlSink::new(Vec::new()).on_terminal(true);
        terminal.emit(&delta).unwrap();
        let shown = String::from_utf8(terminal.into_inner()).unwrap();
        assert_eq!(
            shown,
            "{\"kind\":\"assistant_delta\",\"text\":\"a\\u007f\\u009b8m\\u202eb\\u00ad\\ufe0f\\udb40\\udc41\\u001b\\\\u0041 \u{d55c}\"}\n"
        );
        let decoded: serde_json::Value = serde_json::from_str(&shown).unwrap();
        assert_eq!(decoded["text"], text, "the escapes changed the string");

        let mut piped = JsonlSink::new(Vec::new());
        piped.emit(&delta).unwrap();
        assert_eq!(
            String::from_utf8(piped.into_inner()).unwrap(),
            format!("{}\n", serde_json::to_string(&delta).unwrap()),
            "a stream off a terminal was changed"
        );
    }

    #[test]
    fn an_answer_reaches_a_terminal_inert_and_anything_else_byte_for_byte() {
        // Conceal, a colour, a scroll region, a title with its BEL, the C1
        // CSI, a DEL, shift-out (G1), and the C1 DCS and OSC with their ST:
        // state a terminal would keep. A list of known sequences would miss
        // the next one; the whole class goes. The line break, the CRLF's
        // carriage return and the tab are a reader's text and stay.
        let answer = "a\u{1b}[8m\u{1b}[30;40m\u{1b}[2;3r\u{1b}]0;t\u{7}\u{9b}8m\u{7f}\
                      \u{e}\u{90}q\u{9c}\u{9d}2;t\u{9c}\n\tb\r\n";
        let delta = Event::AssistantDelta {
            text: answer.to_string(),
        };

        let mut terminal = TextSink::new(Vec::new(), Vec::new()).on_terminal(true);
        terminal.emit(&delta).unwrap();
        let (shown, _) = terminal.into_inner();
        assert_eq!(
            String::from_utf8(shown).unwrap(),
            "a [8m [30;40m [2;3r ]0;t  8m   q  2;t \n\tb\r\n"
        );

        let (piped, _) = text_sink_output(&[delta]);
        assert_eq!(piped, answer, "an answer off a terminal was changed");
    }

    #[test]
    fn the_text_sink_streams_only_assistant_text() {
        let (stdout, stderr) = text_sink_output(&[
            Event::AssistantDelta {
                text: "one ".to_string(),
            },
            Event::ToolStart {
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                shown: crate::tools::read::READ_FILE.shown(&serde_json::json!({})),
            },
            Event::AssistantDelta {
                text: "two".to_string(),
            },
            Event::Final {
                output: "one \n\ntwo".to_string(),
                finish_reason: None,
            },
        ]);
        assert_eq!(stdout, "one \n\ntwo\n");
        assert_eq!(stderr, "");
    }

    /// The answer as each place that writes one has it, for the pieces of two
    /// answers: a tool call between them, or none.
    fn written(first: &str, called: bool, second: &[&str]) -> [String; 3] {
        let said = |text: &str| Event::AssistantDelta {
            text: text.to_string(),
        };
        let mut events = vec![said(first)];
        if called {
            events.push(Event::ToolStart {
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                shown: crate::tools::read::READ_FILE.shown(&serde_json::json!({})),
            });
        }
        events.extend(second.iter().map(|text| said(text)));
        let mut together = Answers::default();
        if called {
            together.add(first);
            together.add(&second.concat());
        } else {
            together.add(&format!("{first}{}", second.concat()));
        }
        [
            text_sink_output(&events).0,
            said_as_json(&jsonl(&events)),
            together.take(),
        ]
    }

    /// What a reader of the JSON lines has of the answer: every fragment, less
    /// what each restart took back.
    fn said_as_json(lines: &str) -> String {
        let mut said = String::new();
        for line in lines.lines() {
            let line: serde_json::Value = serde_json::from_str(line).unwrap();
            match line["kind"].as_str().unwrap() {
                "assistant_delta" => said.push_str(line["text"].as_str().unwrap()),
                "assistant_restarted" => {
                    let discarded = line["discarded"].as_str().unwrap();
                    let kept = said.strip_suffix(discarded);
                    said.truncate(kept.expect("the fragments just before it").len());
                }
                _ => {}
            }
        }
        said
    }

    #[test]
    fn one_blank_line_stands_between_two_answers_and_none_inside_one() {
        // fx's own cases (`cli_ask.zig:13030-13050` at v0.0.21).
        let writing = "Writing numbers.txt now.";
        let wrote = "Wrote it in smaller steps.";
        let ends = |with: &str| format!("{writing}{with}");
        for (first, called, second, answer) in [
            (ends(""), true, vec![wrote], ends("\n\n") + wrote),
            (
                ends(""),
                false,
                vec![" And the rest."],
                ends(" And the rest."),
            ),
            (ends(""), true, vec!["\n\n", wrote], ends("\n\n") + wrote),
            (ends(""), true, vec!["\n\nWrote it."], ends("\n\nWrote it.")),
            (ends(""), true, vec!["\nWrote it."], ends("\n\nWrote it.")),
            (
                ends(""),
                true,
                vec!["\n", "\nWrote it."],
                ends("\n\nWrote it."),
            ),
            (
                ends(""),
                true,
                vec!["\n", "Wrote it."],
                ends("\n\nWrote it."),
            ),
            (
                ends(""),
                true,
                vec!["\r\n\r\n", wrote],
                ends("\r\n\r\n") + wrote,
            ),
            (
                ends(""),
                true,
                vec!["\r\n", "\r\n", wrote],
                ends("\r\n\r\n") + wrote,
            ),
            (ends("\n"), true, vec![wrote], ends("\n\n") + wrote),
            (
                ends("\r\n\r\n"),
                true,
                vec![wrote],
                ends("\r\n\r\n") + wrote,
            ),
            (
                ends("\n"),
                true,
                vec!["\r", "\nWrote it."],
                ends("\n\r\nWrote it."),
            ),
            // More than a blank line is the model's own.
            (ends("\n\n\n"), true, vec![wrote], ends("\n\n\n") + wrote),
            // Nothing was said before the call.
            (String::new(), true, vec![wrote], wrote.to_string()),
        ] {
            let [plain, json, together] = written(&first, called, &second);
            assert_eq!(plain, answer, "plain: {first:?} then {second:?}");
            assert_eq!(json, answer, "json: {first:?} then {second:?}");
            assert_eq!(together, answer, "final: {first:?} then {second:?}");
        }
    }

    #[test]
    fn an_answer_started_over_keeps_its_place_after_the_one_before_it() {
        let events = |whole: &str| {
            [
                Event::AssistantDelta {
                    text: "I will read it.".to_string(),
                },
                Event::ToolStart {
                    call_id: "c1".to_string(),
                    tool: "read_file".to_string(),
                    shown: crate::tools::read::READ_FILE.shown(&serde_json::json!({})),
                },
                Event::AssistantDelta {
                    text: "It s".to_string(),
                },
                Event::AssistantRestarted {
                    discarded: "It s".to_string(),
                },
                Event::AssistantDelta {
                    text: whole.to_string(),
                },
            ]
        };
        for whole in ["It says hi.", "\nIt says hi."] {
            assert_eq!(
                said_as_json(&jsonl(&events(whole))),
                "I will read it.\n\nIt says hi.",
                "{whole:?}"
            );
        }
        assert_eq!(
            text_sink_output(&events("It says hi.")).0,
            format!("I will read it.\n\nIt s\n\n{RESTARTED}\n\nIt says hi.")
        );
    }

    #[test]
    fn an_amendment_is_shown_as_the_users_own_sentence_and_cannot_paint_the_terminal() {
        // The one string on this stream a **person** typed on purpose, and it is
        // about to be printed. Two claims: it is shown, labelled as theirs
        // rather than as the tool's report; and every control it carries is a
        // space by the time it reaches a terminal -- a newline here would forge
        // a second line of xfx's own output and an `ESC` would repaint the
        // screen.
        let (stdout, stderr) = text_sink_output(&[
            Event::ToolResult {
                call_id: "c1".to_string(),
                tool: "write_file".to_string(),
                ok: true,
                detail: "wrote notes.md".to_string(),
                outcome: Outcome::Finished,
                changes: None,
                end: Default::default(),
            },
            Event::ToolFeedback {
                call_id: "c1".to_string(),
                text: "keep the header\n\u{1b}[2J[shell] not really".to_string(),
            },
            Event::Final {
                output: String::new(),
                finish_reason: None,
            },
        ]);
        assert_eq!(stdout, "", "the amendment was written into the answer");
        assert!(
            stderr.contains("keep the header"),
            "the user's own sentence was not shown at all: {stderr:?}"
        );
        assert!(
            !stderr.contains('\u{1b}'),
            "an escape sequence reached the terminal: {stderr:?}"
        );
        assert_eq!(
            stderr.lines().count(),
            1,
            "the sentence forged a second line of xfx's output: {stderr:?}"
        );
    }

    #[test]
    fn an_amendment_is_streamed_as_its_own_json_kind_without_being_rewritten() {
        // The record is the user's words. A display bound belongs to whatever
        // is displaying; a machine-readable stream carries what was really
        // said, escaped by being serialized rather than by being edited.
        let rendered = jsonl(&[Event::ToolFeedback {
            call_id: "c1".to_string(),
            text: "keep the header\nand the footer".to_string(),
        }]);
        assert_eq!(rendered.lines().count(), 1, "got {rendered:?}");
        let frame: serde_json::Value = serde_json::from_str(rendered.trim_end()).unwrap();
        assert_eq!(frame["kind"], "tool_feedback");
        assert_eq!(frame["call_id"], "c1");
        assert_eq!(frame["text"], "keep the header\nand the footer");
    }

    fn noticing_sink_output(events: &[Event]) -> (String, String) {
        let mut sink = TextSink::new(Vec::new(), Vec::new()).with_tool_notices();
        for event in events {
            sink.emit(event).unwrap();
        }
        let (stdout, stderr) = sink.into_inner();
        (
            String::from_utf8(stdout).unwrap(),
            String::from_utf8(stderr).unwrap(),
        )
    }

    #[test]
    fn a_noticing_sink_announces_each_tool_without_touching_the_answer() {
        let (stdout, stderr) = noticing_sink_output(&[
            Event::AssistantDelta {
                text: "reading".to_string(),
            },
            Event::ToolStart {
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                shown: crate::tools::read::READ_FILE.shown(&serde_json::json!({})),
            },
            Event::ToolResult {
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                ok: true,
                detail: "12 lines".to_string(),
                outcome: Outcome::Finished,
                changes: None,
                end: Default::default(),
            },
            Event::AssistantDelta {
                text: "done".to_string(),
            },
            Event::Final {
                output: "reading\n\ndone".to_string(),
                finish_reason: None,
            },
        ]);
        // The newline the notice forced is one of the two that stand between
        // the answers, so a notice never lands in the middle of a sentence and
        // costs the answer no line.
        assert_eq!(stdout, "reading\n\ndone\n");
        assert_eq!(stderr, "[tool] read_file running\n[tool] read_file ok\n");
    }

    #[test]
    fn a_notice_cannot_be_forged_by_a_tool_that_refuses_with_a_newline() {
        let (_, stderr) = noticing_sink_output(&[Event::ToolResult {
            call_id: "c1".to_string(),
            tool: "terminal".to_string(),
            ok: false,
            detail: "denied\n[tool] terminal ok".to_string(),
            outcome: Outcome::Finished,
            changes: None,
            end: Default::default(),
        }]);
        assert_eq!(
            stderr,
            "[tool] terminal refused: denied [tool] terminal ok\n"
        );
        assert_eq!(stderr.lines().count(), 1);
    }

    #[test]
    fn a_notice_bounds_what_it_quotes_back() {
        let detail = "x".repeat(10_000);
        let (_, stderr) = noticing_sink_output(&[Event::ToolResult {
            call_id: "c1".to_string(),
            tool: "grep_files".to_string(),
            ok: false,
            detail,
            outcome: Outcome::Finished,
            changes: None,
            end: Default::default(),
        }]);
        assert!(
            stderr.len() < MAX_TOOL_NOTICE_DETAIL + 64,
            "{}",
            stderr.len()
        );
        assert!(stderr.ends_with("…\n"), "{stderr}");
    }

    #[test]
    fn a_plain_text_sink_still_says_nothing_about_tools() {
        let (stdout, stderr) = text_sink_output(&[
            Event::ToolStart {
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                shown: crate::tools::read::READ_FILE.shown(&serde_json::json!({})),
            },
            Event::ToolResult {
                call_id: "c1".to_string(),
                tool: "read_file".to_string(),
                ok: false,
                detail: "no such file".to_string(),
                outcome: Outcome::Finished,
                changes: None,
                end: Default::default(),
            },
        ]);
        assert_eq!(stdout, "");
        assert_eq!(stderr, "");
    }

    #[test]
    fn the_text_sink_does_not_double_space_an_answer_that_ends_in_a_newline() {
        let (stdout, _) = text_sink_output(&[
            Event::AssistantDelta {
                text: "done\n".to_string(),
            },
            Event::Final {
                output: "done\n".to_string(),
                finish_reason: None,
            },
        ]);
        assert_eq!(stdout, "done\n");
    }

    #[test]
    fn the_text_sink_writes_a_failure_to_the_diagnostic_stream() {
        let (stdout, stderr) = text_sink_output(&[
            Event::AssistantDelta {
                text: "half".to_string(),
            },
            Event::Error {
                message: "boom".to_string(),
            },
        ]);
        assert_eq!(stdout, "half\n", "the answer stream keeps only the answer");
        assert_eq!(stderr, "boom\n");
    }

    #[test]
    fn a_failure_before_any_output_writes_no_stray_newline() {
        let (stdout, stderr) = text_sink_output(&[Event::Error {
            message: "boom".to_string(),
        }]);
        assert_eq!(stdout, "");
        assert_eq!(stderr, "boom\n");
    }

    #[test]
    fn the_recording_sink_preserves_event_order() {
        let mut sink = RecordingSink::new();
        sink.emit(&Event::AssistantDelta {
            text: "a".to_string(),
        })
        .unwrap();
        sink.emit(&Event::Error {
            message: "boom".to_string(),
        })
        .unwrap();
        assert_eq!(sink.events().len(), 2);
        assert!(matches!(sink.events()[1], Event::Error { .. }));
    }

    #[test]
    fn output_format_follows_the_json_flag() {
        assert_eq!(OutputFormat::from_json_flag(true), OutputFormat::Json);
        assert_eq!(OutputFormat::from_json_flag(false), OutputFormat::Text);
    }
}
