//! The command grammar. It decides what xfx accepts; it never decides what a
//! command does.
//!
//! The command set is closed on purpose. Advertisement is a promise: a name that
//! appears in `--help` must have a handler behind it, so a command is added here
//! only in the same change that implements it. Upstream's much larger command
//! union (`vercel-labs/fx@580a0c5d src/core/cli/cli_surface.zig:58-84`) is
//! reconciled row by row in `docs/parity.md`, not mirrored here.

use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::{ArgAction, ColorChoice, CommandFactory, Parser, Subcommand};

use crate::config::PermissionMode;
use crate::provider::ProviderId;
use crate::session::Selector;

/// Every command name the parser accepts, including clap's built-in `help`.
///
/// `scripts/check-no-stubs.sh` reconciles this list against `docs/parity.md`, and
/// [`parser_command_names`] proves it cannot drift from the real parser.
///
/// The layout is pinned with `rustfmt::skip` because the script reads this
/// declaration textually, matching `pub const NAME: &[&str] = &[` and then the
/// entries. It has to work without building the crate -- a broken build must not
/// be able to hide a broken promise -- so a reflow that split the opening line
/// would silently disable the check rather than fail it.
#[rustfmt::skip]
pub const ADVERTISED_COMMANDS: &[&str] = &[
    "ask",
    "doctor",
    "goal",
    "help",
    "session",
    "sessions",
    "setup",
    "status",
];

/// Runtime surfaces reached without naming a subcommand.
///
/// The interactive shell is a real command with a parity row and a handler, but
/// it has no name to type: it is what a bare `xfx` runs. Declaring it here is
/// what lets `scripts/check-no-stubs.sh` hold every `implemented` command row to
/// an advertised surface in *both* directions -- otherwise "implemented" could
/// be claimed for a command the binary does not actually reach.
///
/// The same `rustfmt::skip` reasoning as [`ADVERTISED_COMMANDS`] applies: the
/// script reads this declaration textually.
#[rustfmt::skip]
pub const ADVERTISED_ENTRYPOINTS: &[&str] = &[
    "interactive",
];

/// A parsed invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    pub command: Command,
}

/// What the user asked for, including the outcomes that are not a command.
///
/// Parse failures are represented rather than printed here, so that
/// [`crate::app::run`] stays the single place that maps an outcome to an exit
/// code and a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Run the interactive shell. What a bare `xfx` means.
    Interactive {
        bash_only: bool,
        /// The session the TUI continues, if the invocation named one
        /// (`xfx --resume <last|ID>`, what upstream's exit tells the user to
        /// run). `None` starts with no conversation, as a bare `xfx` always has.
        resume: Option<Selector>,
    },
    /// Print a navigation page. `page` is the exact text clap rendered, so
    /// `xfx help`, `xfx --help`, and `xfx status --help` each show their own.
    Help { page: String },
    /// Print the version.
    Version,
    /// Run one streamed model turn against the configured provider.
    Ask {
        bash_only: bool,
        /// The already-joined user prompt. Never blank; a blank one is turned
        /// into [`Command::Rejected`] rather than sent.
        prompt: String,
        /// Emit JSONL turn events instead of plain assistant text.
        json: bool,
        /// Do not record this turn in a session.
        no_save: bool,
        /// Directories the turn's read tools may reach outside the workspace,
        /// in the order the user named them. Empty means workspace-only.
        add_dirs: Vec<PathBuf>,
        /// The permission mode this invocation asked for, if it asked. `None`
        /// leaves the configured mode alone; the flags are an override for one
        /// run, not a way to rewrite settings.
        mode: Option<PermissionMode>,
        /// The session to continue, if the invocation named one. `None` starts
        /// a new one.
        resume: Option<Selector>,
    },
    /// Report resolved configuration and credentials.
    Status { json: bool },
    /// Read, set, or clear the durable user goal.
    Goal {
        action: crate::goal::Action,
        resume: Option<Selector>,
        /// As [`Command::Ask`]'s, for a goal that runs.
        add_dirs: Vec<PathBuf>,
        /// As [`Command::Ask`]'s, for a goal that runs.
        mode: Option<PermissionMode>,
        bash_only: bool,
        json: bool,
    },
    /// Run local diagnostics.
    Doctor { json: bool },
    /// List saved sessions, newest first.
    Sessions {
        json: bool,
        /// Include sessions bound to other workspaces.
        all: bool,
        /// How many to show. `0` means the store's default.
        limit: usize,
    },
    /// Show one saved session.
    Session { json: bool, selector: Selector },
    /// Point xfx at a provider and record the result.
    ///
    /// The provider is determined by the invocation.
    Setup {
        /// The provider to set up.
        provider: ProviderId,
        /// The daemon URL the invocation named, if it named one. `None` means
        /// discover it. Only valid for llmux.
        url: Option<String>,
        json: bool,
    },
    /// The invocation was rejected; `message` is the exact diagnostic to show.
    Rejected { message: String },
}

impl Cli {
    /// Parses the real process arguments.
    pub fn from_process_args() -> Self {
        Self::from_args(std::env::args_os())
    }

    /// Parses an explicit argument list, including `argv[0]`.
    pub fn from_args<I, T>(args: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let command = match RawCli::try_parse_from(args) {
            Ok(raw) => raw.into_command(),
            Err(err) => match err.kind() {
                // `--help`, `-h`, and the `help` subcommand all land here.
                ErrorKind::DisplayHelp => Command::Help {
                    page: err.render().to_string(),
                },
                _ => Command::Rejected {
                    message: err.render().to_string(),
                },
            },
        };
        Self { command }
    }
}

/// The command names the parser actually accepts, read back from clap.
///
/// This is the mechanical source of truth for "what does xfx advertise".
pub fn parser_command_names() -> Vec<String> {
    let mut command = RawCli::command();
    // `help` is generated during the build pass, so an unbuilt command would
    // under-report the real surface.
    command.build();
    command
        .get_subcommands()
        .map(|sub| sub.get_name().to_string())
        .collect()
}

/// The rendered top-level navigation page.
pub fn help_text() -> String {
    RawCli::command().render_help().to_string()
}

/// The subcommand is optional at the parser level so that `xfx --version`
/// resolves before any command is required. A missing command is turned into an
/// explicit rejection in [`RawCli::into_command`] rather than silently doing
/// nothing.
#[derive(Debug, Parser)]
#[command(
    name = "xfx",
    bin_name = "xfx",
    about = "Unofficial Rust port of the fx terminal coding agent",
    disable_version_flag = true,
    color = ColorChoice::Never
)]
struct RawCli {
    /// Print the version and exit
    #[arg(short = 'v', long = "version", action = ArgAction::SetTrue, global = true)]
    version: bool,

    /// Offer only the terminal tool. Approved shell commands run in Bash.
    #[arg(long, global = true)]
    bash_only: bool,

    // Not `global`: it means something only to the bare invocation, which is
    // the TUI, and `ask` spells its own. Upstream's exit prints
    // `fx --resume <id>` (`render.zig:795-810`) and its parser takes the same
    // flag on a bare `fx` (`cli_surface.zig:3958-3965`).
    /// Open the TUI on a saved session: `last` for the most recent one of this workspace, or an id
    #[arg(long, value_name = "last|ID")]
    resume: Option<String>,

    #[command(subcommand)]
    command: Option<RawCommand>,
}

impl RawCli {
    fn into_command(self) -> Command {
        // `--version` is accepted anywhere, matching upstream's `-v`/`--version`
        // aliases (`vercel-labs/fx@580a0c5d tests/e2e/cli.test.ts:441-452`), and
        // it outranks whatever command accompanied it.
        if self.version {
            return Command::Version;
        }
        // A session to continue is a fact about the shell a bare `xfx` opens,
        // so beside a subcommand it is a mistake rather than something to
        // ignore: `xfx --resume last ask hi` most likely meant `ask --resume`.
        if self.resume.is_some() && self.command.is_some() {
            return Command::Rejected {
                message: "xfx: `--resume` belongs to a bare `xfx`; `ask` takes its own \
                          (`xfx ask --resume <last|ID> <prompt>`)"
                    .to_string(),
            };
        }
        if self.bash_only
            && !matches!(
                self.command,
                None | Some(RawCommand::Ask { .. } | RawCommand::Goal { .. })
            )
        {
            return Command::Rejected {
                message: "xfx: --bash-only applies to interactive sessions, ask and goal".into(),
            };
        }
        match self.command {
            Some(RawCommand::Ask {
                prompt,
                json,
                no_save,
                no_color: _,
                reach,
                resume,
                resume_id,
            }) => {
                // Words are rejoined with a single space: the shell already
                // split them, and preserving the original spacing would need
                // the raw command line, which xfx does not have.
                let prompt = prompt.join(" ").trim().to_string();
                if prompt.is_empty() {
                    return Command::Rejected {
                        message: "xfx ask: the prompt is empty; give xfx something to ask"
                            .to_string(),
                    };
                }
                let resume = match resume_selector(resume.as_deref(), resume_id.as_deref()) {
                    Ok(resume) => resume,
                    Err(message) => return Command::Rejected { message },
                };
                Command::Ask {
                    bash_only: self.bash_only,
                    prompt,
                    json,
                    no_save,
                    mode: reach.mode(),
                    add_dirs: reach.add_dir,
                    resume,
                }
            }
            Some(RawCommand::Setup { target, url, json }) => {
                // Parse the target as a provider ID
                let provider = match target.as_deref() {
                    Some(raw) => match ProviderId::parse(raw) {
                        Some(id) => id,
                        None => {
                            return Command::Rejected {
                                message: SETUP_USAGE.to_string(),
                            }
                        }
                    },
                    None => {
                        return Command::Rejected {
                            message: SETUP_USAGE.to_string(),
                        }
                    }
                };

                // Check that --url is only used with llmux
                if url.is_some() && provider != ProviderId::Llmux {
                    return Command::Rejected {
                        message: format!(
                            "xfx setup: --url is only valid for `llmux`, not `{}`",
                            provider.label()
                        ),
                    };
                }

                Command::Setup {
                    provider,
                    url,
                    json,
                }
            }
            Some(RawCommand::Status { json }) => Command::Status { json },
            Some(RawCommand::Goal {
                text,
                clear,
                json,
                resume,
                reach,
            }) => {
                let joined = text.join(" ");
                if !text.is_empty() && joined.trim().is_empty() {
                    return Command::Rejected {
                        message: "xfx goal: the objective is empty".into(),
                    };
                }
                let action = match crate::goal::Action::parse(if clear { "clear" } else { &joined })
                {
                    Ok(value) => value,
                    Err(message) => return Command::Rejected { message },
                };
                let resume = match resume_selector(resume.as_deref(), None) {
                    Ok(value) => value,
                    Err(message) => return Command::Rejected { message },
                };
                let mode = reach.mode();
                if action.prompt().is_none() && (mode.is_some() || !reach.add_dir.is_empty()) {
                    return Command::Rejected {
                        message: "xfx goal: --auto, --full-access, --yolo and --add-dir are for a goal that runs: a new task or resume".into(),
                    };
                }
                Command::Goal {
                    action,
                    resume,
                    add_dirs: reach.add_dir,
                    mode,
                    json,
                    bash_only: self.bash_only,
                }
            }
            Some(RawCommand::Doctor { json }) => Command::Doctor { json },
            Some(RawCommand::Sessions { json, all, limit }) => Command::Sessions {
                json,
                all,
                limit: limit.unwrap_or(0),
            },
            Some(RawCommand::Session { json, selector, id }) => {
                match resume_selector(selector.as_deref(), id.as_deref()) {
                    Ok(Some(selector)) => Command::Session { json, selector },
                    Ok(None) => Command::Rejected {
                        message:
                            "xfx session: name a session, or `last` for the most recent one in \
                              this workspace"
                                .to_string(),
                    },
                    Err(message) => Command::Rejected { message },
                }
            }
            // A bare `xfx` starts the shell, as upstream does
            // (`vercel-labs/fx@580a0c5d src/core/cli/cli_surface.zig:443`).
            // Whether this terminal can host one is not a grammar question, so
            // it is decided by the handler rather than here.
            None => match resume_selector(self.resume.as_deref(), None) {
                Ok(resume) => Command::Interactive {
                    resume,
                    bash_only: self.bash_only,
                },
                Err(message) => Command::Rejected { message },
            },
        }
    }
}

/// What `xfx setup` says when it was not given a target it can perform.
///
/// It lists the providers this build can actually configure. A target for a
/// provider whose login xfx cannot perform would advertise a surface that does
/// not exist -- which is why `codex` and `grok` are not here and are not
/// mentioned as coming.
const SETUP_USAGE: &str = "xfx setup: name the provider to set up -- `gateway` or `llmux` \
     (usage: xfx setup <gateway|llmux> [--url URL] [--json]; --url is llmux only)";

/// Turns the two spellings of "which session" into one answer.
///
/// `--resume <last|id>` is the convenient form and `--resume-id <id>` is the
/// exact one, which is the only way to name a session that is literally called
/// `last`. clap already refuses both at once, so at most one is set here.
fn resume_selector(
    positional: Option<&str>,
    exact: Option<&str>,
) -> Result<Option<Selector>, String> {
    let parsed = match (positional, exact) {
        (Some(raw), _) => Selector::parse(raw),
        (None, Some(raw)) => crate::session::SessionId::parse(raw).map(Selector::Id),
        (None, None) => return Ok(None),
    };
    parsed.map(Some).map_err(|err| format!("xfx: {err}"))
}

/// What a run may reach and change, for the two commands that run a turn. An
/// override for one run, not a way to rewrite settings.
#[derive(Debug, clap::Args)]
struct Reach {
    // Repeatable, and off by default. Without it the read tools see the
    // workspace and nothing else; upstream spells the same authority
    // `--add-dir` (`vercel-labs/fx@580a0c5d src/core/cli/cli_surface.zig:391-415`).
    // Not a global one, because it only means something for a turn --
    // `status` and `doctor` read no files.
    /// Let this run's file tools use PATH as they use the workspace (repeatable)
    #[arg(long = "add-dir", value_name = "PATH", action = ArgAction::Append)]
    add_dir: Vec<PathBuf>,
    // The two mode flags are `conflicts_with` rather than an enum-valued
    // option because that is the spelling upstream uses
    // (`cli_surface.zig:61`), and because `--yolo` should be a word a user
    // has to type deliberately rather than a value they could mistype into.
    // fx v0.0.16 spells the third `--full-access` or `--yolo`, exactly
    // (`cli_ask.zig:3582`), and lists them as two lines, the second an alias
    // (`commands.zig:35-37@481104fd`): two flags here, so the help does too.
    // Any second mode flag is refused (`cli_ask.zig:3580`, `:3583`).
    /// Run bounded reversible workspace changes and read-only commands without asking
    #[arg(long, conflicts_with_all = ["yolo", "full_access"])]
    auto: bool,
    /// Disable xfx permission checks
    #[arg(long = "full-access", conflicts_with = "yolo")]
    full_access: bool,
    /// Alias for --full-access
    #[arg(long)]
    yolo: bool,
}

impl Reach {
    fn mode(&self) -> Option<PermissionMode> {
        // clap already rejects any two mode flags together, so at most one is
        // set here; the `else` order is not a precedence rule.
        if self.yolo || self.full_access {
            Some(PermissionMode::Yolo)
        } else if self.auto {
            Some(PermissionMode::Auto)
        } else {
            None
        }
    }
}

#[derive(Debug, Subcommand)]
enum RawCommand {
    /// Ask the model one question and stream the answer
    Ask {
        /// Emit one JSON event per line instead of plain text
        #[arg(long)]
        json: bool,
        // Now load-bearing: the default writes `~/.xfx/sessions/<id>/`, and
        // this flag means nothing is created there at all -- not an empty
        // directory, not a manifest. It conflicts with the resume flags because
        // continuing a conversation you refuse to record would silently fork
        // its history.
        /// Do not record this turn in a session
        #[arg(long = "no-save", conflicts_with_all = ["resume", "resume_id"])]
        no_save: bool,
        // fx v0.0.21 has it on `ask` alone (`commands.zig:402`), where it
        // draws the answer in colours. A bare `xfx` reads `NO_COLOR`.
        /// Print no colors and no links. The answer is plain text, so it has none
        #[arg(long = "no-color")]
        no_color: bool,
        /// Continue the most recent session of this workspace, or the one named
        #[arg(long, value_name = "last|ID", conflicts_with = "resume_id")]
        resume: Option<String>,
        /// Continue exactly this session, even if it is called `last`
        #[arg(long = "resume-id", value_name = "ID")]
        resume_id: Option<String>,
        #[command(flatten)]
        reach: Reach,
        /// The question. Everything after `--`, and everything after the first
        /// prompt word, is prompt text rather than a flag. A leading `-` before
        /// the prompt is still an unknown flag, so a typo is reported instead
        /// of silently becoming part of the question.
        #[arg(trailing_var_arg = true, num_args = 1..)]
        prompt: Vec<String>,
    },
    /// Read, set, or clear the durable user goal
    ///
    /// Exits 0 when the goal is complete, and 1 when it needs input, was
    /// interrupted, failed, reached the step limit or made no progress in three
    /// follow-ups. The step limit is 200 steps unless max_agent_steps or
    /// XFX_MAX_AGENT_STEPS is set; 0 is no limit.
    Goal {
        /// Forget the objective of the selected session
        #[arg(long, conflicts_with = "text")]
        clear: bool,
        /// Select this workspace's last session or an exact session ID
        #[arg(long, value_name = "last|ID")]
        resume: Option<String>,
        /// Print JSON for local actions or stream JSONL when running a goal
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        reach: Reach,
        /// Give a new task, or use status, pause, resume or clear
        #[arg(value_name = "TEXT|ACTION", trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// Switch providers and record the selection
    Setup {
        /// What to set up: gateway or llmux
        #[arg(value_name = "gateway|llmux")]
        target: Option<String>,
        /// The daemon's base URL, when it is not on the default loopback port (llmux only)
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Emit one JSON document instead of text
        #[arg(long)]
        json: bool,
    },
    /// Report the resolved model, credential source, and workspace
    Status {
        /// Emit one JSON document instead of text
        #[arg(long)]
        json: bool,
    },
    /// Check the local installation and report every problem it finds
    Doctor {
        /// Emit one JSON document instead of text
        #[arg(long)]
        json: bool,
    },
    /// List saved sessions, newest first
    Sessions {
        /// Emit one JSON document instead of text
        #[arg(long)]
        json: bool,
        /// Include sessions belonging to other workspaces
        #[arg(long)]
        all: bool,
        /// Show at most this many
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
    /// Show one saved session, including its turns
    Session {
        /// Emit one JSON document instead of text
        #[arg(long)]
        json: bool,
        /// Which session: `last`, or an id
        #[arg(value_name = "last|ID", conflicts_with = "id")]
        selector: Option<String>,
        /// Exactly this session, even if it is called `last`
        #[arg(long, value_name = "ID")]
        id: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderId;

    fn parse(args: &[&str]) -> Command {
        let mut argv = vec!["xfx"];
        argv.extend_from_slice(args);
        Cli::from_args(argv).command
    }

    #[test]
    fn the_parser_accepts_exactly_the_advertised_commands() {
        let mut names = parser_command_names();
        names.sort();
        let mut advertised: Vec<String> = ADVERTISED_COMMANDS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        advertised.sort();
        assert_eq!(names, advertised);
    }

    #[test]
    fn help_aliases_all_resolve_to_the_help_command() {
        for args in [vec!["help"], vec!["--help"], vec!["-h"]] {
            assert!(
                matches!(parse(&args), Command::Help { .. }),
                "{args:?} must render help"
            );
        }
    }

    #[test]
    fn subcommand_help_renders_that_subcommands_page() {
        let Command::Help { page } = parse(&["status", "--help"]) else {
            panic!("`status --help` must render help");
        };
        assert!(page.contains("--json"), "{page}");
    }

    #[test]
    fn version_aliases_all_resolve_to_the_version_command() {
        for args in [vec!["--version"], vec!["-v"]] {
            assert_eq!(parse(&args), Command::Version, "{args:?}");
        }
    }

    #[test]
    fn version_outranks_a_command() {
        assert_eq!(parse(&["status", "--version"]), Command::Version);
    }

    #[test]
    fn status_and_doctor_carry_only_the_json_flag() {
        assert_eq!(parse(&["status"]), Command::Status { json: false });
        assert_eq!(parse(&["status", "--json"]), Command::Status { json: true });
        assert_eq!(parse(&["doctor"]), Command::Doctor { json: false });
        assert_eq!(parse(&["doctor", "--json"]), Command::Doctor { json: true });
    }

    #[test]
    fn ask_joins_its_prompt_words_and_carries_only_the_implemented_flags() {
        assert_eq!(
            parse(&["ask", "explain", "this", "code"]),
            Command::Ask {
                bash_only: false,
                prompt: "explain this code".to_string(),
                json: false,
                no_save: false,
                add_dirs: Vec::new(),
                mode: None,
                resume: None,
            }
        );
        assert_eq!(
            parse(&["ask", "--json", "--no-save", "hi"]),
            Command::Ask {
                bash_only: false,
                prompt: "hi".to_string(),
                json: true,
                no_save: true,
                add_dirs: Vec::new(),
                mode: None,
                resume: None,
            }
        );
    }

    #[test]
    fn ask_takes_no_color_and_nothing_else_does() {
        // `commands.zig:402@v0.0.21` lists it for `ask`; fx's launch flags
        // (`:757-787`) have none, and neither do its other commands.
        assert_eq!(
            parse(&["ask", "--no-color", "hi"]),
            parse(&["ask", "hi"]),
            "the answer has no color to leave out"
        );
        for args in [vec!["--no-color"], vec!["status", "--no-color"]] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected"
            );
        }
    }

    #[test]
    fn add_dir_is_repeatable_and_keeps_the_order_it_was_given() {
        assert_eq!(
            parse(&["ask", "--add-dir", "/one", "--add-dir=/two", "hi"]),
            Command::Ask {
                bash_only: false,
                prompt: "hi".to_string(),
                json: false,
                no_save: false,
                add_dirs: vec![PathBuf::from("/one"), PathBuf::from("/two")],
                mode: None,
                resume: None,
            }
        );
    }

    /// The session an `ask` invocation asked to continue.
    fn resume_of(args: &[&str]) -> Option<Selector> {
        match parse(args) {
            Command::Ask { resume, .. } => resume,
            other => panic!("{args:?} must be an ask: {other:?}"),
        }
    }

    #[test]
    fn resume_names_the_latest_session_or_an_exact_one() {
        assert_eq!(resume_of(&["ask", "hi"]), None);
        assert_eq!(
            resume_of(&["ask", "--resume", "last", "hi"]),
            Some(Selector::Last)
        );
        assert_eq!(
            resume_of(&["ask", "--resume", "abc-1", "hi"]),
            Some(Selector::Id(
                crate::session::SessionId::parse("abc-1").unwrap()
            ))
        );
        // `--resume-id` is the escape hatch for a session literally named
        // `last`, so it never resolves to the keyword.
        assert_eq!(
            resume_of(&["ask", "--resume-id", "last", "hi"]),
            Some(Selector::Id(
                crate::session::SessionId::parse("last").unwrap()
            ))
        );
    }

    #[test]
    fn an_unsafe_resume_id_is_rejected_before_it_becomes_a_path() {
        for args in [
            vec!["ask", "--resume", "../escape", "hi"],
            vec!["ask", "--resume-id", "a/b", "hi"],
            vec!["session", "../escape"],
            vec!["session", "--id", ".."],
        ] {
            let Command::Rejected { message } = parse(&args) else {
                panic!("{args:?} must be rejected");
            };
            assert!(message.contains("session id"), "{args:?}: {message}");
        }
    }

    #[test]
    fn resuming_a_session_and_refusing_to_save_it_is_contradictory() {
        for args in [
            vec!["ask", "--resume", "last", "--no-save", "hi"],
            vec!["ask", "--resume-id", "abc", "--no-save", "hi"],
            // Two ways of naming the session at once is also a contradiction.
            vec!["ask", "--resume", "last", "--resume-id", "abc", "hi"],
        ] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected"
            );
        }
    }

    #[test]
    fn sessions_lists_with_an_optional_scope_and_bound() {
        assert_eq!(
            parse(&["sessions"]),
            Command::Sessions {
                json: false,
                all: false,
                limit: 0
            }
        );
        assert_eq!(
            parse(&["sessions", "--json", "--all", "--limit", "5"]),
            Command::Sessions {
                json: true,
                all: true,
                limit: 5
            }
        );
        // A limit has to be a number; a typo is a usage error, not a default.
        assert!(matches!(
            parse(&["sessions", "--limit", "many"]),
            Command::Rejected { .. }
        ));
    }

    #[test]
    fn session_needs_exactly_one_way_of_naming_its_session() {
        assert_eq!(
            parse(&["session", "last"]),
            Command::Session {
                json: false,
                selector: Selector::Last
            }
        );
        assert_eq!(
            parse(&["session", "--id", "abc", "--json"]),
            Command::Session {
                json: true,
                selector: Selector::Id(crate::session::SessionId::parse("abc").unwrap())
            }
        );
        for args in [
            vec!["session"],
            vec!["session", "last", "--id", "abc"],
            vec!["session", "one", "two"],
        ] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected"
            );
        }
    }

    #[test]
    fn add_dir_requires_a_directory_and_belongs_to_ask_alone() {
        // A missing value is a usage error rather than an empty authority.
        assert!(matches!(
            parse(&["ask", "--add-dir"]),
            Command::Rejected { .. }
        ));
        // `status` and `doctor` read no files, so the flag would promise
        // something they cannot do.
        for args in [
            vec!["status", "--add-dir", "/one"],
            vec!["doctor", "--add-dir", "/one"],
        ] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected"
            );
        }
    }

    #[test]
    fn ask_rejects_a_missing_or_blank_prompt() {
        for args in [vec!["ask"], vec!["ask", "--json"], vec!["ask", " \t "]] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected"
            );
        }
    }

    #[test]
    fn the_permission_flags_select_a_mode_and_cannot_be_combined() {
        let mode = |args: &[&str]| match parse(args) {
            Command::Ask { mode, .. } => mode,
            other => panic!("{args:?} must be an ask: {other:?}"),
        };
        assert_eq!(mode(&["ask", "hi"]), None);
        assert_eq!(mode(&["ask", "--auto", "hi"]), Some(PermissionMode::Auto));
        assert_eq!(mode(&["ask", "--yolo", "hi"]), Some(PermissionMode::Yolo));
        // fx's other spelling of it (`cli_ask.zig:3582@481104fd`).
        assert_eq!(
            mode(&["ask", "--full-access", "hi"]),
            Some(PermissionMode::Yolo)
        );
        // Two modes at once has no honest meaning, and picking one silently
        // would make `--yolo --auto` and `--auto --yolo` mean different things.
        // fx refuses a second mode flag of any kind (`:3580`, `:3583`).
        for args in [
            ["ask", "--auto", "--yolo", "hi"],
            ["ask", "--full-access", "--auto", "hi"],
            ["ask", "--full-access", "--yolo", "hi"],
            ["ask", "--yolo", "--yolo", "hi"],
            ["ask", "--auto", "--auto", "hi"],
            ["ask", "--full-access", "--full-access", "hi"],
            ["ask", "--yolo", "--full-access", "hi"],
            ["ask", "--yolo", "--auto", "hi"],
        ] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected"
            );
        }
        // Exactly, as fx compares them (`std.mem.eql`): no other case.
        for args in [
            ["ask", "--YOLO", "hi"],
            ["ask", "--Full-Access", "hi"],
            ["ask", "--AUTO", "hi"],
        ] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected"
            );
        }
        // The mode flags belong to a turn; `status` and `doctor` change nothing.
        for args in [vec!["status", "--auto"], vec!["doctor", "--yolo"]] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected"
            );
        }
    }

    #[test]
    fn a_goal_that_runs_takes_the_flags_of_an_ask_and_a_look_at_one_takes_none() {
        let reach = |args: &[&str]| match parse(args) {
            Command::Goal { mode, add_dirs, .. } => (mode, add_dirs),
            other => panic!("{args:?} must be a goal: {other:?}"),
        };
        assert_eq!(reach(&["goal", "fix it"]), (None, Vec::new()));
        assert_eq!(
            reach(&["goal", "--yolo", "--add-dir", "/one", "fix it"]),
            (Some(PermissionMode::Yolo), vec![PathBuf::from("/one")])
        );
        assert_eq!(
            reach(&["goal", "--auto", "resume"]),
            (Some(PermissionMode::Auto), Vec::new())
        );
        for args in [
            vec!["goal", "--yolo", "status"],
            vec!["goal", "--add-dir", "/one", "pause"],
            vec!["goal", "--auto", "--clear"],
            vec!["goal", "--auto", "--yolo", "fix it"],
        ] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected"
            );
        }
    }

    #[test]
    fn ask_does_not_advertise_a_deferred_flag() {
        // Advertisement is a promise. `--quiet` suppresses streamed output,
        // which xfx does not have a second output mode for yet.
        for args in [vec!["ask", "--quiet", "hi"], vec!["ask", "--acp", "hi"]] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected while the flag is deferred"
            );
        }
    }

    #[test]
    fn an_unknown_name_is_rejected_and_named_in_the_diagnostic() {
        let Command::Rejected { message } = parse(&["bogus"]) else {
            panic!("an unknown name must be rejected");
        };
        assert!(message.contains("bogus"), "{message}");
    }

    #[test]
    fn bash_only_is_explicit_and_works_on_both_entry_points() {
        assert!(matches!(
            parse(&["--bash-only", "--resume", "last"]),
            Command::Interactive {
                bash_only: true,
                resume: Some(Selector::Last)
            }
        ));
        for args in [
            ["ask", "--bash-only", "hello"],
            ["--bash-only", "ask", "hello"],
        ] {
            assert!(matches!(
                parse(&args),
                Command::Ask {
                    bash_only: true,
                    mode: None,
                    ..
                }
            ));
        }
        assert!(matches!(
            parse(&["status", "--bash-only"]),
            Command::Rejected { .. }
        ));
    }

    #[test]
    fn a_bare_invocation_asks_for_the_shell() {
        assert_eq!(
            parse(&[]),
            Command::Interactive {
                resume: None,
                bash_only: false
            }
        );
    }

    #[test]
    fn a_bare_invocation_may_name_the_session_it_continues() {
        // The command upstream's exit prints (`render.zig:795-810`), with
        // `xfx` for `fx`: the line `/quit` leaves names exactly this.
        assert_eq!(
            parse(&["--resume", "0001-abc_DEF"]),
            Command::Interactive {
                bash_only: false,
                resume: Some(Selector::Id(
                    crate::session::SessionId::parse("0001-abc_DEF").unwrap()
                ))
            }
        );
        // The same grammar as `ask --resume`, keyword included.
        assert_eq!(
            parse(&["--resume", "last"]),
            Command::Interactive {
                bash_only: false,
                resume: Some(Selector::Last)
            }
        );
        assert_eq!(
            parse(&["--resume=last"]),
            Command::Interactive {
                bash_only: false,
                resume: Some(Selector::Last)
            }
        );
    }

    #[test]
    fn a_resume_on_the_bare_invocation_is_refused_beside_anything_else() {
        // An id that could name something other than a session directory is
        // refused before it is a path, as `ask`'s is.
        let Command::Rejected { message } = parse(&["--resume", "../escape"]) else {
            panic!("an unsafe id must be rejected");
        };
        assert!(message.contains("session id"), "{message}");
        // A missing value is a usage error, not `last`.
        assert!(matches!(parse(&["--resume"]), Command::Rejected { .. }));
        // Beside a subcommand it is a mistake rather than something ignored.
        for args in [
            vec!["--resume", "last", "ask", "hi"],
            vec!["--resume", "last", "status"],
            vec!["--resume", "last", "sessions"],
        ] {
            let Command::Rejected { message } = parse(&args) else {
                panic!("{args:?} must be rejected");
            };
            assert!(message.contains("--resume"), "{args:?}: {message}");
        }
        // And the subcommands keep their own: `ask --resume` is still `ask`'s.
        assert_eq!(
            resume_of(&["ask", "--resume", "last", "hi"]),
            Some(Selector::Last)
        );
    }

    #[test]
    fn the_shell_has_no_name_to_type() {
        // It is reached by giving no command at all, so `xfx interactive` is an
        // unknown name rather than a second spelling of the same thing.
        for name in ADVERTISED_ENTRYPOINTS {
            assert!(
                matches!(parse(&[name]), Command::Rejected { .. }),
                "`{name}` must not be a subcommand"
            );
        }
    }

    #[test]
    fn extra_arguments_and_unknown_flags_are_rejected() {
        for args in [
            vec!["status", "extra"],
            vec!["status", "--bogus"],
            vec!["doctor", "extra"],
            vec!["doctor", "--bogus"],
        ] {
            assert!(
                matches!(parse(&args), Command::Rejected { .. }),
                "{args:?} must be rejected"
            );
        }
    }

    #[test]
    fn setup_names_every_provider_it_can_configure_and_nothing_else() {
        assert!(matches!(
            parse(&["setup", "gateway"]),
            Command::Setup {
                provider: ProviderId::Gateway,
                url: None,
                json: false
            }
        ));
        assert!(matches!(
            parse(&["setup", "llmux", "--json"]),
            Command::Setup {
                provider: ProviderId::Llmux,
                json: true,
                ..
            }
        ));
        // A bare `setup` is not a menu, and a provider this build cannot reach
        // is not a target: `codex` parsing here would promise a login xfx
        // cannot perform.
        for rejected in [
            vec!["setup"],
            vec!["setup", "codex"],
            vec!["setup", "login"],
            vec!["setup", "llmux", "extra"],
            vec!["setup", "llmux", "--url"],
        ] {
            assert!(
                matches!(parse(&rejected), Command::Rejected { .. }),
                "{rejected:?} must be rejected"
            );
        }
    }

    #[test]
    fn a_url_is_refused_for_a_provider_that_has_no_endpoint_to_name() {
        // A flag that means nothing for the named target is a typo worth
        // reporting, not a value to ignore.
        let Command::Rejected { message } =
            parse(&["setup", "gateway", "--url", "http://127.0.0.1:1"])
        else {
            panic!("a url on the gateway target must be rejected");
        };
        assert!(message.contains("--url"), "{message}");
        assert!(message.contains("llmux"), "{message}");
    }

    #[test]
    fn every_deferred_upstream_command_is_rejected() {
        for name in [
            "acp",
            "pr",
            "issue",
            "login",
            "logout",
            "permissions",
            "models",
            "provider",
            "background",
            "teams",
            "credits",
            "usage",
            "upgrade",
            "replay",
            "workspace",
            // Upstream's `resume_session` command. xfx resumes through
            // `ask --resume`, so the bare name promises nothing.
            "resume",
        ] {
            assert!(
                matches!(parse(&[name]), Command::Rejected { .. }),
                "`{name}` must not be accepted"
            );
        }
    }

    #[test]
    fn the_help_page_lists_every_advertised_command() {
        let help = help_text();
        for name in ADVERTISED_COMMANDS {
            assert!(help.contains(name), "help omits `{name}`: {help}");
        }
    }

    #[test]
    fn clap_definitions_are_internally_consistent() {
        RawCli::command().debug_assert();
    }
}
