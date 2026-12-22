//! The names a model calls MCP tools by, and the names rules know them by.
//!
//! A tool's **permission name** is `mcp_<server>_<tool>`, each byte that is
//! not `[A-Za-z0-9_-]` turned into `_`. Several tools can have the same one:
//! `a`'s `b_c` and `a_b`'s `c`, or `read.page` and `read_page` of one server.
//!
//! Its **alias**, what the model calls, is one tool's and no other's
//! (`src/core/mcp/tool_names.zig@v0.0.21`): the permission name when no other
//! tool could have it, else the start of that name, `_` and sixteen hex digits
//! of the SHA-256 of the tool's identity. So it depends on the tool and on
//! which servers are configured, and never on which one answered first: a rule
//! written for one tool cannot come to mean another.
//!
//! A deny or an ask holds a tool by either name, and by one an older xfx gave
//! it, cut at 64 bytes or numbered `_2`; an allow, only by its alias
//! ([`crate::permission::RuleSet::decide`]).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};

use sha2::{Digest, Sha256};

/// What every name of an MCP tool starts with.
const PREFIX: &str = "mcp_";

/// The longest alias, the most a provider takes in a function's name
/// (`max_alias_bytes`, `tool_names.zig:9@v0.0.21`).
const MAX_ALIAS_BYTES: usize = 64;

/// The hex digits a hashed alias ends in, after a `_`.
const HASH_HEX: usize = 16;

/// How much of its permission name a hashed alias keeps.
const HASHED_START: usize = MAX_ALIAS_BYTES - 1 - HASH_HEX;

/// The most aliases one session gives out (`max_aliases`).
const MAX_ALIASES: usize = 64 * 1024;

/// How many tags one tool gets (`max_mcp_tool_tags`).
const MAX_TAGS: usize = 16;

/// The permission name behind each hashed alias this process gave out. A
/// hashed alias is a function of its tool's identity alone, so one map serves
/// every session, and whoever holds only an alias -- a rule table -- can ask.
static PERMISSION_NAMES: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// A session's aliases.
#[derive(Debug, Clone)]
pub struct ToolNames {
    builtins: Vec<String>,
    /// Each alias given out, and the identity it is for: it names that tool or
    /// none from then on, whatever the configuration becomes.
    taken: HashMap<String, String>,
}

impl ToolNames {
    /// A registry that never hands out one of `builtins`.
    pub fn new(builtins: &[&str]) -> Self {
        Self {
            builtins: builtins.iter().map(|name| name.to_string()).collect(),
            taken: HashMap::new(),
        }
    }

    /// The alias of `tool` on `server` while `servers` are the configured ones
    /// whose names count (`Registry.name`, `tool_names.zig:108-145@v0.0.21`);
    /// `None` past [`MAX_ALIASES`].
    ///
    /// It is the permission name only when that is the name as it is, fits, is
    /// no built-in's, does not look hashed, and no other server's tool could
    /// spell the same ([`overlap`]). A name the session gave another tool
    /// before a change of the configuration is not given again; upstream
    /// leaves the second tool out then, and xfx gives it its hashed one.
    pub fn name(&mut self, servers: &[String], server: &str, tool: &str) -> Option<String> {
        let identity = format!("{}:{server}{tool}", server.len());
        let plain = permission_name_of(server, tool);
        let as_written = |segment: &str| !segment.is_empty() && segment.bytes().all(is_name_byte);
        let keeps = as_written(server)
            && as_written(tool)
            && plain.len() <= MAX_ALIAS_BYTES
            && !is_hashed(&plain)
            && !self.builtins.contains(&plain)
            && !servers
                .iter()
                .any(|other| other != server && overlap(server, other))
            && self
                .taken
                .get(&plain)
                .is_none_or(|owner| *owner == identity);
        let alias = if keeps {
            plain
        } else {
            let alias = hashed(&plain, &identity);
            PERMISSION_NAMES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(alias.clone(), plain);
            alias
        };
        match self.taken.get(&alias) {
            Some(owner) if *owner == identity => {}
            None if self.taken.len() < MAX_ALIASES => {
                self.taken.insert(alias.clone(), identity);
            }
            _ => return None,
        }
        Some(alias)
    }
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// A server's or a tool's name as a permission name spells it; ASCII.
fn segment(name: &str, empty: &str) -> String {
    if name.is_empty() {
        return empty.to_string();
    }
    name.bytes()
        .map(|byte| {
            if is_name_byte(byte) {
                byte as char
            } else {
                '_'
            }
        })
        .collect()
}

/// `mcp_<server>_<tool>`, never cut, hashed or numbered (`permissionNameOf`).
fn permission_name_of(server: &str, tool: &str) -> String {
    format!(
        "{PREFIX}{}_{}",
        segment(server, "server"),
        segment(tool, "tool")
    )
}

/// The permission name of the tool `alias` names: `alias` itself unless it is
/// a hashed one this process gave out.
pub(crate) fn permission_name(alias: &str) -> String {
    PERMISSION_NAMES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(alias)
        .cloned()
        .unwrap_or_else(|| alias.to_string())
}

/// Whether `name` is shaped like an MCP tool's.
pub(crate) fn is_mcp(name: &str) -> bool {
    name.starts_with(PREFIX)
}

/// `hashedAlias` (`tool_names.zig:259-267@v0.0.21`).
fn hashed(plain: &str, identity: &str) -> String {
    let mut out = format!("{}_", &plain[..plain.len().min(HASHED_START)]);
    for byte in &Sha256::digest(identity.as_bytes())[..HASH_HEX / 2] {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Whether `name` ends the way a hashed alias does.
fn is_hashed(name: &str) -> bool {
    name.len() <= MAX_ALIAS_BYTES
        && name.rsplit_once('_').is_some_and(|(start, hex)| {
            start.len() >= PREFIX.len()
                && hex.len() == HASH_HEX
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

/// Whether tools of the two servers could have the same permission name: the
/// two spell the same segment, or one's and a `_` start the other's, as `a`
/// and `a_b` do (`serversOverlap`).
fn overlap(left: &str, right: &str) -> bool {
    let (left, right) = (segment(left, "server"), segment(right, "server"));
    let (short, long) = if left.len() <= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    long.strip_prefix(&short)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('_'))
}

/// Whether `alias` could name a tool of `server`, going by its start.
pub(super) fn could_be_on(alias: &str, server: &str) -> bool {
    let start = format!("{PREFIX}{}_", segment(server, "server"));
    alias.starts_with(&start[..start.len().min(HASHED_START)])
}

/// Whether an older xfx could have named the tool whose permission name is
/// `name` `written`: that name cut at 64 bytes, or cut to make room for `_`
/// and a number from 2 (`olderFxAliasOf`, `tool_names.zig:436-443@v0.0.21`).
/// Which tool got a number hung on the order the servers answered in, so a
/// numbered name fits each tool with that start.
pub(crate) fn was_named(written: &str, name: &str) -> bool {
    if !is_mcp(written) || written.len() > MAX_ALIAS_BYTES || is_hashed(written) {
        return false;
    }
    if name.len() > MAX_ALIAS_BYTES && name[..MAX_ALIAS_BYTES] == *written {
        return true;
    }
    let Some((kept, number)) = written.rsplit_once('_') else {
        return false;
    };
    let numbered = !number.starts_with('0')
        && number != "1"
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && kept.len() > PREFIX.len();
    let room = MAX_ALIAS_BYTES - (written.len() - kept.len());
    numbered && name[..name.len().min(room)] == *kept
}

/// Whether the tool of `server` that is called `alias` now could have been
/// called `written`: by its plain name, by one an older xfx cut or numbered, or
/// by its hashed one, which it has while another server could spell the plain
/// one.
pub(crate) fn once_named(written: &str, server: &str, alias: &str) -> bool {
    let plain = permission_name(alias);
    let was_hashed = || {
        plain
            .strip_prefix(&format!("{PREFIX}{server}_"))
            .is_some_and(|tool| {
                hashed(&plain, &format!("{}:{server}{tool}", server.len())) == written
            })
    };
    written == plain || was_named(written, &plain) || was_hashed()
}

/// `tagsFor` (`tool_names.zig:146-183`).
pub fn tags(server: &str, tool: &str) -> Vec<String> {
    let mut tags: Vec<String> = vec!["mcp".to_string()];
    for text in [server, tool] {
        for token in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
            if token.is_empty() || tags.len() >= MAX_TAGS {
                continue;
            }
            let lowered = token.to_ascii_lowercase();
            if !tags.contains(&lowered) {
                tags.push(lowered);
            }
        }
    }
    tags
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> ToolNames {
        ToolNames::new(&["read_file", "mcp_select_tool"])
    }

    fn servers(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn a_tool_keeps_its_plain_name_only_when_no_other_tool_could_have_it() {
        let all = servers(&["fixture", "a", "a_b", "files"]);
        let mut names = names();
        let mut name = |server: &str, tool: &str| names.name(&all, server, tool).expect("a name");
        assert_eq!(name("fixture", "echo"), "mcp_fixture_echo");
        assert_eq!(name("files", "read_page"), "mcp_files_read_page");
        // `Registry`'s own, `permissions.zig:1669@v0.0.21`: xfx spells the
        // identity as fx does, so the two agree on the name.
        assert_eq!(
            name("files", "read.page"),
            "mcp_files_read_page_1ab767d02ee36b6a"
        );
        // `a`'s `b_c` and `a_b`'s `c` spell the same: neither keeps it, nor
        // does any other tool of the two, whatever either lists.
        for (server, tool) in [("a", "b_c"), ("a_b", "c"), ("a", "z")] {
            let alias = name(server, tool);
            assert!(is_hashed(&alias), "{alias}");
            assert_eq!(permission_name(&alias), permission_name_of(server, tool));
        }
        // A built-in's name, one shaped like a hashed one, an empty one and
        // one over 64 bytes are not plain either.
        for (server, tool) in [
            ("select", "tool"),
            ("files", "x_0123456789abcdef"),
            ("files", ""),
            ("files", &"x".repeat(100)),
        ] {
            let alias = name(server, tool);
            assert!(is_hashed(&alias) && alias.len() <= 64, "{alias}");
        }
    }

    #[test]
    fn a_name_does_not_depend_on_which_tool_was_seen_first() {
        // The numbers of before did: with the servers answering in the other
        // order, a rule for `mcp_a_b_c` was about another tool.
        let tools = [("a", "b_c"), ("a_b", "c"), ("s", "x.y"), ("s", "x_y")];
        let all = servers(&["a", "a_b", "s"]);
        let given = |order: &[usize]| {
            let mut names = names();
            let mut given = vec![String::new(); tools.len()];
            for &at in order {
                given[at] = names.name(&all, tools[at].0, tools[at].1).expect("a name");
            }
            given
        };
        let first = given(&[0, 1, 2, 3]);
        assert_eq!(first, given(&[3, 2, 1, 0]));
        assert_eq!(first, given(&[1, 3, 0, 2]));
        assert_eq!(
            first.iter().collect::<std::collections::HashSet<_>>().len(),
            4
        );
        assert_eq!(first[3], "mcp_s_x_y");
    }

    #[test]
    fn a_name_the_session_gave_one_tool_is_never_anothers_after_a_change() {
        let mut names = names();
        assert_eq!(
            names.name(&servers(&["a"]), "a", "b_c").as_deref(),
            Some("mcp_a_b_c")
        );
        // `a` went and `a_b` came: a grant or a call by the old name must not
        // reach the new server's tool.
        let after = names.name(&servers(&["a_b"]), "a_b", "c").expect("a name");
        assert!(is_hashed(&after), "{after}");
        // And back.
        assert_eq!(
            names.name(&servers(&["a"]), "a", "b_c").as_deref(),
            Some("mcp_a_b_c")
        );
    }

    #[test]
    fn a_name_an_older_xfx_cut_or_numbered_fits_only_the_tools_it_could_have_named() {
        // `tool_names.zig:445-470@v0.0.21`.
        let long = "mcp_a-server-name-long-enough-that-an-older-one-cut-its-tool-names_send";
        assert!(was_named(&long[..64], long));
        assert!(!was_named(&long[..63], long));
        assert!(!was_named(long, long));
        assert!(was_named(&format!("{}_2", &long[..62]), long));
        assert!(!was_named(&format!("{}_2", &long[..61]), long));
        assert!(was_named("mcp_s_get_2", "mcp_s_get"));
        assert!(was_named("mcp_s_get_12", "mcp_s_get"));
        for other in [
            "mcp_s_get_1",
            "mcp_s_get_02",
            "mcp_s_get",
            "mcp_s_get_",
            "mcp_s_gets_2",
            "read_file_2",
            "mcp__2",
        ] {
            assert!(!was_named(other, "mcp_s_get"), "{other}");
        }
    }

    #[test]
    fn an_alias_says_which_server_it_could_be_on() {
        assert!(could_be_on("mcp_a_b_c", "a"));
        assert!(could_be_on("mcp_a_b_c", "a_b"));
        assert!(!could_be_on("mcp_a_b_c", "b"));
        assert!(!could_be_on("mcp_ab_c", "a"));
        let server = "s".repeat(80);
        let alias = names().name(&[], &server, "t").expect("a name");
        assert!(could_be_on(&alias, &server));
    }

    #[test]
    fn tags_are_the_identifier_tokens_lowercased_once() {
        assert_eq!(tags("fixture", "echo"), ["mcp", "fixture", "echo"]);
        assert_eq!(
            tags("My.Server", "Get Thing"),
            ["mcp", "my", "server", "get", "thing"]
        );
    }
}
