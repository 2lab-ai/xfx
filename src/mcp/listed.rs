//! A server's `tools/list`, read page by page from its raw text, and why a tool
//! of it is left out.
//!
//! A port of `Store.addPage` (`src/mcp/protocol/tools.zig:349-411@v0.0.21`) and
//! of the host's reading of a tool (`parseTool`,
//! `src/core/mcp/features/tools.zig:321-400`), over what xfx reads of one: its
//! name, title, description and input schema. A name belongs to the first tool
//! that passes every check, so a tool left out takes none. The reasons are a
//! closed set with fixed words, so nothing the server wrote is in them.

use serde_json::{json, Value};

use super::config;
use super::runtime::McpTool;
use super::wire::{self, DecodeError};

/// The longest name, title and description, and the largest schema, of a tool
/// that is kept (`Limits`, `features/tools.zig:16-37`).
const MAX_NAME_BYTES: usize = 256;
const MAX_TITLE_BYTES: usize = 4096;
const MAX_DESCRIPTION_BYTES: usize = 64 * 1024;
const MAX_SCHEMA_BYTES: usize = 256 * 1024;

/// How deep a schema nests under its own object, and how many values it holds
/// (`checkValueBounds`, `:203-217`).
const MAX_SCHEMA_DEPTH: usize = 64;
const MAX_SCHEMA_VALUES: usize = 4096;

/// The most `x-mcp-header` annotations of one tool, and the longest path of
/// `properties` to one (`max_annotations`, `max_depth`,
/// `src/mcp/protocol/http_headers.zig:12-14@v0.0.21`).
const MAX_HEADERS: usize = 32;
const MAX_HEADER_PATH: usize = 8;

/// The schema dialects xfx reads (`prepareSchema`, `features/tools.zig:301-318`).
const DIALECTS: [&str; 2] = [
    "https://json-schema.org/draft/2020-12/schema",
    "http://json-schema.org/draft-07/schema",
];

/// Why a tool is left out (`Drop`, `protocol/tools.zig:187-221`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drop {
    Unnamed,
    EscapedName,
    RepeatedField,
    RepeatedName,
    BadHeader,
    OverLimit,
    Unusable,
}

impl Drop {
    const ALL: [Self; 7] = [
        Self::Unnamed,
        Self::EscapedName,
        Self::RepeatedField,
        Self::RepeatedName,
        Self::BadHeader,
        Self::OverLimit,
        Self::Unusable,
    ];

    fn words(self) -> &'static str {
        match self {
            Self::Unnamed => "a name or schema is missing",
            Self::EscapedName => "a name is written with an escape",
            Self::RepeatedField => "a field is written twice",
            Self::RepeatedName => "a name is used by two tools",
            Self::BadHeader => "an x-mcp-header is not valid",
            Self::OverLimit => "a limit on size or nesting is passed",
            Self::Unusable => "a definition can't be used",
        }
    }
}

/// How many tools of one list were left out, by reason.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dropped([u32; Drop::ALL.len()]);

impl Dropped {
    fn add(&mut self, why: Drop) {
        let count = &mut self.0[why as usize];
        *count = count.saturating_add(1);
    }

    /// What `/mcp show` and the menu say after `left out`: how many, and the
    /// one reason they share or that there is more than one (`droppedText`,
    /// `src/core/mcp_host/verbs.zig:940-953@v0.0.21`). `None` when every tool
    /// was kept.
    pub fn text(&self) -> Option<String> {
        let total = self.0.iter().fold(0u32, |sum, n| sum.saturating_add(*n));
        let mut reasons = Drop::ALL.iter().filter(|why| self.0[**why as usize] > 0);
        let why = reasons.next()?.words();
        Some(format!(
            "{total} tool{}: {}",
            if total == 1 { "" } else { "s" },
            if reasons.next().is_some() {
                "more than one reason"
            } else {
                why
            }
        ))
    }
}

/// The tools kept so far, in the server's order, and what was left out.
#[derive(Debug, Default)]
pub(super) struct ToolList {
    pub(super) tools: Vec<McpTool>,
    pub(super) dropped: Dropped,
}

impl ToolList {
    /// Reads the raw `result` of one page of `server`'s list, `modern` whether
    /// it is spoken to over HTTP in the 2026 era, where a tool's annotated
    /// arguments go out as headers. The next page's cursor, if there is one.
    pub(super) fn add_page(
        &mut self,
        server: &str,
        result: &str,
        modern: bool,
    ) -> Result<Option<String>, DecodeError> {
        let [tools, cursor] = wire::object_fields(result, ["tools", "nextCursor"])?;
        let cursor = match cursor {
            None | Some("null") => None,
            Some(raw) => Some(wire::decode_string(raw).ok_or(DecodeError::InvalidResult)?),
        };
        wire::for_each_element(tools.ok_or(DecodeError::InvalidResult)?, |raw| {
            match self.read(server, raw, modern) {
                Ok(tool) => self.tools.push(tool),
                Err(why) => self.dropped.add(why),
            }
        })?;
        Ok(cursor)
    }

    /// One tool, or why it is left out: its structure first, then what it
    /// means, then whether its name is taken.
    fn read(&self, server: &str, raw: &str, modern: bool) -> Result<McpTool, Drop> {
        let [name, schema] =
            wire::object_fields(raw, ["name", "inputSchema"]).map_err(|err| match err {
                DecodeError::DuplicateField => Drop::RepeatedField,
                _ => Drop::Unusable,
            })?;
        if !schema.is_some_and(|schema| schema.starts_with('{')) {
            return Err(Drop::Unnamed);
        }
        let name = name.unwrap_or_default();
        let plain = wire::plain_string(name).unwrap_or_default();
        if plain.is_empty() {
            return Err(if name.len() > 2 && name.starts_with('"') {
                Drop::EscapedName
            } else {
                Drop::Unnamed
            });
        }
        if wire::nested_past(raw, config::MAX_JSON_DEPTH) {
            return Err(Drop::OverLimit);
        }
        // Refuses a key twice at any depth, where `serde_json` takes the last.
        let entry = config::read_json(raw).ok_or(Drop::Unusable)?;
        let text = |key: &str, max: usize| match entry.get(key) {
            None => Ok(None),
            Some(Value::String(text)) if text.len() <= max => Ok(Some(text.clone())),
            Some(_) => Err(Drop::Unusable),
        };
        if plain.len() > MAX_NAME_BYTES {
            return Err(Drop::Unusable);
        }
        let (title, description) = (
            text("title", MAX_TITLE_BYTES)?,
            text("description", MAX_DESCRIPTION_BYTES)?.unwrap_or_default(),
        );
        let schema = &entry["inputSchema"];
        if schema.get("type") != Some(&json!("object")) {
            return Err(Drop::Unusable);
        }
        if let Some(dialect) = schema.get("$schema") {
            let dialect = dialect.as_str().ok_or(Drop::Unusable)?;
            if !DIALECTS.contains(&dialect.trim_end_matches('#')) {
                return Err(Drop::Unusable);
            }
        }
        if !within_bounds(schema, 0, &mut { MAX_SCHEMA_VALUES })
            || schema.to_string().len() > MAX_SCHEMA_BYTES
        {
            return Err(Drop::OverLimit);
        }
        if self.tools.iter().any(|kept| kept.name == plain) {
            return Err(Drop::RepeatedName);
        }
        if modern {
            headers(schema, Place::Schema(0), &mut Vec::new(), &mut Vec::new())?;
        }
        Ok(McpTool {
            tags: super::names::tags(server, plain),
            alias: String::new(),
            title,
            description,
            input_schema: schema.clone(),
            name: plain.to_string(),
        })
    }
}

fn within_bounds(value: &Value, depth: usize, left: &mut usize) -> bool {
    if depth > MAX_SCHEMA_DEPTH || *left == 0 {
        return false;
    }
    *left -= 1;
    match value {
        Value::Array(items) => items
            .iter()
            .all(|item| within_bounds(item, depth + 1, left)),
        Value::Object(fields) => fields.values().all(|v| within_bounds(v, depth + 1, left)),
        _ => true,
    }
}

/// Where in a tool's schema a value is, as an `x-mcp-header` counts it.
#[derive(Clone, Copy)]
enum Place {
    /// A schema reached through `properties` alone, that many of them down.
    Schema(usize),
    /// Such a schema's `properties`.
    Properties(usize),
    /// Anywhere else, where no annotation may be.
    Other,
}

/// One `x-mcp-header`: its name, and the `properties` down to the argument.
struct Annotation {
    name: String,
    path: Vec<String>,
}

/// The arguments of a call that a 2026 HTTP server is sent as `Mcp-Param-*`
/// headers too, each by the name `schema` gives it and as the body has it: a
/// string's text, a number or a boolean as written. One that is absent, null,
/// an object or an array has none (`paramHeaders`,
/// `src/mcp/protocol/http_headers.zig:205-237@v0.0.21`).
pub(super) fn mirrored(schema: &Value, arguments: &Value) -> Vec<(String, String)> {
    let mut found = Vec::new();
    // Checked when it was listed; a list from before the 2026 era was not.
    if headers(schema, Place::Schema(0), &mut Vec::new(), &mut found).is_err() {
        return Vec::new();
    }
    found
        .into_iter()
        .filter_map(|Annotation { name, path }| {
            let value = path.iter().try_fold(arguments, |at, key| at.get(key))?;
            match value {
                Value::String(text) => Some((name, text.clone())),
                Value::Number(_) | Value::Bool(_) => Some((name, value.to_string())),
                Value::Null | Value::Array(_) | Value::Object(_) => None,
            }
        })
        .collect()
}

/// Finds each `x-mcp-header` in `value`, which is `path` down its schema, and
/// checks it: an HTTP token, no two the same in any case, on a string, integer
/// or boolean argument (`annotations`, `http_headers.zig:103-187@v0.0.21`).
fn headers(
    value: &Value,
    place: Place,
    path: &mut Vec<String>,
    found: &mut Vec<Annotation>,
) -> Result<(), Drop> {
    let fields = match value {
        Value::Array(items) => {
            return items
                .iter()
                .try_for_each(|item| headers(item, Place::Other, path, found))
        }
        Value::Object(fields) => fields,
        _ => return Ok(()),
    };
    if let (Some(name), false) = (
        fields.get("x-mcp-header"),
        matches!(place, Place::Properties(_)),
    ) {
        let name = name.as_str().unwrap_or_default();
        let kind = fields.get("type").and_then(Value::as_str);
        if !matches!(place, Place::Schema(1..))
            || !matches!(kind, Some("string" | "integer" | "boolean"))
            || name.is_empty()
            || !name.bytes().all(config::is_token_byte)
            || found
                .iter()
                .any(|other| other.name.eq_ignore_ascii_case(name))
        {
            return Err(Drop::BadHeader);
        }
        if found.len() == MAX_HEADERS {
            return Err(Drop::OverLimit);
        }
        found.push(Annotation {
            name: name.to_string(),
            path: path.clone(),
        });
    }
    fields.iter().try_for_each(|(key, value)| {
        let inner = match place {
            Place::Schema(depth) if key == "properties" => Place::Properties(depth),
            Place::Properties(MAX_HEADER_PATH) if value.is_object() => return Err(Drop::OverLimit),
            Place::Properties(depth) => Place::Schema(depth + 1),
            _ => Place::Other,
        };
        let Place::Schema(_) = inner else {
            return headers(value, inner, path, found);
        };
        path.push(key.clone());
        let checked = headers(value, inner, path, found);
        path.pop();
        checked
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kept tools' descriptions, and what is said of the rest.
    fn read(tools: &[&str], modern: bool) -> (Vec<String>, Option<String>) {
        let mut list = ToolList::default();
        let page = format!(r#"{{"tools":[{}]}}"#, tools.join(","));
        assert_eq!(list.add_page("s", &page, modern), Ok(None));
        (
            list.tools.iter().map(|t| t.description.clone()).collect(),
            list.dropped.text(),
        )
    }

    fn nested(depth: usize) -> String {
        format!(
            "{}{}",
            r#"{"a":"#.repeat(depth),
            "0".to_string() + &"}".repeat(depth)
        )
    }

    #[test]
    fn an_argument_is_mirrored_from_its_exact_place_and_as_the_body_has_it() {
        // `mirrors annotated arguments at their exact paths`,
        // `http_headers.zig:409-433@v0.0.21`.
        let schema = json!({"type": "object", "properties": {
            "Region": {"type": "string", "x-mcp-header": "Region"},
            "n": {"type": "integer", "x-mcp-header": "N"},
            "a": {"type": "object", "properties": {
                "b": {"type": "object", "properties": {
                    "c": {"type": "string", "x-mcp-header": "Deep"},
                }},
            }},
        }});
        let of = |arguments: Value| {
            let mut found = mirrored(&schema, &arguments);
            found.sort();
            found
                .into_iter()
                .map(|(name, text)| format!("{name}={text}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            of(json!({"Region": "", "n": -7, "a": {"b": {"c": "x"}}})),
            ["Deep=x", "N=-7", "Region="]
        );
        // Whatever kind of value the argument has: what the body holds.
        assert_eq!(
            of(json!({"Region": 1.5, "n": "text"})),
            ["N=text", "Region=1.5"]
        );
        // Nothing at that place, or nothing a header can say.
        for arguments in [
            json!({}),
            json!({"region": "x", "a": "b"}),
            json!({"Region": null, "n": [1], "a": {"b": {"c": {"d": 1}}}}),
            json!({"a": {"c": "x"}, "c": "x", "b": {"c": "x"}}),
            json!("text"),
        ] {
            assert_eq!(of(arguments.clone()), Vec::<String>::new(), "{arguments}");
        }
        // A schema no 2026 list would have kept mirrors nothing.
        let bad = json!({"type": "object", "properties": {
            "a": {"type": "string", "x-mcp-header": "A"},
            "b": {"type": "string", "x-mcp-header": "a"},
        }});
        assert_eq!(mirrored(&bad, &json!({"a": "x", "b": "y"})), []);
    }

    #[test]
    fn each_reason_a_tool_is_left_out_for_is_said_in_fxs_words() {
        let schema = r#""inputSchema":{"type":"object"}"#;
        let wide = (0..5000)
            .map(|k| format!(r#""p{k}":{{}}"#))
            .collect::<Vec<_>>()
            .join(",");
        for (tool, said) in [
            // `Store.addPage`'s, `protocol/tools.zig:355-372@v0.0.21`.
            (format!("{{{schema}}}"), "a name or schema is missing"),
            (format!(r#"{{"name":"",{schema}}}"#), "a name or schema is missing"),
            (format!(r#"{{"name":7,{schema}}}"#), "a name or schema is missing"),
            (r#"{"name":"x"}"#.into(), "a name or schema is missing"),
            (r#"{"name":"x","inputSchema":[]}"#.into(), "a name or schema is missing"),
            (format!(r#"{{"name":"ec\u0068o",{schema}}}"#), "a name is written with an escape"),
            (format!(r#"{{"name":"x","name":"y",{schema}}}"#), "a field is written twice"),
            // The host's reading, `features/tools.zig:321-345`.
            (r#"{"name":"x","inputSchema":{}}"#.into(), "a definition can't be used"),
            (r#"{"name":"x","inputSchema":{"type":"string"}}"#.into(), "a definition can't be used"),
            (format!(r#"{{"name":"x","description":7,{schema}}}"#), "a definition can't be used"),
            (
                r#"{"name":"x","inputSchema":{"type":"object","$schema":"https://example.test/s"}}"#.into(),
                "a definition can't be used",
            ),
            (
                r#"{"name":"x","inputSchema":{"type":"object","a":1,"a":2}}"#.into(),
                "a definition can't be used",
            ),
            ("7".into(), "a definition can't be used"),
            (
                format!(r#"{{"name":"x","inputSchema":{{"type":"object","properties":{{{wide}}}}}}}"#),
                "a limit on size or nesting is passed",
            ),
            (
                format!(r#"{{"name":"x","inputSchema":{{"type":"object","a":{}}}}}"#, nested(64)),
                "a limit on size or nesting is passed",
            ),
            // Far past any stack: looked at, never built.
            (
                format!(r#"{{"name":"x",{schema},"z":{}}}"#, nested(2000)),
                "a limit on size or nesting is passed",
            ),
        ] {
            let shown = &tool[..tool.len().min(80)];
            assert_eq!(
                read(&[&tool], false),
                (Vec::new(), Some(format!("1 tool: {said}"))),
                "{shown}"
            );
        }
        let deep = format!(
            r#"{{"name":"x","inputSchema":{{"type":"object","a":{}}}}}"#,
            nested(63)
        );
        assert_eq!(read(&[&deep], false).1, None);
    }

    #[test]
    fn a_name_is_the_first_tools_that_passes_every_check() {
        // `dropped_tools.zig:225-252@v0.0.21`.
        let bad = r#"{"name":"a","description":"bad","inputSchema":{}}"#;
        let first = r#"{"name":"a","description":"first","inputSchema":{"type":"object"}}"#;
        let second = r#"{"name":"a","description":"second","inputSchema":{"type":"object"}}"#;
        let one = |tools: &[&str]| {
            let (kept, said) = read(tools, false);
            assert_eq!(kept, ["first"], "{tools:?}");
            said
        };
        assert_eq!(one(&[first]), None);
        assert_eq!(
            one(&[bad, first]).as_deref(),
            Some("1 tool: a definition can't be used")
        );
        assert_eq!(
            one(&[first, second, second]).as_deref(),
            Some("2 tools: a name is used by two tools")
        );
        assert_eq!(
            one(&[bad, first, second]).as_deref(),
            Some("2 tools: more than one reason")
        );
    }

    #[test]
    fn an_annotation_for_a_header_is_checked_where_it_would_be_sent() {
        // `http_headers.zig:103-187@v0.0.21`, and its cases (`:300-420`).
        let tool =
            |schema: &str| format!(r#"{{"name":"x","inputSchema":{{"type":"object",{schema}}}}}"#);
        let region = r#""properties":{"r":{"type":"string","x-mcp-header":"Region"}}"#;
        let bad = Some("1 tool: an x-mcp-header is not valid".to_string());
        assert_eq!(read(&[&tool(region)], true).1, None);
        // A property may be called that.
        let called = r#""properties":{"x-mcp-header":{"type":"string"}}"#;
        assert_eq!(read(&[&tool(called)], true).1, None);
        for schema in [
            r#""x-mcp-header":"Region""#,
            r#""properties":{"r":{"type":"string","x-mcp-header":""}}"#,
            r#""properties":{"r":{"type":"string","x-mcp-header":"a b"}}"#,
            r#""properties":{"r":{"type":"string","x-mcp-header":7}}"#,
            r#""properties":{"r":{"type":"array","x-mcp-header":"Region"}}"#,
            r#""properties":{"r":{"type":"array","items":{"type":"string","x-mcp-header":"R"}}}"#,
            r#""properties":{"a":{"type":"string","x-mcp-header":"R"},"b":{"type":"string","x-mcp-header":"r"}}"#,
        ] {
            assert_eq!(read(&[&tool(schema)], true).1, bad, "{schema}");
            assert_eq!(read(&[&tool(schema)], false).1, None, "{schema}");
        }
    }

    #[test]
    fn a_page_that_is_no_tool_list_is_refused_and_its_cursor_is_read_once() {
        let mut list = ToolList::default();
        assert_eq!(
            list.add_page("s", r#"{"tools":[],"nextCursor":"a\"b"}"#, false),
            Ok(Some("a\"b".into()))
        );
        assert_eq!(
            list.add_page("s", r#"{"tools":[],"nextCursor":null}"#, false),
            Ok(None)
        );
        for (page, err) in [
            (r#"{}"#, DecodeError::InvalidResult),
            (r#"{"tools":{}}"#, DecodeError::NotAnArray),
            (r#"{"tools":[],"tools":[]}"#, DecodeError::DuplicateField),
            (r#"{"tools":[],"nextCursor":7}"#, DecodeError::InvalidResult),
        ] {
            assert_eq!(list.add_page("s", page, false), Err(err), "{page}");
        }
    }
}
