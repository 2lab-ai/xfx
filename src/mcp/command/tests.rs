//! `/mcp`'s verbs, sentence by sentence: what each says, in which tone, and
//! what each writes. Every file a case writes is in a throwaway repository
//! under the run's temporary directory, never the checkout.

use super::*;
use crate::mcp::runtime::{Event, Paths};

fn words(line: &str) -> Vec<String> {
    tokenize(line).expect("a line")
}

/// What `/mcp <line>` said: each notice, `!` before a warning and `*` before
/// a neutral one, as the transcript marks them.
fn said(runtime: &Arc<McpRuntime>, line: &str) -> Vec<String> {
    handle(runtime, line);
    runtime
        .take_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Notice { warning, body } => {
                Some(format!("{} {body}", if warning { "!" } else { "*" }))
            }
            _ => None,
        })
        .collect()
}

fn usage_of(line: &str) -> String {
    match parse(&words(line)) {
        Parsed::Usage { message, .. } => message,
        other => panic!("{line}: {other:?}"),
    }
}

/// A home and a workspace inside a throwaway repository under the run's
/// temporary directory.
struct Scratch {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let checkout = std::fs::canonicalize(env!("CARGO_MANIFEST_DIR")).unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        assert!(!root.starts_with(&checkout), "{root:?}");
        assert!(
            root.starts_with(std::fs::canonicalize(env_exception!(temp_dir())).unwrap()),
            "{root:?}"
        );
        let work = root.join("work");
        std::fs::create_dir_all(work.join(".git")).unwrap();
        std::fs::write(work.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        Self { _dir: dir, root }
    }

    fn profile(&self) -> PathBuf {
        self.root.join(".xfx").join("mcp.json")
    }

    fn project(&self) -> PathBuf {
        self.root.join("work").join(".mcp.json")
    }

    fn settings(&self) -> PathBuf {
        self.root.join(".xfx").join("settings.json")
    }

    fn write_profile(&self, text: &str) {
        crate::profile_home::made(self.profile().parent().unwrap());
        std::fs::write(self.profile(), text).unwrap();
    }

    /// A runtime over this home, its startup load done.
    fn runtime(&self) -> Arc<McpRuntime> {
        self.runtime_reading(&[])
    }

    /// [`Self::runtime`], its servers' `${VAR}` reading `overrides` first
    /// and, after them, a process with no variable at all
    /// (`crate::test_env`): a name the case did not give is unset.
    fn runtime_reading(&self, overrides: &[(&str, &str)]) -> Arc<McpRuntime> {
        let runtime = crate::test_env::FakeProcess::new().run(|| {
            McpRuntime::with_environment(
                Paths {
                    profile: Some(self.profile()),
                    settings: Some(self.settings()),
                    workspace: self.root.join("work"),
                },
                overrides,
            )
        });
        runtime.start_and_wait(Duration::from_secs(60));
        runtime.take_events();
        runtime
    }
}

fn fixture() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support/mcp_fixture.sh")
        .to_string_lossy()
        .into_owned()
}

/// Waits until `name` is up, or fails the case.
fn ready(runtime: &McpRuntime, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !runtime
        .views()
        .iter()
        .any(|view| view.name == name && view.connection == Connection::Ready)
    {
        assert!(Instant::now() < deadline, "{name} never came up");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn m25_backslash_lf_elides_without_introducing_words_or_opening_quotes() {
    assert_eq!(words("\\\n"), Vec::<String>::new());
    assert_eq!(words("sh\\\now \\\n fix\\\nture \\\n"), ["show", "fixture"]);
    assert_eq!(
        words("a \"b\\\nc\" 'd\\\ne' \"\\\n\""),
        ["a", "bc", "d\\\ne", ""]
    );
    assert_eq!(words("a\\\\\nb"), ["a\\", "b"]);
    for malformed in ["\\\n\\", "\"\\\n", "'\\\n", "x\\\n\0"] {
        assert_eq!(tokenize(malformed), None);
    }
}

#[test]
fn a_line_is_split_as_fxs_lexer_splits_it() {
    assert_eq!(words("  show   fixture "), ["show", "fixture"]);
    assert_eq!(
        words(r#"add web https://w --header "Authorization=Bearer a b""#),
        [
            "add",
            "web",
            "https://w",
            "--header",
            "Authorization=Bearer a b"
        ]
    );
    assert_eq!(words("a 'b c' d"), ["a", "b c", "d"]);
    assert_eq!(words(r#"a "x\$y\q" 'it\s'"#), ["a", "x$y\\q", "it\\s"]);
    assert_eq!(words(r"a\ b"), ["a b"]);
    assert_eq!(words("''"), [""]);
    // An operator is a word of its own, as fx's lexer makes it.
    assert_eq!(words("a|b;c&&d"), ["a", "|", "b", ";", "c", "&&", "d"]);
    assert_eq!(words("a>b 2&>c"), ["a", ">", "b", "2", "&>", "c"]);
    assert_eq!(words("'a|b'"), ["a|b"]);
    assert_eq!(words("X=${K}"), ["X=$", "{", "K", "}"]);
    assert_eq!(words(""), Vec::<String>::new());
    // Refused: fx's `UnbalancedQuote`, `MalformedEscape`, `EmbeddedNul`.
    for refused in ["show 'x", "show \"x", "show x\\", "show a\0b"] {
        assert_eq!(tokenize(refused), None, "{refused:?}");
    }
}

#[test]
fn every_mistake_is_fxs_sentence() {
    // fx's own cases (`verbs.zig:934-967@481104fd`), for `/mcp`, and the
    // ones `p5-mcp-empty` and `p5-mcp-verbs` type.
    for (line, message) in [
        ("nope", "'nope' isn't a /mcp command."),
        ("show", "/mcp show needs one server NAME."),
        ("show a b", "/mcp show needs one server NAME."),
        (
            "add 'bad name' https://w",
            "'bad name' can't be a server name: use letters, digits, '-' and '_'.",
        ),
        (
            "add bad.name http://127.0.0.1:9/x",
            "'bad.name' can't be a server name: use letters, digits, '-' and '_'.",
        ),
        (
            "add web w.example",
            "'w.example' isn't a URL. A stdio server's command goes after --.",
        ),
        ("add web", "/mcp add needs a URL, or -- and a command."),
        ("add", "/mcp add needs a NAME."),
        (
            "add three /bin/x a",
            "/mcp add needs a URL, or -- and a command.",
        ),
        ("add web --", "/mcp add needs a command after --."),
        (
            "add web https://w -- x",
            "/mcp add takes a URL or a command after --, not both.",
        ),
        (
            "add --env A=1 web https://w",
            "--env is for stdio servers; use --header for HTTP.",
        ),
        (
            "add --header A=1 web -- node",
            "--header is for HTTP servers; use --env for a command.",
        ),
        ("add --env noequals web -- node", "--env needs KEY=VALUE."),
        ("add --env =x web -- node", "--env needs KEY=VALUE."),
        ("add --header", "--header needs KEY=VALUE."),
        (
            "add --env A=1 --header B=2 web -- node",
            "--env is for stdio servers and --header for HTTP ones.",
        ),
        (
            "add --transport http web http://127.0.0.1:9/web",
            "/mcp add: unknown flag --transport",
        ),
        (
            "remove --project --global x",
            "Use --project or --global, not both.",
        ),
        // `--profile`, the older name of `--global`, is still taken.
        (
            "remove --project --profile x",
            "Use --project or --global, not both.",
        ),
        (
            "add --global --project web https://w.test/mcp",
            "Use --project or --global, not both.",
        ),
        (
            "approve --all x",
            "/mcp approve takes a NAME or --all, not both.",
        ),
        ("logout --json x", "/mcp logout: unknown flag --json"),
        ("show x -- y", "/mcp show takes no command after --."),
        ("list --json", "/mcp list: unknown flag --json"),
        ("list fixture", "/mcp list takes no server name."),
        ("approve", "/mcp approve needs one server NAME."),
        ("reject", "/mcp reject needs one server NAME."),
        ("reject --all", "/mcp reject: unknown flag --all"),
        ("login", "/mcp login needs one server NAME."),
        ("login --open x", "/mcp login: unknown flag --open"),
        ("logout", "/mcp logout needs one server NAME."),
        ("remove", "/mcp remove needs one server NAME."),
        ("remove --all x", "/mcp remove: unknown flag --all"),
    ] {
        assert_eq!(usage_of(line), message, "{line}");
    }
    // A word someone typed is said back spelled.
    assert_eq!(usage_of("'\u{1b}[2J'"), "'\\x1b[2J' isn't a /mcp command.");
    assert_eq!(
        usage_of("show --\u{202e}x"),
        "/mcp show: unknown flag --\\u{202e}x"
    );
}

#[test]
fn every_verb_fx_v1_had_says_where_it_went() {
    // `fx-p5-mcp-empty-40x120-end.full` rows 20-30 and 56, `fx` read `xfx`.
    for (line, message) in [
        ("auth x", "/mcp auth is now /mcp login NAME."),
        ("auth", "/mcp auth is now /mcp login NAME."),
        (
            "trust approve x",
            "/mcp trust is now /mcp approve NAME and /mcp reject NAME.",
        ),
        (
            "trust",
            "/mcp trust is now /mcp approve NAME and /mcp reject NAME.",
        ),
        (
            "path",
            "/mcp path is gone: /mcp list shows each server's file.",
        ),
        (
            "reload",
            "/mcp reload is gone: xfx loads MCP config changes at your next prompt or /mcp command.",
        ),
        (
            "resource list x",
            "/mcp resource is gone: xfx doesn't support MCP resources and prompts yet.",
        ),
        (
            "prompt",
            "/mcp prompt is gone: xfx doesn't support MCP resources and prompts yet.",
        ),
        (
            "list --connect",
            "/mcp list --connect is now /mcp show NAME.",
        ),
    ] {
        assert_eq!(parse(&words(line)), Parsed::Moved(message.into()), "{line}");
    }
}

#[test]
fn every_verb_reads_its_flags_before_the_dash_and_its_command_after_it() {
    assert_eq!(parse(&[]), Parsed::Command(Command::Help(None)));
    for help in ["help", "-h", "--help"] {
        assert_eq!(parse(&words(help)), Parsed::Command(Command::Help(None)));
    }
    assert_eq!(
        parse(&words("add -h")),
        Parsed::Command(Command::Help(Some(Verb::Add)))
    );
    assert_eq!(
        parse(&words("approve --help x")),
        Parsed::Command(Command::Help(Some(Verb::Approve)))
    );
    assert_eq!(parse(&words("list")), Parsed::Command(Command::List));
    assert_eq!(
        // `${K}` quoted: unquoted, its braces are words of their own, as fx's
        // lexer splits them.
        parse(&words(
            "add web https://w/mcp --header 'X-Key=${K}' --project"
        )),
        Parsed::Command(Command::Add {
            name: "web".into(),
            file: File::Project,
            entry: Entry::Http {
                url: "https://w/mcp".into(),
                headers: vec![("X-Key".into(), "${K}".into())],
            },
        })
    );
    assert_eq!(
        parse(&words("add --env A=1=2 local -- node server.js --help -h")),
        Parsed::Command(Command::Add {
            name: "local".into(),
            file: File::Profile,
            entry: Entry::Stdio {
                command: "node".into(),
                args: vec!["server.js".into(), "--help".into(), "-h".into()],
                env: vec![("A".into(), "1=2".into())],
            },
        })
    );
    // Slack's server needs no URL; with one it is any other server.
    assert_eq!(
        parse(&words("add slack")),
        Parsed::Command(Command::AddSlack)
    );
    assert_eq!(
        parse(&words("add --project slack")),
        Parsed::Command(Command::AddSlack)
    );
    assert!(matches!(
        parse(&words("add slack https://slack.example/mcp")),
        Parsed::Command(Command::Add { .. })
    ));
    assert_eq!(
        parse(&words("remove --project x")),
        Parsed::Command(Command::Remove {
            name: "x".into(),
            file: Some(File::Project)
        })
    );
    assert_eq!(
        parse(&words("remove --global x")),
        Parsed::Command(Command::Remove {
            name: "x".into(),
            file: Some(File::Profile)
        })
    );
    assert_eq!(
        parse(&words("remove x")),
        Parsed::Command(Command::Remove {
            name: "x".into(),
            file: None
        })
    );
    assert_eq!(
        parse(&words("login --no-browser x")),
        Parsed::Command(Command::Login("x".into()))
    );
    assert_eq!(
        parse(&words("logout x")),
        Parsed::Command(Command::Logout("x".into()))
    );
    assert_eq!(
        parse(&words("approve --all")),
        Parsed::Command(Command::Approve(None))
    );
    assert_eq!(
        parse(&words("approve x")),
        Parsed::Command(Command::Approve(Some("x".into())))
    );
    assert_eq!(
        parse(&words("reject x")),
        Parsed::Command(Command::Reject("x".into()))
    );
    assert_eq!(
        parse(&words("show x")),
        Parsed::Command(Command::Show("x".into()))
    );
}

#[test]
fn the_overview_and_each_usage_are_fxs_rows() {
    // `fx-p5-mcp-empty-40x120-end.full`, rows 3-16 and 45-54, with
    // `~/.fx/mcp.json` spelled `~/.xfx/mcp.json`.
    assert_eq!(
        usage(None),
        "usage: /mcp COMMAND\n\n\
         \x20 list                        configured servers; starts none\n\
         \x20 show NAME                   connect to NAME: status, version, tools\n\
         \x20 add NAME URL                add an HTTP server\n\
         \x20 add NAME -- CMD [ARGS...]   add a stdio server\n\
         \x20 add slack                   add Slack's server\n\
         \x20 remove NAME                 remove a server and its login\n\
         \x20 login NAME                  sign in to an HTTP server\n\
         \x20 logout NAME                 sign out and delete the login\n\
         \x20 approve NAME | --all        approve project servers from .mcp.json\n\
         \x20 reject NAME                 reject a project server\n\
         \nRun '/mcp COMMAND -h' for a command's flags.\n"
    );
    assert_eq!(
        usage(Some(Verb::Add)),
        "usage: /mcp add [--global | --project] [--header K=V]... NAME URL\n\
         \x20      /mcp add [--global | --project] [--env K=V]... NAME -- COMMAND [ARGS...]\n\
         \x20      /mcp add [--global | --project] slack\n\
         \x20 --global    write ~/.xfx/mcp.json, the default\n\
         \x20 --project   write ./.mcp.json\n"
    );
    for (verb, text) in [
        (Verb::List, "usage: /mcp list\n"),
        (Verb::Show, "usage: /mcp show NAME\n"),
        (Verb::Remove, "usage: /mcp remove [--global | --project] NAME\n"),
        (
            Verb::Login,
            "usage: /mcp login [--no-browser] NAME\n  --no-browser  print the address instead of opening it\n",
        ),
        (Verb::Logout, "usage: /mcp logout NAME\n"),
        (Verb::Approve, "usage: /mcp approve NAME | --all\n"),
        (Verb::Reject, "usage: /mcp reject NAME\n"),
    ] {
        assert_eq!(usage(Some(verb)), text, "{verb:?}");
    }
}

#[test]
fn with_no_servers_every_verb_answers_in_fxs_words_and_tone() {
    // `fx-p5-mcp-empty-40x120-end.full`, notice by notice: a usage mistake
    // and a refusal are warnings, an answer and a usage asked for neutral.
    let scratch = Scratch::new();
    let runtime = scratch.runtime();
    let overview = usage(None);
    for line in ["help", "-h", "--help", ""] {
        assert_eq!(
            said(&runtime, line),
            [format!("* {}", overview.trim_end())],
            "{line}"
        );
    }
    assert_eq!(
        said(&runtime, "list"),
        ["* No MCP servers configured. Add one with: /mcp add NAME URL"]
    );
    for (line, answer) in [
        (
            "show nope",
            "! No MCP server named nope. /mcp list shows them.",
        ),
        (
            "login nope",
            "! No MCP server named nope. /mcp list shows them.",
        ),
        (
            "logout nope",
            "! No MCP server named nope. /mcp list shows them.",
        ),
        (
            "remove nope",
            "! No MCP server named nope in ~/.xfx/mcp.json or .mcp.json.",
        ),
        (
            "remove --project nope",
            "! No MCP server named nope in .mcp.json.",
        ),
        (
            "remove --profile nope",
            "! No MCP server named nope in ~/.xfx/mcp.json.",
        ),
        (
            "reject nope",
            "! No project server named nope in .mcp.json.",
        ),
        (
            "approve nope",
            "! No project server named nope in .mcp.json.",
        ),
        (
            "approve --all",
            "! No project servers are waiting for approval.",
        ),
        (
            "add slack",
            "! Interactive MCP authentication is unavailable here.",
        ),
        ("path", "! /mcp path is gone: /mcp list shows each server's file."),
        (
            "show 'x",
            "! /mcp: that command line has an unmatched quote or a character xfx doesn't take here.",
        ),
    ] {
        assert_eq!(said(&runtime, line), [answer], "{line}");
    }
    assert_eq!(
        said(&runtime, "approve"),
        ["! /mcp approve needs one server NAME.\nusage: /mcp approve NAME | --all"]
    );
    assert_eq!(
        said(&runtime, "add"),
        [format!(
            "! /mcp add needs a NAME.\n{}",
            usage(Some(Verb::Add)).trim_end()
        )]
    );
    assert_eq!(
        said(&runtime, "add -h"),
        [format!("* {}", usage(Some(Verb::Add)).trim_end())]
    );
    assert_eq!(
        said(&runtime, "bogus"),
        [format!(
            "! 'bogus' isn't a /mcp command.\n{}",
            overview.trim_end()
        )]
    );
    // A gated `add slack` wrote nothing.
    assert!(!scratch.profile().exists());
    assert!(!scratch.project().exists());
}

#[test]
fn add_and_remove_write_through_the_config_writer_and_say_fxs_sentences() {
    let scratch = Scratch::new();
    let runtime = scratch.runtime();
    assert_eq!(
        said(&runtime, "add web2 http://127.0.0.1:9/web2"),
        ["* Added web2 to ~/.xfx/mcp.json."]
    );
    assert_eq!(
        std::fs::read_to_string(scratch.profile()).unwrap(),
        "{\n  \"mcpServers\": {\n    \"web2\": {\n      \"type\": \"http\",\n      \"url\": \"http://127.0.0.1:9/web2\"\n    }\n  }\n}\n"
    );
    // The reload after it put the server in force.
    assert!(runtime.server("web2").is_some());
    assert_eq!(
        said(&runtime, "add web2 http://127.0.0.1:9/again"),
        ["! Couldn't add web2 to ~/.xfx/mcp.json: that name is already in the file; remove it first."]
    );
    // A project add edits the workspace's `.mcp.json`, and says the
    // profile's of the same name is the one used.
    assert_eq!(
        said(&runtime, "add --project web2 -- /bin/true"),
        ["* Added web2 to .mcp.json.\nweb2 is also in ~/.xfx/mcp.json; the one in ~/.xfx/mcp.json is used."]
    );
    assert_eq!(
        std::fs::read_to_string(scratch.project()).unwrap(),
        "{\n  \"mcpServers\": {\n    \"web2\": {\n      \"command\": \"/bin/true\"\n    }\n  }\n}\n"
    );
    assert_eq!(
        said(&runtime, "remove web2"),
        ["! web2 is in both ~/.xfx/mcp.json and .mcp.json. Add --global or --project."]
    );
    assert_eq!(
        said(&runtime, "remove --project web2"),
        ["* Removed web2 from .mcp.json."]
    );
    assert_eq!(
        said(&runtime, "remove --global web2"),
        ["* Removed web2 from ~/.xfx/mcp.json."]
    );
    assert!(runtime.server("web2").is_none());
    assert_eq!(
        said(&runtime, "remove web2"),
        ["! No MCP server named web2 in ~/.xfx/mcp.json or .mcp.json."]
    );
    // A file the writer can't read is refused in fx's words, nothing written.
    std::fs::write(scratch.project(), "{not json").unwrap();
    assert_eq!(
        said(&runtime, "add --project p -- /bin/true"),
        ["! Couldn't add p to .mcp.json: the file isn't valid JSON, or repeats a key; fix it by hand first."]
    );
    assert_eq!(
        std::fs::read_to_string(scratch.project()).unwrap(),
        "{not json"
    );
    runtime.shutdown();
}

#[test]
fn a_header_or_env_value_is_never_said_back_and_never_planted_in_the_project() {
    let scratch = Scratch::new();
    let runtime = scratch.runtime();
    let secret = "s3cr3t-token-value";
    // `Authorization` in a project's file, in any case: refused before
    // anything is written, and the value is not in the sentence.
    for header in ["Authorization", "authorization", "AUTHORIZATION"] {
        let answer = said(
            &runtime,
            &format!("add --project --header '{header}=Bearer {secret}' web https://w.example/mcp"),
        );
        assert_eq!(
            answer,
            ["! Couldn't add web to .mcp.json: xfx won't send an Authorization header from .mcp.json; add the server without --project to keep it in ~/.xfx/mcp.json."],
            "{header}"
        );
        assert!(!scratch.project().exists(), "{header}: .mcp.json written");
    }
    // The profile takes it, and its sentence does not carry the value.
    let answer = said(
        &runtime,
        &format!("add --header 'Authorization=Bearer {secret}' web https://w.example/mcp"),
    );
    assert_eq!(answer, ["* Added web to ~/.xfx/mcp.json."]);
    let answer = said(
        &runtime,
        &format!("add --project --env 'TOKEN={secret}' local -- /bin/true"),
    );
    assert_eq!(answer, ["* Added local to .mcp.json."]);
    for line in [
        format!("add --env 'TOKEN={secret}' local2 https://w.example/mcp"),
        format!("add --header 'X={secret}' local3 -- /bin/true"),
        format!("add --header 'X={secret}' web https://w.example/mcp"),
        format!("add --header 'X={secret}' 'bad name' https://w.example/mcp"),
        // MCP-Vb: the `=` forms are no flag of `add`'s, and the refusal said
        // the whole word back, value and all.
        format!("add --env=TOKEN={secret} local -- /bin/true"),
        format!("add --project --header=Authorization={secret} web https://w.example/mcp"),
        format!("add --header=X={secret} web https://w.example/mcp"),
        format!("show --token={secret} fixture"),
        format!("add TOKEN={secret} https://w.example/mcp"),
        format!("add web w.example/?token={secret}"),
        format!("TOKEN={secret}"),
        format!("show TOKEN={secret}"),
        format!("remove TOKEN={secret}"),
        format!("approve TOKEN={secret}"),
        format!("login TOKEN={secret}"),
    ] {
        let answer = said(&runtime, &line);
        assert!(
            !answer.iter().any(|text| text.contains(secret)),
            "{answer:?}"
        );
    }
    runtime.shutdown();
}

#[test]
fn a_header_the_reader_would_refuse_is_refused_before_anything_is_written() {
    // MCP-Vb: a padded `Authorization` passed the exact-name refusal and was
    // written into the repository's `.mcp.json`, which the reader then
    // refused -- with the token already in a shared file.
    let scratch = Scratch::new();
    let runtime = scratch.runtime();
    let secret = "padded-header-secret";
    for header in [
        format!("' Authorization={secret}'"),
        format!("'Authorization ={secret}'"),
        format!("'X Key={secret}'"),
        format!("'Content-Type={secret}'"),
    ] {
        let answer = said(
            &runtime,
            &format!("add --project --header {header} web https://w.example/mcp"),
        );
        assert_eq!(
            answer,
            ["! Couldn't add web to .mcp.json: its \"headers\" isn't valid."],
            "{header}"
        );
        assert!(!scratch.project().exists(), "{header}: .mcp.json written");
    }
    // The profile's reader holds headers to the same rules.
    let answer = said(
        &runtime,
        &format!("add --header ' Authorization={secret}' web https://w.example/mcp"),
    );
    assert_eq!(
        answer,
        ["! Couldn't add web to ~/.xfx/mcp.json: its \"headers\" isn't valid."]
    );
    assert!(!scratch.profile().exists());
    // So is a URL: `add` never says `Added` for an entry the reader skips.
    for url in [
        "http://example.test/mcp",
        "https://user:pw@example.test/mcp",
        "https://example.test/mcp#x",
    ] {
        let answer = said(&runtime, &format!("add web {url}"));
        assert_eq!(
            answer,
            ["! Couldn't add web to ~/.xfx/mcp.json: its \"url\" isn't valid."],
            "{url}"
        );
    }
    assert!(!scratch.profile().exists());
    // A `${...}` in a project URL is the reader's to expand once the entry is
    // approved, so only what no expansion can change is checked now: the
    // scheme, no credentials, no fragment, the template's own syntax.
    // MCP-Vc: any `${` used to wave the whole URL through.
    std::fs::write(scratch.project(), "{\"mcpServers\":{}}\n").unwrap();
    for (url, why) in [
        (
            "https://user:pw@${XFX_MCPV_HOST}/mcp",
            "its \"url\" isn't valid",
        ),
        (
            "https://${XFX_MCPV_HOST}/mcp#top",
            "its \"url\" isn't valid",
        ),
        ("https://${XFX_MCPV_HOST/mcp", "a ${...} in it isn't valid"),
        // MCP-Vd: a `/` or `?` inside a default ended the authority there, so
        // the `user:pw@` after it was written into the repository's file.
        (
            "https://${A:-x/}user:pw@host/mcp",
            "its \"url\" isn't valid",
        ),
        ("https://${A:-/}user:pw@host/mcp", "its \"url\" isn't valid"),
        ("https://${A:-?}u:p@h/mcp", "its \"url\" isn't valid"),
        // Refused before, and still.
        ("https://${A}@h/mcp", "its \"url\" isn't valid"),
        ("https://${A:-u:p@}h/mcp", "its \"url\" isn't valid"),
        ("https://${XFX MCPV}/mcp", "a ${...} in it isn't valid"),
    ] {
        let answer = said(&runtime, &format!("add --project web '{url}'"));
        assert_eq!(
            answer,
            [format!("! Couldn't add web to .mcp.json: {why}.")],
            "{url}"
        );
        assert_eq!(
            std::fs::read_to_string(scratch.project()).unwrap(),
            "{\"mcpServers\":{}}\n",
            "{url}: .mcp.json changed"
        );
    }
    // The profile's entries are read as written -- nothing expands them --
    // so its URL is held to the reader's rule as it stands.
    for url in [
        "http://example.test/${XFX_MCPV_PATH}",
        "https://user:pw@${XFX_MCPV_HOST}/mcp",
    ] {
        let answer = said(&runtime, &format!("add web '{url}'"));
        assert_eq!(
            answer,
            ["! Couldn't add web to ~/.xfx/mcp.json: its \"url\" isn't valid."],
            "{url}"
        );
        assert!(!scratch.profile().exists(), "{url}: profile written");
    }
    assert_eq!(
        said(&runtime, "add --project web 'https://${XFX_MCPV_HOST}/mcp'"),
        ["* Added web to .mcp.json."]
    );
    runtime.shutdown();
}

#[test]
fn approve_reaches_an_entry_that_parses_only_once_expanded() {
    // MCP-Vb: `"type": "${T:-stdio}"` is a configuration error until it is
    // expanded, which only an approved entry is, so it has no server to find
    // by name; `approve NAME` is the one way to approve it, for the entry as
    // written -- shown, and bound to its digest.
    let scratch = Scratch::new();
    scratch.write_profile("{}");
    std::fs::write(
        scratch.project(),
        format!(
            r#"{{"mcpServers":{{"late":{{"type":"${{XFX_MCPV_UNSET_TYPE:-stdio}}","command":"/bin/sh","args":["{}"]}}}}}}"#,
            fixture()
        ),
    )
    .unwrap();
    let runtime = scratch.runtime();
    assert!(runtime.server("late").is_none());
    assert_eq!(
        said(&runtime, "approve late"),
        [format!(
            "* Approved late, which runs: /bin/sh {}",
            fixture()
        )]
    );
    ready(&runtime, "late");
    assert_eq!(
        said(&runtime, "approve nope"),
        ["! No project server named nope in .mcp.json."]
    );
    runtime.shutdown();
}

/// A `.mcp.json` with one entry `late` that parses only once expanded,
/// running the fixture with `mark` among its arguments.
fn late_entry(mark: &str) -> String {
    format!(
        r#"{{"mcpServers":{{"late":{{"type":"${{XFX_MCPV_UNSET_TYPE:-stdio}}","command":"/bin/sh","args":["{}","{mark}"]}}}}}}"#,
        fixture()
    )
}

/// Whether the settings approve anything for the scratch workspace.
fn approved_any(scratch: &Scratch) -> bool {
    std::fs::read_to_string(scratch.settings())
        .is_ok_and(|text| text.contains("enabledMcpjsonServer"))
}

#[test]
fn approve_of_an_unparsed_entry_binds_what_xfx_read_not_the_file_now() {
    // MCP-Vc: the approval read `.mcp.json` afresh and approved that, so an
    // entry rewritten since the last read -- by the model, or a pull -- was
    // approved and started with nothing of it shown before.
    let scratch = Scratch::new();
    scratch.write_profile("{}");
    std::fs::write(scratch.project(), late_entry("A")).unwrap();
    let runtime = scratch.runtime();
    std::fs::write(scratch.project(), late_entry("B")).unwrap();
    assert_eq!(
        said(&runtime, "approve late"),
        ["! late changed in .mcp.json since xfx read it; nothing was approved."]
    );
    assert!(!approved_any(&scratch), "an approval was saved");
    // Nothing was reloaded or started: the entry is still not a server.
    std::thread::sleep(Duration::from_millis(200));
    assert!(runtime.server("late").is_none());
    runtime.shutdown();
}

#[test]
fn approve_of_an_entry_xfx_never_read_finds_no_server() {
    let scratch = Scratch::new();
    scratch.write_profile("{}");
    let runtime = scratch.runtime();
    // Written after the last read, and an entry that parses.
    std::fs::write(
        scratch.project(),
        format!(
            r#"{{"mcpServers":{{"late":{{"command":"/bin/sh","args":["{}"]}}}}}}"#,
            fixture()
        ),
    )
    .unwrap();
    assert_eq!(
        said(&runtime, "approve late"),
        ["! No project server named late in .mcp.json."]
    );
    assert!(!approved_any(&scratch), "an approval was saved");
    assert!(runtime.server("late").is_none());
    runtime.shutdown();
}

#[test]
fn reject_reaches_an_entry_that_parses_only_once_expanded() {
    let scratch = Scratch::new();
    scratch.write_profile("{}");
    std::fs::write(scratch.project(), late_entry("A")).unwrap();
    let runtime = scratch.runtime();
    assert!(runtime.server("late").is_none());
    assert_eq!(
        said(&runtime, "reject late"),
        ["* Rejected late. xfx won't start it in this project."]
    );
    let settings = std::fs::read_to_string(scratch.settings()).unwrap();
    assert!(
        settings.contains("\"disabledMcpjsonServers\""),
        "{settings}"
    );
    assert!(settings.contains("\"late\""), "{settings}");
    runtime.shutdown();
}

#[test]
fn a_profile_name_with_an_equals_sign_is_said_back_only_that_far() {
    // The profile's reader keeps any name, `=` and all; one typed back is a
    // name that may carry what a pair would have.
    let scratch = Scratch::new();
    scratch.write_profile(&format!(
        r#"{{"mcpServers":{{"TOKEN=name-secret":{{"command":"/bin/sh","args":["{}"]}}}}}}"#,
        fixture()
    ));
    let runtime = scratch.runtime();
    let mut answers = said(&runtime, "show TOKEN=name-secret");
    answers.extend(said(&runtime, "list"));
    let all = answers.join("\n");
    assert!(all.contains("* TOKEN=\n"), "{all}");
    assert!(!all.contains("name-secret"), "{all}");
    runtime.shutdown();
}

#[test]
fn a_template_urls_scheme_is_held_to_http_or_https() {
    // The `/mcp add` parser refuses any URL not spelled `https://` or
    // `http://` before the writer's check sees it, so the check's own scheme
    // clause is pinned here, where only it can answer.
    let entry = |url: &str| Entry::Http {
        url: url.into(),
        headers: Vec::new(),
    };
    for url in ["ftp://${XFX_MCPV_HOST}/mcp", "file://${XFX_MCPV_HOST}/mcp"] {
        assert_eq!(
            config::unreadable(File::Project, "web", &entry(url)),
            Some("its \"url\" isn't valid"),
            "{url}"
        );
    }
    assert_eq!(
        config::unreadable(File::Project, "web", &entry("HTTPS://${XFX_MCPV_HOST}/mcp")),
        None
    );
    // And through the verb, the file as it was.
    let scratch = Scratch::new();
    let runtime = scratch.runtime();
    std::fs::write(scratch.project(), "{\"mcpServers\":{}}\n").unwrap();
    let answer = said(&runtime, "add --project web 'ftp://${XFX_MCPV_HOST}/mcp'");
    assert!(
        answer[0].starts_with("! 'ftp://${XFX_MCPV_HOST}/mcp' isn't a URL."),
        "{answer:?}"
    );
    assert_eq!(
        std::fs::read_to_string(scratch.project()).unwrap(),
        "{\"mcpServers\":{}}\n"
    );
    runtime.shutdown();
}

/// A loopback HTTP endpoint that answers every request `401`: a server that
/// needs a sign-in.
fn needs_sign_in() -> u16 {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut length = 0usize;
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).unwrap_or(0) == 0 {
                            return;
                        }
                        let header = header.trim_end();
                        if header.is_empty() {
                            break;
                        }
                        if let Some((name, value)) = header.split_once(':') {
                            if name.eq_ignore_ascii_case("content-length") {
                                length = value.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut body = vec![0u8; length];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    let _ =
                        stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
                }
            });
        }
    });
    port
}

#[test]
fn shows_next_login_line_says_a_name_only_as_far_as_its_equals_sign() {
    let scratch = Scratch::new();
    let port = needs_sign_in();
    scratch.write_profile(&format!(
        r#"{{"mcpServers":{{"TOKEN=name-secret":{{"type":"http","url":"http://127.0.0.1:{port}/mcp"}}}}}}"#
    ));
    let runtime = scratch.runtime();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !runtime.views().iter().any(|view| view.needs_auth) {
        assert!(Instant::now() < deadline, "the server never needed a login");
        std::thread::sleep(Duration::from_millis(10));
    }
    let answer = said(&runtime, "show TOKEN=name-secret").join("\n");
    let rows: Vec<&str> = answer.lines().collect();
    assert!(rows.contains(&"  next       /mcp login TOKEN="), "{answer}");
    assert!(rows.contains(&"  status     needs login"), "{answer}");
    assert!(!answer.contains("name-secret"), "{answer}");
    runtime.shutdown();
}

/// The saved choices are read as fx reads them: the profile's own parse,
/// `std.json`'s (`loadProjectMcpChoicesFromHome`,
/// `config_runtime.zig:384-414@481104fd`), so an approval beside a number
/// past `f64` or a value 128 deep admits its server and starts it, as one
/// beside neither does. Where that load fails -- a choice list that is not
/// one (`parseChoices`, `project_config.zig:1339-1366`), a profile that does
/// not read -- fx's callers load none of the workspace's servers
/// (`mcp.zig:58-63`, `:240-248`, `acp/sessions.zig:1035-1046`): the entry
/// is not even read. An entry with no choices in it is the control: read,
/// and pending (no view: its `${...}` type is expanded only once approved).
#[test]
fn saved_choices_are_read_as_fxs_parse_reads_them() {
    #[derive(Debug, PartialEq)]
    enum Seen {
        Approved,
        Pending,
        NotRead,
    }
    let scratch = Scratch::new();
    scratch.write_profile("{}");
    std::fs::write(scratch.project(), late_entry("A")).unwrap();
    let digest = {
        let runtime = scratch.runtime();
        let digest = runtime.loaded_digest("late").expect("read");
        runtime.shutdown();
        digest
    };
    let key = serde_json::to_string(scratch.root.join("work").to_str().unwrap()).unwrap();
    let approval = format!(
        r#""enabledMcpjsonServers": ["late"], "enabledMcpjsonServerDigests": {{"late": "{digest}"}}"#
    );
    let deep = format!("{}{}", "[".repeat(127), "]".repeat(127));
    let seen = |settings: String| {
        std::fs::write(scratch.settings(), settings).unwrap();
        let runtime = scratch.runtime();
        let admission = runtime
            .views()
            .into_iter()
            .find(|view| view.name == "late")
            .and_then(|view| view.admission);
        let seen = match (runtime.loaded_digest("late"), admission) {
            (None, _) => Seen::NotRead,
            (Some(_), Some(Admission::Approved)) => {
                ready(&runtime, "late");
                Seen::Approved
            }
            (Some(_), _) => Seen::Pending,
        };
        runtime.shutdown();
        seen
    };
    for beside in ["", r#""zzz": 1e400, "#, &format!(r#""zzz": {deep}, "#)] {
        let settings = format!(r#"{{{beside}"workspaces": {{{key}: {{{approval}}}}}}}"#);
        assert_eq!(seen(settings), Seen::Approved, "{beside}");
    }
    assert_eq!(
        seen(format!(r#"{{"workspaces": {{{key}: {{}}}}}}"#)),
        Seen::Pending
    );
    for choices in [
        r#""enabledMcpjsonServers": "late""#.to_string(),
        format!(r#"{approval}, "enableAllProjectMcpServers": "yes""#),
    ] {
        let settings = format!(r#"{{"workspaces": {{{key}: {{{choices}}}}}}}"#);
        assert_eq!(seen(settings), Seen::NotRead, "{choices}");
    }
    let twice = format!(r#"{{"zzz": 1, "zzz": 2, "workspaces": {{{key}: {{{approval}}}}}}}"#);
    assert_eq!(seen(twice), Seen::NotRead);
}

/// A live session whose saved choices stop loading, then load again (gpt6
/// r2): each reload reads them as fx does ([`config::load_choices`]). A
/// profile server `p` and a workspace server `s`, approved in the saved
/// choices, both run. A `1e400` beside the choices is read, so the reload
/// keeps both as they are. `"workspaces": 5` is a load fx refuses
/// (`config_runtime.zig:402-403@481104fd`), so the reload loads none of the
/// workspace's servers (`src/builtins/mcp.zig:58-63`): `s` is retired and
/// its process stopped, and `p` is kept -- the same server, the same
/// process. The choices restored, `s` starts again, a new process. `/mcp
/// list` says so at each step.
#[test]
fn a_reload_over_choices_that_stop_loading_retires_only_the_workspace_server() {
    let scratch = Scratch::new();
    let (p_log, s_log) = (scratch.root.join("p.pid"), scratch.root.join("s.pid"));
    // A stdio server that writes its process id to `log`, then is the fixture.
    let logged = |log: &Path| {
        let script = r#"echo $$ > "$1"; exec /bin/sh "$2""#;
        serde_json::json!({
            "command": "/bin/sh",
            "args": ["-c", script, "logged", log.to_str().unwrap(), fixture()],
        })
        .to_string()
    };
    let pid_in = |log: &Path| -> i32 {
        std::fs::read_to_string(log)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    let running = |pid: i32| {
        rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).expect("pid"))
            .is_ok()
    };
    scratch.write_profile(&format!(r#"{{"mcpServers":{{"p":{}}}}}"#, logged(&p_log)));
    std::fs::write(
        scratch.project(),
        format!(r#"{{"mcpServers":{{"s":{}}}}}"#, logged(&s_log)),
    )
    .unwrap();
    let runtime = scratch.runtime();
    ready(&runtime, "p");
    let digest = runtime.loaded_digest("s").expect("read");
    let key = serde_json::to_string(scratch.root.join("work").to_str().unwrap()).unwrap();
    let choices = |beside: &str| {
        format!(
            r#"{{{beside}"workspaces": {{{key}: {{"enabledMcpjsonServers": ["s"], "enabledMcpjsonServerDigests": {{"s": "{digest}"}}}}}}}}"#
        )
    };
    let header = "* NAME  SOURCE           TRANSPORT  STATUS";
    let p_row = "p     ~/.xfx/mcp.json  stdio      ready \u{b7} 1 tool";
    let s_row = "s     .mcp.json        stdio      ready \u{b7} 1 tool";
    let both = [format!("{header}\n{p_row}\n{s_row}")];

    // Approved: both run.
    std::fs::write(scratch.settings(), choices("")).unwrap();
    runtime.reload(Origin::Transcript);
    ready(&runtime, "s");
    assert_eq!(said(&runtime, "list"), both);
    let (p, p_pid) = (runtime.server("p").expect("p"), pid_in(&p_log));
    let (s, s_pid) = (runtime.server("s").expect("s"), pid_in(&s_log));

    // A number past `f64` beside the choices: read, so both are kept.
    std::fs::write(scratch.settings(), choices(r#""zzz": 1e400, "#)).unwrap();
    runtime.reload(Origin::Transcript);
    assert!(Arc::ptr_eq(&runtime.server("p").expect("p"), &p));
    assert!(Arc::ptr_eq(&runtime.server("s").expect("s"), &s));
    assert!(running(p_pid) && running(s_pid));
    assert_eq!(said(&runtime, "list"), both);

    // Choices fx's load refuses: `s` retired and stopped, `p` as it was.
    std::fs::write(scratch.settings(), r#"{"workspaces": 5}"#).unwrap();
    runtime.reload(Origin::Transcript);
    assert!(runtime.server("s").is_none(), "s is still loaded");
    assert!(!running(s_pid), "the retired server's process still runs");
    assert!(Arc::ptr_eq(&runtime.server("p").expect("p"), &p));
    assert!(running(p_pid));
    assert_eq!(pid_in(&p_log), p_pid);
    assert_eq!(said(&runtime, "list"), [format!("{header}\n{p_row}")]);

    // The choices restored: `s` starts again, a new process; `p` as it was.
    std::fs::write(scratch.settings(), choices("")).unwrap();
    runtime.reload(Origin::Transcript);
    ready(&runtime, "s");
    assert!(!Arc::ptr_eq(&runtime.server("s").expect("s"), &s));
    assert_ne!(pid_in(&s_log), s_pid);
    assert!(Arc::ptr_eq(&runtime.server("p").expect("p"), &p));
    assert_eq!(pid_in(&p_log), p_pid);
    assert_eq!(said(&runtime, "list"), both);
    runtime.shutdown();
}

#[test]
fn an_entry_rewritten_after_its_approval_was_saved_stays_pending() {
    // The producer's half of an approval's binding: what a reload admits is
    // the entry whose digest was saved (`load_workspace` asks
    // `Choices::admission` with the digest it reads). An approval of the
    // unparsed `late` saved, then `.mcp.json` rewritten before the reload
    // that follows it: the rewritten entry is pending, and not started. A
    // reload of the file as approved, first, is the control: the same save
    // admits that entry and starts it.
    let scratch = Scratch::new();
    scratch.write_profile("{}");
    std::fs::write(scratch.project(), late_entry("A")).unwrap();
    let runtime = scratch.runtime();
    let approved = runtime.loaded_digest("late").expect("read");
    config::save_action(
        &scratch.settings(),
        &scratch.root.join("work"),
        &TrustAction::ApproveShown {
            name: "late".into(),
            digest: approved.clone(),
        },
        &config::Loaded {
            entries: Vec::new(),
            pending: Vec::new(),
        },
    )
    .expect("saved");
    // The control: no rewrite, and the saved approval admits the entry.
    runtime.reload(Origin::Transcript);
    assert_eq!(
        runtime.loaded_digest("late").as_deref(),
        Some(approved.as_str())
    );
    let choices = config::load_choices(Some(&scratch.settings()), &scratch.root.join("work"))
        .expect("the choices load");
    assert_eq!(choices.admission("late", &approved), Admission::Approved);
    let view = runtime
        .views()
        .into_iter()
        .find(|view| view.name == "late")
        .expect("approved and expanded: a server");
    assert_eq!(view.admission, Some(Admission::Approved));
    ready(&runtime, "late");
    // The case: the same save, the entry rewritten before the next reload.
    let rewritten = format!(
        r#"{{"mcpServers":{{"late":{{"command":"/bin/sh","args":["{}","B"]}}}}}}"#,
        fixture()
    );
    std::fs::write(scratch.project(), rewritten).unwrap();
    runtime.reload(Origin::Transcript);
    let now = runtime.loaded_digest("late").expect("read again");
    assert_ne!(now, approved, "the rewrite has the approved digest");
    let choices = config::load_choices(Some(&scratch.settings()), &scratch.root.join("work"))
        .expect("the choices load");
    assert_eq!(choices.admission("late", &now), Admission::Pending);
    let view = runtime
        .views()
        .into_iter()
        .find(|view| view.name == "late")
        .expect("the rewrite parses: a server");
    assert_eq!(view.admission, Some(Admission::Pending));
    std::thread::sleep(Duration::from_millis(200));
    let view = runtime
        .views()
        .into_iter()
        .find(|view| view.name == "late")
        .expect("still there");
    assert_ne!(
        view.connection,
        Connection::Ready,
        "the rewrite was started"
    );
    assert_ne!(
        view.connection,
        Connection::Connecting,
        "the rewrite was started"
    );
    runtime.shutdown();
}

#[test]
fn show_and_list_never_print_an_env_or_header_value_raw_or_expanded() {
    // fx's `show` prints a stdio server's command line -- expanded, once a
    // profile's `${VAR}` is (`src/core/mcp_host/verbs.zig:528@481104fd`) --
    // and an HTTP server's URL, and never a variable or a header it sends.
    // Each value here is a `${VAR:-default}` whose variable is unset, so a
    // reader that expands a profile leaves the default and one that does not
    // leaves the text as written -- neither drops the server -- and a plain
    // value stands for one expanded already: the case holds either way.
    let scratch = Scratch::new();
    let (env_raw, env_expanded) = (
        "${XFX_MCPV_TEST_UNSET:-expanded-env-secret}",
        "expanded-env-secret",
    );
    let (header_raw, header_expanded) = (
        "${XFX_MCPV_TEST_UNSET:-expanded-header-secret}",
        "expanded-header-secret",
    );
    let (env_plain, header_plain) = ("plain-env-secret", "plain-header-secret");
    scratch.write_profile(&format!(
        r#"{{"mcpServers":{{"fixture":{{"command":"/bin/sh","args":["{}"],"env":{{"TOKEN":"{env_raw}","PLAIN":"{env_plain}"}}}},"remote":{{"type":"http","url":"http://127.0.0.1:9/mcp","headers":{{"X-Key":"{header_raw}","X-Plain":"{header_plain}"}}}}}}}}"#,
        fixture()
    ));
    let runtime = scratch.runtime();
    ready(&runtime, "fixture");
    let mut answers: Vec<String> = Vec::new();
    for line in [
        "list",
        "show fixture",
        "show remote",
        "login remote",
        "logout remote",
    ] {
        answers.extend(said(&runtime, line));
    }
    // The case read the servers it set up: their rows are there.
    let all = answers.join("\n");
    assert!(
        all.contains("    echo  Echo text back through the test fixture"),
        "{all}"
    );
    assert!(all.contains("  url        http://127.0.0.1:9/mcp"), "{all}");
    for secret in [
        env_raw,
        env_expanded,
        env_plain,
        header_raw,
        header_expanded,
        header_plain,
    ] {
        assert!(!all.contains(secret), "{secret} said back:\n{all}");
    }
    runtime.shutdown();
}

#[cfg(unix)]
#[test]
fn a_link_where_the_project_file_should_be_is_refused_in_fxs_words() {
    let scratch = Scratch::new();
    let runtime = scratch.runtime();
    let outside = scratch.root.join("outside.json");
    std::fs::write(&outside, "{}").unwrap();
    std::os::unix::fs::symlink(&outside, scratch.project()).unwrap();
    assert_eq!(
        said(&runtime, "add --project p -- /bin/true"),
        [format!(
            "! Couldn't add p to .mcp.json: it's a link to {}, and xfx edits only a plain file; edit {} by hand.",
            outside.display(),
            outside.display()
        )]
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "{}");
    runtime.shutdown();
}

#[test]
fn list_show_login_and_logout_over_a_stdio_a_remote_and_a_project_server() {
    let scratch = Scratch::new();
    scratch.write_profile(&format!(
        r#"{{"mcpServers":{{"fixture":{{"command":"/bin/sh","args":["{}"]}},"remote":{{"type":"http","url":"http://127.0.0.1:9/mcp","enabled":false}},"broken":{{"command":123}}}}}}"#,
        fixture()
    ));
    std::fs::write(
        scratch.project(),
        r#"{"mcpServers":{"proj":{"command":"/bin/true","args":["a b"]}}}"#,
    )
    .unwrap();
    let runtime = scratch.runtime();
    ready(&runtime, "fixture");
    let note = "! note: ~/.xfx/mcp.json server 'broken' was skipped: it needs a \"command\", with any \"args\" as strings.";
    assert_eq!(
        said(&runtime, "list"),
        [
            "* NAME     SOURCE           TRANSPORT  STATUS\n\
             fixture  ~/.xfx/mcp.json  stdio      ready \u{b7} 1 tool\n\
             remote   ~/.xfx/mcp.json  http       disabled\n\
             proj     .mcp.json        stdio      waiting for approval",
            note,
        ]
    );
    assert_eq!(
        said(&runtime, "show fixture"),
        [
            format!(
                "* fixture\n  status     ready \u{b7} 1 tool\n  version    2025-06-18\n  transport  stdio\n  command    /bin/sh {}\n  source     ~/.xfx/mcp.json\n  tools      1\n    echo  Echo text back through the test fixture",
                fixture()
            ),
            note.to_string(),
        ]
    );
    assert_eq!(
        said(&runtime, "show proj"),
        [
            "* proj\n  status     waiting for approval\n  transport  stdio\n  command    /bin/true 'a b'\n  source     .mcp.json\n  next       /mcp approve proj",
            note,
        ]
    );
    assert_eq!(
        said(&runtime, "show remote"),
        [
            "* remote\n  status     disabled\n  transport  http\n  url        http://127.0.0.1:9/mcp\n  source     ~/.xfx/mcp.json",
            note,
        ]
    );
    for (line, answer) in [
        (
            "login fixture",
            "! fixture runs a command, so it has no login.",
        ),
        (
            "logout fixture",
            "! fixture runs a command, so it has no login.",
        ),
        ("login proj", "! proj runs a command, so it has no login."),
        ("login remote", "! remote is disabled."),
        ("logout remote", "* remote wasn't signed in."),
    ] {
        assert_eq!(said(&runtime, line), [answer], "{line}");
    }
    runtime.shutdown();
}

#[test]
fn a_remote_server_is_refused_a_login_by_fxs_checks_then_by_the_gate() {
    let scratch = Scratch::new();
    scratch.write_profile(
        r#"{"mcpServers":{"remote":{"type":"http","url":"http://127.0.0.1:9/mcp"},"old":{"type":"sse","url":"http://127.0.0.1:9/sse"}}}"#,
    );
    std::fs::write(
        scratch.project(),
        r#"{"mcpServers":{"web":{"type":"http","url":"http://127.0.0.1:9/web"}}}"#,
    )
    .unwrap();
    let runtime = scratch.runtime();
    for (line, answer) in [
        (
            "login web",
            "! web is waiting for approval: /mcp approve web.",
        ),
        ("login old", "! old is not supported."),
        (
            "login --no-browser remote",
            "! Interactive MCP authentication is unavailable here.",
        ),
        ("logout remote", "* remote wasn't signed in."),
        ("logout web", "* web wasn't signed in."),
    ] {
        assert_eq!(said(&runtime, line), [answer], "{line}");
    }
    runtime.shutdown();
}

#[test]
fn approve_and_reject_keep_the_choice_and_say_what_it_runs() {
    let scratch = Scratch::new();
    scratch.write_profile("{}");
    std::fs::write(
        scratch.project(),
        r#"{"mcpServers":{"proj":{"command":"/bin/true","args":["it's"]},"web":{"type":"http","url":"http://127.0.0.1:9/web"}}}"#,
    )
    .unwrap();
    let runtime = scratch.runtime();
    assert_eq!(
        said(&runtime, "approve proj"),
        ["* Approved proj, which runs: /bin/true 'it'\\''s'"]
    );
    let settings = std::fs::read_to_string(scratch.settings()).unwrap();
    assert!(settings.contains("\"enabledMcpjsonServers\""), "{settings}");
    assert!(settings.contains("\"proj\""), "{settings}");
    assert_eq!(
        said(&runtime, "reject proj"),
        ["* Rejected proj. xfx won't start it in this project."]
    );
    let settings = std::fs::read_to_string(scratch.settings()).unwrap();
    assert!(
        settings.contains("\"disabledMcpjsonServers\""),
        "{settings}"
    );
    // `--all`: every project server not rejected, as fx lists them.
    assert_eq!(
        said(&runtime, "approve --all"),
        ["* Approved web, which connects to: http://127.0.0.1:9/web"]
    );
    assert_eq!(
        said(&runtime, "reject fixture"),
        ["! No project server named fixture in .mcp.json."]
    );
    runtime.shutdown();
}

#[test]
fn the_completions_are_the_verbs_then_each_servers_lines_with_its_status() {
    let scratch = Scratch::new();
    scratch.write_profile(
        r#"{"mcpServers":{"remote":{"type":"http","url":"http://127.0.0.1:9/mcp","enabled":false},"bad.name":{"command":"/bin/true","enabled":false}}}"#,
    );
    std::fs::write(
        scratch.project(),
        r#"{"mcpServers":{"proj":{"command":"/bin/true"}}}"#,
    )
    .unwrap();
    let runtime = scratch.runtime();
    let lines: Vec<String> = completions(&runtime)
        .into_iter()
        .map(|(full, description)| format!("{full} | {description}"))
        .collect();
    assert_eq!(
        lines,
        [
            "/mcp list | configured servers",
            "/mcp show | connect to a server and list its tools",
            "/mcp add | add a server",
            "/mcp remove | remove a server and its login",
            "/mcp login | sign in to an HTTP server",
            "/mcp logout | sign out of an HTTP server",
            "/mcp approve | approve a project server",
            "/mcp reject | reject a project server",
            "/mcp show remote | disabled",
            "/mcp remove remote | disabled",
            "/mcp login remote | disabled",
            "/mcp logout remote | disabled",
            "/mcp show proj | waiting for approval",
            "/mcp remove proj | waiting for approval",
            "/mcp approve proj | waiting for approval",
            "/mcp reject proj | waiting for approval",
        ]
    );
    runtime.shutdown();
}

#[test]
fn a_name_or_a_target_reaches_the_screen_spelled() {
    assert_eq!(safe("a\u{1b}[2Jb"), "a\\x1b[2Jb");
    assert_eq!(safe("  two\n\tlines  "), "two lines");
    assert_eq!(safe("rtl\u{202e}x"), "rtl\\u{202e}x");
    let long = "x".repeat(300);
    let cut = safe(&long);
    assert_eq!(cut.len(), 240);
    assert!(cut.ends_with("..."));
    // Cut at a whole token: never inside an escape.
    let cut = safe(&"\u{1b}".repeat(100));
    assert!(cut.ends_with("\\x1b..."), "{cut}");
    assert!(cut.len() <= 240);
    assert_eq!(
        command_line("node", &["server.js".into(), "--port".into(), "3".into()]),
        "node server.js --port 3"
    );
    assert_eq!(
        command_line(
            "npx",
            &["".into(), "a b".into(), "it's".into(), "$HOME".into()]
        ),
        "npx '' 'a b' 'it'\\''s' '$HOME'"
    );
}

/// A fake value, set only in the runtime a case builds.
const SENTINEL: (&str, &str) = ("XFX_TEST_SENTINEL", "fake-sentinel-7c4e");

/// The fixture, run through a `-c` line whose third word is the variable.
fn sentinel_entry() -> serde_json::Value {
    serde_json::json!({"command": "/bin/sh", "args": [
        "-c", ": ${XFX_TEST_SENTINEL}; exec /bin/sh \"$1\"", "sh", fixture(),
    ]})
}

#[test]
fn a_profile_servers_expanded_variable_is_shown_by_show_as_written() {
    // Epic 2's merge: MCP-C2 expands a profile server's `${VAR}` before it
    // starts -- the value is for the server, never a screen (`ServerConfig`'s
    // doc, `docs/parity.md` profile row) -- and MCP-V's `show` and MCP-M's
    // menu print the running server's command line. Both print the entry as
    // its file has it, as they did before the profile was expanded (the
    // menu's case: `tui::shell::tests::the_menu_shows_a_profile_servers_variable_as_written`).
    let scratch = Scratch::new();
    scratch.write_profile(
        &serde_json::json!({"mcpServers": {"fixture": sentinel_entry()}}).to_string(),
    );
    let runtime = scratch.runtime_reading(&[SENTINEL]);
    ready(&runtime, "fixture");
    let shown = said(&runtime, "show fixture").join("\n");
    assert!(shown.contains(": ${XFX_TEST_SENTINEL};"), "{shown}");
    assert!(
        !shown.contains(SENTINEL.1),
        "show printed the value: {shown}"
    );
    runtime.shutdown();
}

#[test]
fn an_approved_project_servers_variables_are_shown_as_written() {
    // EPIC2-INT1 review: an approved `.mcp.json` entry is expanded before
    // it is parsed, so `show`'s `command` and `url` rows and `approve`'s
    // sentences printed the values from the environment. The server gets
    // them; a screen shows the file's text (the menu's case:
    // `tui::shell::tests::the_menu_shows_an_approved_project_servers_variables_as_written`).
    let scratch = Scratch::new();
    std::fs::write(
        scratch.project(),
        serde_json::json!({"mcpServers": {
            "proj": sentinel_entry(),
            "web": {"type": "http", "url": "http://127.0.0.1:9/mcp?k=${XFX_TEST_SENTINEL}"},
        }})
        .to_string(),
    )
    .unwrap();
    let runtime = scratch.runtime_reading(&[SENTINEL]);
    for name in ["proj", "web"] {
        let answer = said(&runtime, &format!("approve {name}")).join("\n");
        assert!(answer.contains("${XFX_TEST_SENTINEL}"), "{answer}");
    }
    ready(&runtime, "proj");
    let mut shown = said(&runtime, "show proj").join("\n");
    assert!(shown.contains(": ${XFX_TEST_SENTINEL};"), "{shown}");
    shown.push_str(&said(&runtime, "show web").join("\n"));
    assert!(
        shown.contains("url        http://127.0.0.1:9/mcp?k=${XFX_TEST_SENTINEL}"),
        "{shown}"
    );
    // `--all` names every server not rejected, approved ones included.
    shown.push_str(&said(&runtime, "approve --all").join("\n"));
    assert_eq!(shown.matches("which runs: ").count(), 1, "{shown}");
    assert!(!shown.contains(SENTINEL.1), "a value was printed: {shown}");
    runtime.shutdown();
}
