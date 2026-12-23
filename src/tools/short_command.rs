//! A shell command as its row names it: the steps it runs, by program and
//! subcommand.
//!
//! `cd desktop && npm ci --no-audit && npm run build -- --mode production` is
//! `npm ci, npm run build`: no flags, arguments, `cd`, variables, wrappers or
//! output filters. A one-step command short enough for a row keeps its own
//! text ([`Steps::short`]). It is what fx v0.0.21 names a command by
//! (`shortCommandSteps`, `vercel-labs/fx@v0.0.21
//! src/ui/transcript/tool_group_projection.zig:9521-9551`).
//!
//! The command is read as the model sent it, not as its row shows it: the row
//! puts a command on one line, where a comment would hide everything after it
//! and a here-document's body would read as commands.
//!
//! This names a command and decides nothing about it. Whether one may run is
//! `crate::permission`'s, which has a reader of its own and refuses what it
//! cannot read, where this one shows the best name it has.

use std::collections::{HashMap, HashSet};

/// How many steps a command's own row names before `+2 more`.
pub const NAMED: usize = 3;

/// The longest text a one-step command keeps in a row, in bytes.
const OWN_TEXT_BYTES: usize = 60;

/// How many of a command's last steps are kept for a row it shares.
const LAST_KEPT: usize = 32;

/// The longest step kept, in bytes. A row cuts it far sooner.
const STEP_BYTES: usize = 256;

/// How much of a command is read, in bytes. A longer one is named by what its
/// start runs, as one that was cut short is.
const READ_BYTES: usize = 1024 * 1024;

/// How deep the steps of a `sh -c` script or a `$( )` are read.
const SCRIPT_DEPTH: usize = 2;

/// How many `$( )` inside one another are read part by part. Deeper ones are
/// only counted to their end, so a command nested without end cannot run the
/// stack out.
const PART_DEPTH: usize = 16;

/// What a command that names no program is called.
const UNNAMED: &str = "command";

/// The steps one command runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Steps {
    /// The first [`NAMED`], a step said twice in a row once.
    first: Vec<String>,
    /// How many come after them.
    more: usize,
    /// The last [`LAST_KEPT`], each once, where it last ran.
    last: Vec<String>,
    /// How many different ones came before those.
    earlier: usize,
    /// Whether the command is one step, shown or not.
    single: bool,
    /// Whether it opens a here-document.
    here_document: bool,
    /// What it is called when no step can be named.
    name: String,
}

/// Steps as a row says them: `+2, git status, sed +1 more`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub earlier: usize,
    pub steps: Vec<String>,
    pub more: usize,
}

impl Named {
    fn only(step: String) -> Self {
        Self {
            earlier: 0,
            steps: vec![step],
            more: 0,
        }
    }

    /// One step fewer, or `None` at the last one.
    pub fn fewer(&self) -> Option<Self> {
        (self.steps.len() > 1).then(|| Self {
            earlier: self.earlier,
            steps: self.steps[..self.steps.len() - 1].to_vec(),
            more: self.more + 1,
        })
    }
}

impl Steps {
    pub fn of(command: &str) -> Self {
        let mut found = Found::default();
        let command = cut(command, READ_BYTES);
        let here_document = collect(command, &mut found, 0, None);
        let mut distinct: Vec<(String, usize)> = found.last.into_iter().collect();
        distinct.sort_unstable_by_key(|(_, at)| *at);
        let earlier = distinct.len().saturating_sub(LAST_KEPT);
        Self {
            more: found.shown - found.first.len(),
            first: found.first,
            last: distinct.drain(earlier..).map(|(step, _)| step).collect(),
            earlier,
            single: found.steps == 1,
            here_document,
            name: found.name.unwrap_or_else(|| UNNAMED.to_string()),
        }
    }

    /// The steps a row names, or `None` for a command that keeps `shown`, its
    /// own text on one line.
    pub fn short(&self, shown: &str) -> Option<Named> {
        // A here-document's body never shows, however short.
        if self.single && shown.len() <= OWN_TEXT_BYTES && !self.here_document {
            return None;
        }
        if self.first.is_empty() {
            return Some(Named::only(self.name.clone()));
        }
        let whole = self.first.len() == 1 && self.more == 0 && self.first[0] == shown;
        (!whole).then(|| Named {
            earlier: 0,
            steps: self.first.clone(),
            more: self.more,
        })
    }

    /// The steps to name while the model is still writing the command, which
    /// is never shown as it stands.
    pub fn preview(&self) -> Option<Named> {
        (!self.first.is_empty()).then(|| Named {
            earlier: 0,
            steps: self.first.clone(),
            more: self.more,
        })
    }

    /// The programs the command runs, to tell their own words in its output.
    pub fn programs(&self) -> impl Iterator<Item = &str> {
        self.last.iter().map(|step| {
            let program = step.split(' ').next().unwrap_or_default();
            program.rsplit('/').next().unwrap_or(program)
        })
    }

    /// The same steps with every text of the command's passed through `spell`,
    /// before a terminal is given any.
    pub fn spelled(self, spell: impl Fn(&str) -> String) -> Self {
        let all = |texts: Vec<String>| texts.iter().map(|text| spell(text)).collect();
        Self {
            first: all(self.first),
            last: all(self.last),
            name: spell(&self.name),
            ..self
        }
    }
}

/// The steps of several commands that share a row, each once where it last
/// ran: the newest [`NAMED`], and how many came before them. The newest is the
/// one that may still run, so it is never the one left out.
pub fn together<'a>(commands: impl IntoIterator<Item = &'a Steps>) -> Named {
    let mut steps: Vec<&str> = Vec::new();
    let mut earlier = 0;
    for command in commands {
        earlier += command.earlier;
        match command.last.is_empty() {
            true => steps.push(&command.name),
            false => steps.extend(command.last.iter().map(String::as_str)),
        }
    }
    let mut seen = HashSet::new();
    let mut newest: Vec<&str> = steps
        .into_iter()
        .rev()
        .filter(|step| seen.insert(*step))
        .collect();
    earlier += newest.len().saturating_sub(NAMED);
    newest.truncate(NAMED);
    Named {
        earlier,
        steps: newest.into_iter().rev().map(str::to_string).collect(),
        more: 0,
    }
}

/// `text`'s first `max` bytes, ended where a character ends.
fn cut(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// What a walk over a command has found so far.
#[derive(Default)]
struct Found {
    first: Vec<String>,
    /// The steps to show, one said twice in a row counted once.
    shown: usize,
    /// Each step and where it last ran.
    last: HashMap<String, usize>,
    /// Every step, shown or not.
    steps: usize,
    previous: Option<String>,
    said: usize,
    name: Option<String>,
}

impl Found {
    fn step(&mut self, step: String) {
        self.said += 1;
        self.last.insert(step.clone(), self.said);
        if self.previous.as_ref() == Some(&step) {
            return;
        }
        self.shown += 1;
        if self.first.len() < NAMED {
            self.first.push(step.clone());
        }
        self.previous = Some(step);
    }
}

/// Programs that change the shell's own state rather than run work: a step
/// that starts with one says nothing about what the command did.
const SETUP: &[&str] = &[
    "cd", "pushd", "popd", "export", "set", "unset", "source", ".", "true", ":", "exit", "wait",
    "trap", "shopt", "alias", "ulimit", "umask", "[", "[[", "test", "break", "continue", "return",
];

/// Shell words that lead into the command after them.
const LEADING: &[&str] = &["if", "then", "else", "elif", "do", "while", "until", "!"];

/// Shell words whose whole step runs no program of its own.
const BLOCK: &[&str] = &[
    "for", "select", "case", "esac", "done", "fi", "in", "function",
];

/// Programs that run the program after them.
const WRAPPERS: &[&str] = &[
    "sudo", "time", "nohup", "exec", "command", "env", "builtin", "nice", "timeout",
];

/// Programs that only reshape the output of the step before a pipe.
const FILTERS: &[&str] = &[
    "head", "tail", "grep", "rg", "egrep", "fgrep", "jq", "sed", "awk", "sort", "uniq", "wc",
    "cut", "tr", "tee", "less", "more", "cat", "column", "fold", "nl",
];

/// Programs whose next words are arguments and not subcommands.
const PLAIN: &[&str] = &[
    "echo", "printf", "cat", "ls", "grep", "rg", "find", "fd", "sed", "awk", "head", "tail",
    "sleep", "rm", "cp", "mv", "mkdir", "rmdir", "touch", "chmod", "chown", "ln", "wc", "sort",
    "uniq", "cut", "tr", "tee", "xargs", "which", "test", "pwd", "date", "curl", "wget", "jq",
    "diff", "stat", "du", "df", "ps", "kill", "pkill", "pgrep", "open", "tar", "unzip", "zip",
    "ssh", "scp", "rsync", "file", "basename", "dirname", "realpath", "readlink", "seq", "watch",
    "uname", "whoami",
];

/// Shells whose `-c` runs the script after it.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];

/// Programs that run a script named by their first argument.
const INTERPRETERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "fish", "python", "python3", "node", "bun", "deno", "ruby",
    "perl", "php", "tsx",
];

/// The functions and variables a script sets, for its later steps and for the
/// scripts it runs. A script looks in its own first and then in the one
/// around it, so nothing is copied.
#[derive(Default)]
struct Scope<'a> {
    functions: HashSet<String>,
    variables: HashMap<String, String>,
    outer: Option<&'a Scope<'a>>,
}

impl Scope<'_> {
    fn defines(&self, name: &str) -> bool {
        self.functions.contains(name) || self.outer.is_some_and(|outer| outer.defines(name))
    }

    fn variable(&self, name: &str) -> Option<&str> {
        match self.variables.get(name) {
            Some(value) => Some(value),
            None => self.outer.and_then(|outer| outer.variable(name)),
        }
    }

    /// The program a word runs through a variable the command set, as in
    /// `R=~/bin/review; $R status`.
    fn program(&self, word: &str) -> Option<String> {
        let value = self.variable(word.strip_prefix('$')?)?;
        let program = program_name(value);
        (!program.is_empty() && !program.starts_with('$')).then(|| value.to_string())
    }
}

/// One step as it is read.
#[derive(Default)]
struct Step<'a> {
    program: String,
    words: Vec<String>,
    /// Its own words are done: a flag, a path or quoted text ended them, or
    /// its program takes none.
    closed: bool,
    /// The wrapper that came first, whose flags and number are not the
    /// program.
    wrapper: Option<String>,
    /// The next word is an option's value.
    skip: bool,
    after_pipe: bool,
    /// A loop's header, a block's end or a function's name.
    dropped: bool,
    /// A shell's `-c` came: the next word is the script it runs.
    script_next: bool,
    script: Option<String>,
    /// The scripts of the `$( )` in its words.
    substitutions: Vec<&'a str>,
}

impl Step<'_> {
    fn take(&mut self, word: &Word<'_>) {
        let text = word.text.as_str();
        let is = |words: &[&str]| !word.quoted && words.contains(&text);
        if self.program.is_empty() {
            if std::mem::take(&mut self.skip) || text.is_empty() || assigned(text).is_some() {
                return;
            }
            if self.wrapper.is_some() && wraps_argument(text) {
                self.skip = self.wrapper.as_deref() == Some("env")
                    && ["-u", "--unset", "-C", "--chdir"].contains(&text);
            } else if WRAPPERS.contains(&text) {
                self.wrapper = Some(text.to_string());
            } else if is(LEADING) || text.starts_with('-') {
                // An option after an expansion names no program.
            } else if is(BLOCK) {
                self.program = text.to_string();
                self.dropped = true;
                self.closed = true;
            } else {
                self.program = program_name(text).to_string();
                self.closed = PLAIN.contains(&self.program.as_str());
            }
            return;
        }
        if self.closed {
            return;
        }
        if self.script_next {
            self.script = Some(text.to_string());
            self.closed = true;
            return;
        }
        if std::mem::take(&mut self.skip) {
            return;
        }
        if self.words.is_empty() && text.starts_with('-') {
            // `sh -c` and `bash -lc`: the next word is the script.
            let option = !word.quoted && !text.starts_with("--");
            if option && text.contains('c') && SHELLS.contains(&self.program.as_str()) {
                self.script_next = true;
                return;
            }
            if self.program == "git" {
                self.skip = text == "-C" || text == "-c";
                return;
            }
        }
        if word.is_subcommand() {
            self.words.push(text.to_string());
            self.closed = self.words.len() == 2;
            return;
        }
        let interprets = INTERPRETERS.contains(&self.program.as_str());
        if self.words.is_empty() && interprets && !text.is_empty() && !text.starts_with('-') {
            let script = program_name(text);
            self.words
                .push(script.strip_prefix("./").unwrap_or(script).to_string());
        }
        self.closed = true;
    }

    fn spoken(self) -> String {
        let mut step = self.program;
        for word in &self.words {
            step.push(' ');
            step.push_str(word);
        }
        if step.len() > STEP_BYTES {
            step.truncate(cut(&step, STEP_BYTES).len());
            step.push('\u{2026}');
        }
        step
    }
}

/// The name and value `word` sets, for one that sets a variable. A name that
/// starts with a digit is no valid one, so the shell looks for a command by
/// that word and finds none; it names no program either way.
fn assigned(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let name = name.strip_suffix('+').unwrap_or(name);
    let named = !name.is_empty() && name.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric());
    named.then_some((name, value))
}

/// A wrapper's option, or its duration or count: `30`, `5m`, `1.5s`.
fn wraps_argument(word: &str) -> bool {
    word.starts_with('-')
        || (word.starts_with(|first: char| first.is_ascii_digit())
            && word
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.' || b.is_ascii_lowercase()))
}

/// A program by its name: a path's last part, and a script in the current
/// folder as written.
fn program_name(path: &str) -> &str {
    match path.rfind('/') {
        Some(1) if path.starts_with("./") => path,
        Some(slash) => &path[slash + 1..],
        None => path,
    }
}

/// Reads the steps of `command` into `found`, and says whether it opens a
/// here-document.
fn collect(command: &str, found: &mut Found, depth: usize, outer: Option<&Scope<'_>>) -> bool {
    let mut reader = Reader::new(command);
    let mut scope = Scope {
        outer,
        ..Scope::default()
    };
    let mut step = Step::default();
    // The `case` blocks still open, and whether the words up to the next `)`
    // are a branch's pattern, which runs nothing.
    let mut cases = 0usize;
    let mut pattern = false;
    loop {
        let token = reader.next();
        if pattern {
            match &token {
                Token::Break(Break::Close) => pattern = false,
                Token::Word(word) if !word.quoted && word.text == "esac" => pattern = false,
                Token::End => {}
                _ => continue,
            }
        }
        match token {
            Token::End => {
                finish(step, found, depth, &scope);
                return reader.here_document;
            }
            Token::Break(end) => {
                if end == Break::Case && cases > 0 {
                    pattern = true;
                }
                let done = std::mem::take(&mut step);
                finish(done, found, depth, &scope);
                step.after_pipe = end == Break::Pipe;
            }
            Token::Function => {
                if !step.program.is_empty() && step.words.is_empty() && !step.dropped {
                    scope.functions.insert(step.program.clone());
                    step.dropped = true;
                } else {
                    let done = std::mem::take(&mut step);
                    finish(done, found, depth, &scope);
                }
            }
            // Its target is not one of the step's words.
            Token::Redirect => {
                if let Token::Word(target) = reader.peek_word() {
                    step.substitutions.extend(target.scripts);
                }
            }
            Token::Word(mut word) => {
                step.substitutions.append(&mut word.scripts);
                if depth == 0 && found.name.is_none() && word.names_program() {
                    found.name = Some(program_name(&word.text).to_string());
                }
                if step.program == "case" && !word.quoted && word.text == "in" {
                    cases += 1;
                    pattern = true;
                    continue;
                }
                if step.program.is_empty() && !word.quoted && word.text == "function" {
                    if let Token::Word(named) = reader.peek_word() {
                        scope.functions.insert(named.text);
                    }
                    step.program = word.text;
                    step.dropped = true;
                    step.closed = true;
                    continue;
                }
                if step.program.is_empty() {
                    if !word.quoted && word.text == "esac" {
                        cases = cases.saturating_sub(1);
                    }
                    if let Some((name, value)) = assigned(&word.text) {
                        scope.variables.insert(name.to_string(), value.to_string());
                    }
                    if let Some(program) = scope.program(&word.text) {
                        word.text = program;
                        word.quoted = false;
                    }
                }
                step.take(&word);
            }
        }
    }
}

/// Writes down a step that has ended.
fn finish(step: Step<'_>, found: &mut Found, depth: usize, scope: &Scope<'_>) {
    // A step that only sets variables, and a loop's word list, run the
    // commands in their `$( )`, which show. One in a program's own arguments
    // is part of them.
    let sets_only = step.program.is_empty() && step.wrapper.is_none();
    if (sets_only || step.program == "for" || step.program == "select") && depth < SCRIPT_DEPTH {
        for script in &step.substitutions {
            collect(script, found, depth + 1, Some(scope));
        }
    }
    if sets_only {
        return;
    }
    if let Some(script) = step.script.as_ref().filter(|_| depth < SCRIPT_DEPTH) {
        let before = found.said;
        collect(script, found, depth + 1, Some(scope));
        if found.said > before {
            return;
        }
    }
    found.steps += 1;
    let program = step.program.as_str();
    if step.dropped
        || program.is_empty()
        || SETUP.contains(&program)
        // A call of a function the command defined runs its body, which shows.
        || scope.defines(program)
        || (step.after_pipe && FILTERS.contains(&program))
    {
        return;
    }
    found.step(step.spoken());
}

/// One word of a command, without its quotes and escapes, and without what an
/// expansion in it stands for.
#[derive(Default)]
struct Word<'a> {
    text: String,
    /// Some of it was in quotes.
    quoted: bool,
    /// Some of it was behind a `\`.
    escaped: bool,
    /// It holds an expansion, so its text is not all of it.
    expanded: bool,
    /// Its last character is a ksh pattern's operator, as the `@` of `@(a|b)`.
    operator: bool,
    /// The scripts of its `$( )`.
    scripts: Vec<&'a str>,
}

impl Word<'_> {
    fn push(&mut self, text: &str) {
        self.text.push_str(text);
        self.operator = false;
    }

    /// Whether it can be a subcommand: `run`, `rev-list`, `test:unit`.
    fn is_subcommand(&self) -> bool {
        let named = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_:".contains(&b);
        !self.quoted
            && !self.expanded
            && self
                .text
                .starts_with(|first: char| first.is_ascii_lowercase())
            && self.text.bytes().all(named)
    }

    /// Whether it can name the command when none of its steps does.
    fn names_program(&self) -> bool {
        !self.quoted
            && !self.text.is_empty()
            && !self.text.starts_with(['$', '-'])
            && assigned(&self.text).is_none()
            && !LEADING.contains(&self.text.as_str())
            && !WRAPPERS.contains(&self.text.as_str())
    }

    /// Whether a `(` right after it opens an array's words, as in `files=(`.
    fn names_array(&self) -> bool {
        !self.quoted
            && !self.escaped
            && !self.expanded
            && assigned(&self.text).is_some_and(|(name, value)| {
                value.is_empty() && !name.starts_with(|first: char| first.is_ascii_digit())
            })
    }
}

/// What ends a step.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Break {
    Pipe,
    /// `;;`, which ends a `case` branch.
    Case,
    Open,
    Close,
    Other,
}

enum Token<'a> {
    Word(Word<'a>),
    /// A redirection, whose target is the next word.
    Redirect,
    /// The empty `()` of a function.
    Function,
    Break(Break),
    End,
}

/// A here-document whose body starts on the next line.
struct Document {
    delimiter: Vec<u8>,
    strips_tabs: bool,
}

/// A command read word by word, as a shell reads it: a `\` before a newline
/// joins the lines, outside single quotes, comments and here-documents.
struct Reader<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
    /// The command is on one line, so a here-document's body follows the words
    /// of the line that opens it.
    one_line: bool,
    /// The next word is a redirection's target.
    target: bool,
    /// How many parts the reader is inside.
    depth: usize,
    documents: Vec<Document>,
    here_document: bool,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            at: 0,
            one_line: !text.contains('\n'),
            target: false,
            depth: 0,
            documents: Vec::new(),
            here_document: false,
        }
    }

    /// `at` past the line continuations there.
    fn joined(&self, mut at: usize) -> usize {
        while self.bytes.get(at..at + 2) == Some(b"\\\n") {
            at += 2;
        }
        at
    }

    /// Where `operator` ends when it starts at the reader. A line continuation
    /// may stand between its bytes.
    fn operator(&self, operator: &str) -> Option<usize> {
        let mut at = self.at;
        for (index, byte) in operator.bytes().enumerate() {
            if index > 0 {
                at = self.joined(at);
            }
            if self.bytes.get(at) != Some(&byte) {
                return None;
            }
            at += 1;
        }
        Some(at)
    }

    /// The character at the reader, moved past.
    fn character(&mut self) -> &'a str {
        let len = self.text[self.at..]
            .chars()
            .next()
            .map_or(0, char::len_utf8);
        let found = &self.text[self.at..self.at + len];
        self.at += len;
        found
    }

    /// The next word, when the next token is one.
    fn peek_word(&mut self) -> Token<'a> {
        let at = (self.at, self.target);
        match self.next() {
            Token::Word(word) => Token::Word(word),
            _ => {
                (self.at, self.target) = at;
                Token::End
            }
        }
    }

    fn next(&mut self) -> Token<'a> {
        let target = std::mem::take(&mut self.target);
        loop {
            self.at = self.joined(self.at);
            let Some(&byte) = self.bytes.get(self.at) else {
                return Token::End;
            };
            match byte {
                b' ' | b'\t' => self.at += 1,
                b'\n' => {
                    self.at += 1;
                    self.skip_documents();
                    return Token::Break(Break::Other);
                }
                // It starts a word, so it starts a comment.
                b'#' => self.at = self.find(b'\n'),
                b';' | b'|' | b'&' | b')' | b'}' => return self.control(),
                b'(' => {
                    if let Some(end) = self.empty_parens() {
                        self.at = end;
                        return Token::Function;
                    }
                    self.at += 1;
                    return Token::Break(Break::Open);
                }
                b'{' if self
                    .bytes
                    .get(self.at + 1)
                    .is_none_or(|next| b" \t\n".contains(next)) =>
                {
                    self.at += 1;
                    return Token::Break(Break::Other);
                }
                b'<' | b'>' if !self.opens_process() => {
                    if let Some(token) = self.redirect() {
                        return token;
                    }
                }
                _ => {
                    let word = self.word(target);
                    // The `2` of `2>&1`.
                    let redirects = self.bytes.get(self.at).is_some_and(|b| b"<>".contains(b));
                    let digits = !word.quoted && word.text.bytes().all(|b| b.is_ascii_digit());
                    if redirects && digits && !word.text.is_empty() {
                        continue;
                    }
                    return Token::Word(word);
                }
            }
        }
    }

    fn control(&mut self) -> Token<'a> {
        for (operator, end) in [
            (";;&", Break::Case),
            (";;", Break::Case),
            (";&", Break::Case),
            ("||", Break::Other),
            ("|&", Break::Pipe),
            ("|", Break::Pipe),
            ("&&", Break::Other),
            (")", Break::Close),
        ] {
            if let Some(past) = self.operator(operator) {
                self.at = past;
                return Token::Break(end);
            }
        }
        for operator in ["&>>", "&>"] {
            if let Some(past) = self.operator(operator) {
                self.at = past;
                self.target = true;
                return Token::Redirect;
            }
        }
        self.at += 1;
        Token::Break(Break::Other)
    }

    /// Reads a redirection. `None` for a here-document, which leaves nothing
    /// of itself in its step.
    fn redirect(&mut self) -> Option<Token<'a>> {
        if self.operator("<<<").is_none() {
            if let Some(past) = self.operator("<<") {
                return self.document(past).then_some(Token::Break(Break::Other));
            }
        }
        for operator in ["<<<", "<&", "<>", ">>", ">|", ">&", "<", ">"] {
            if let Some(past) = self.operator(operator) {
                self.at = past;
                break;
            }
        }
        self.target = true;
        Some(Token::Redirect)
    }

    /// Whether the `<` or `>` at the reader opens a `<( )` or `>( )`, which is
    /// part of a word.
    fn opens_process(&self) -> bool {
        self.operator("<(").or(self.operator(">(")).is_some()
    }

    /// Past the `()` at the reader, when it holds blanks at most.
    fn empty_parens(&self) -> Option<usize> {
        let mut at = self.joined(self.at + 1);
        while self.bytes.get(at).is_some_and(|b| b" \t".contains(b)) {
            at = self.joined(at + 1);
        }
        (self.bytes.get(at) == Some(&b')')).then_some(at + 1)
    }

    /// The word at the reader. `target`: it is a redirection's, which assigns
    /// nothing.
    fn word(&mut self, target: bool) -> Word<'a> {
        let mut word = Word::default();
        loop {
            self.at = self.joined(self.at);
            let Some(&byte) = self.bytes.get(self.at) else {
                return word;
            };
            match byte {
                b' ' | b'\t' | b'\n' | b';' | b'|' | b'&' | b')' | b'}' => return word,
                b'<' | b'>' => {
                    if !self.opens_process() {
                        return word;
                    }
                    self.at = self.joined(self.at + 1) + 1;
                    self.skip_script();
                    word.expanded = true;
                    word.operator = false;
                }
                b'(' => {
                    if !target && word.names_array() {
                        self.at += 1;
                        self.skip_script();
                        return word;
                    }
                    // A pattern or a glob qualifier of the word, as in
                    // `@(a|b)` and `test(N)`, but not a function's `()`.
                    let empty = self.empty_parens().is_some();
                    if self.at + 1 == self.bytes.len() || (empty && !word.operator) {
                        return word;
                    }
                    self.at += 1;
                    self.skip_plain(b'(', b')', 1);
                    word.expanded = true;
                    word.operator = false;
                }
                b'\'' => {
                    let end = self.find_from(self.at + 1, b'\'');
                    word.push(&self.text[self.at + 1..end]);
                    word.quoted = true;
                    self.at = (end + 1).min(self.bytes.len());
                }
                b'"' => self.double_quoted(&mut word),
                b'\\' => {
                    self.at += 1;
                    let quoted = self.character();
                    word.push(quoted);
                    word.escaped = true;
                }
                b'`' => self.backquoted(&mut word),
                b'$' => self.dollar(&mut word, false),
                b'{' => {
                    self.at += 1;
                    self.skip_plain(b'{', b'}', 1);
                    word.expanded = true;
                    word.operator = false;
                }
                _ => {
                    let character = self.character();
                    word.push(character);
                    word.operator = "@?*+!".contains(character);
                }
            }
        }
    }

    fn double_quoted(&mut self, word: &mut Word<'a>) {
        word.quoted = true;
        self.at += 1;
        loop {
            self.at = self.joined(self.at);
            match self.bytes.get(self.at) {
                None => return,
                Some(b'"') => {
                    self.at += 1;
                    word.operator = false;
                    return;
                }
                Some(b'\\') => {
                    let next = self.bytes.get(self.at + 1);
                    if next.is_none_or(|next| !b"$`\"\\".contains(next)) {
                        word.push("\\");
                    }
                    self.at += 1;
                    let quoted = self.character();
                    word.push(quoted);
                }
                Some(b'`') => self.backquoted(word),
                Some(b'$') => self.dollar(word, true),
                Some(_) => {
                    let character = self.character();
                    word.push(character);
                }
            }
        }
    }

    /// A `` `script` ``, which is a `$( )` in the older spelling.
    fn backquoted(&mut self, word: &mut Word<'a>) {
        let start = self.at + 1;
        let mut end = start;
        while end < self.bytes.len() && self.bytes[end] != b'`' {
            end += if self.bytes[end] == b'\\' { 2 } else { 1 };
        }
        // Past an escaped character of more than one byte is inside it.
        end = end.min(self.bytes.len());
        while !self.text.is_char_boundary(end) {
            end += 1;
        }
        word.scripts.push(&self.text[start..end]);
        word.expanded = true;
        word.operator = false;
        self.at = (end + 1).min(self.bytes.len());
    }

    /// What the `$` at the reader opens.
    fn dollar(&mut self, word: &mut Word<'a>, in_quotes: bool) {
        word.operator = false;
        if let Some(past) = self.operator("$((") {
            self.at = past;
            self.skip_plain(b'(', b')', 2);
            word.expanded = true;
        } else if let Some(past) = self.operator("$(") {
            self.at = past;
            let end = match self.skip_script() {
                true => self.at - 1,
                false => self.at,
            };
            word.scripts.push(&self.text[past..end]);
            word.expanded = true;
        } else if let Some(past) = self.operator("${") {
            self.at = past;
            self.skip_plain(b'{', b'}', 1);
            let inner = self.text[past..self.at].trim_end_matches('}');
            let name = |b: u8| b == b'_' || b.is_ascii_alphanumeric();
            if !inner.is_empty() && inner.bytes().all(name) {
                word.push("$");
                word.push(inner);
            } else {
                word.expanded = true;
            }
        } else if !in_quotes && self.bytes.get(self.at + 1) == Some(&b'\'') {
            // `$'it\'s'`: a `\` quotes the character after it here.
            self.at += 2;
            word.quoted = true;
            while let Some(&byte) = self.bytes.get(self.at) {
                if byte == b'\'' {
                    self.at += 1;
                    return;
                }
                if byte == b'\\' {
                    self.at += 1;
                }
                let character = self.character();
                word.push(character);
            }
        } else {
            self.at += 1;
            word.push("$");
        }
    }

    /// Past the `)` that ends the script the reader is in, and whether one
    /// does.
    fn skip_script(&mut self) -> bool {
        if self.depth == PART_DEPTH {
            return self.count_to(b'(', b')', 1);
        }
        self.depth += 1;
        let target = std::mem::take(&mut self.target);
        let mut open = 0usize;
        let closed = loop {
            match self.next() {
                Token::End => break false,
                Token::Break(Break::Open) => open += 1,
                Token::Break(Break::Close) if open == 0 => break true,
                Token::Break(Break::Close) => open -= 1,
                _ => {}
            }
        };
        self.target = target;
        self.depth -= 1;
        closed
    }

    /// Past the `close` that ends a part whose words are no command's --
    /// arithmetic, a pattern, `${ }` -- `open` of which are open: a `#` in one
    /// starts no comment and a `<<` opens no document. Quotes, a `\` and a
    /// `$( )` keep their rule.
    fn skip_plain(&mut self, open: u8, close: u8, mut count: usize) {
        if self.depth == PART_DEPTH {
            self.count_to(open, close, count);
            return;
        }
        self.depth += 1;
        let mut inside = Word::default();
        while let Some(&byte) = self.bytes.get(self.at) {
            match byte {
                b'\'' => {
                    let end = self.find_from(self.at + 1, b'\'');
                    self.at = (end + 1).min(self.bytes.len());
                }
                b'"' => self.double_quoted(&mut inside),
                b'\\' => {
                    self.at += 1;
                    self.character();
                }
                b'$' if self.operator("$(").is_some() => self.dollar(&mut inside, true),
                _ => {
                    self.at += 1;
                    if byte == open {
                        count += 1;
                    } else if byte == close {
                        count -= 1;
                        if count == 0 {
                            break;
                        }
                    } else if byte == b'\n' {
                        self.skip_documents();
                    }
                }
            }
        }
        self.depth -= 1;
    }

    /// Past the `close` that ends a part too deep to read, `count` of which
    /// are open: brackets and quotes are counted, and nothing calls itself.
    fn count_to(&mut self, open: u8, close: u8, count: usize) -> bool {
        let mut ends = vec![close; count];
        while let Some(&byte) = self.bytes.get(self.at) {
            self.at += 1;
            let end = ends.last().copied().unwrap_or(close);
            match byte {
                b'\\' => {
                    self.at = (self.at + 1).min(self.bytes.len());
                }
                _ if byte == end => {
                    ends.pop();
                    if ends.is_empty() {
                        return true;
                    }
                }
                b'$' if self.bytes.get(self.joined(self.at)) == Some(&b'(') => {
                    ends.push(b')');
                    self.at = self.joined(self.at) + 1;
                }
                _ if end == b'"' => {}
                b'\'' => self.at = (self.find(b'\'') + 1).min(self.bytes.len()),
                b'"' => ends.push(b'"'),
                _ if byte == open || (byte == b'(' && end == b')') => {
                    ends.push(if byte == b'(' { b')' } else { close });
                }
                _ => {}
            }
        }
        while !self.text.is_char_boundary(self.at) {
            self.at += 1;
        }
        false
    }

    fn find(&self, byte: u8) -> usize {
        self.find_from(self.at, byte)
    }

    /// Where `byte` is at or after `from`, or the end.
    fn find_from(&self, from: usize, byte: u8) -> usize {
        self.bytes[from..]
            .iter()
            .position(|found| *found == byte)
            .map_or(self.bytes.len(), |found| from + found)
    }

    /// Reads a here-document's delimiter, whose `<<` ends at `past`, and says
    /// whether its body is over too: in a command on one line it follows, up
    /// to the delimiter as a word of its own or to the end, and what comes
    /// after it starts a new line.
    fn document(&mut self, past: usize) -> bool {
        self.at = self.joined(past);
        let strips_tabs = self.bytes.get(self.at) == Some(&b'-');
        self.at += usize::from(strips_tabs);
        self.at = self.joined(self.at);
        while self.bytes.get(self.at).is_some_and(|b| b" \t".contains(b)) {
            self.at = self.joined(self.at + 1);
        }
        let delimiter = self.delimiter();
        if delimiter.is_empty() {
            return false;
        }
        self.here_document = true;
        if !self.one_line {
            self.documents.push(Document {
                delimiter,
                strips_tabs,
            });
            return false;
        }
        let rest = &self.bytes[self.at..];
        let len = delimiter.len();
        let end = (1..rest.len()).find(|&at| {
            rest[at - 1] == b' '
                && rest[at..].starts_with(&delimiter)
                && matches!(rest.get(at + len), None | Some(b' '))
        });
        self.at = end.map_or(self.bytes.len(), |end| self.at + end + len);
        true
    }

    /// The delimiter at the reader: one word, its quotes and escapes taken
    /// out.
    fn delimiter(&mut self) -> Vec<u8> {
        let mut delimiter = Vec::new();
        let mut quote = 0u8;
        while let Some(&byte) = self.bytes.get(self.at) {
            let next = self.bytes.get(self.at + 1).copied();
            match byte {
                b'\n' => break,
                b'\\' if quote != b'\'' => {
                    // In double quotes a `\` stays before most characters.
                    if quote == b'"' && next.is_some_and(|n| !b"\n\"\\$`".contains(&n)) {
                        delimiter.push(byte);
                    } else {
                        self.at += 1;
                        delimiter.extend(next.filter(|n| *n != b'\n'));
                    }
                }
                _ if quote != 0 && byte == quote => quote = 0,
                b'\'' | b'"' if quote == 0 => quote = byte,
                b' ' | b'\t' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' if quote == 0 => {
                    break
                }
                _ => delimiter.push(byte),
            }
            self.at += 1;
        }
        self.at = self.at.min(self.bytes.len());
        delimiter
    }

    /// Past the bodies of the documents the line before opened, each up to and
    /// with the line that is its delimiter, `\r` and all.
    fn skip_documents(&mut self) {
        for document in std::mem::take(&mut self.documents) {
            while self.at < self.bytes.len() {
                let end = self.find(b'\n');
                let mut line = &self.bytes[self.at..end];
                if document.strips_tabs {
                    let tabs = line.iter().take_while(|b| **b == b'\t').count();
                    line = &line[tabs..];
                }
                self.at = (end + 1).min(self.bytes.len());
                if line == document.delimiter {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The short form as plain text, or `(own text)`.
    fn short(command: &str) -> String {
        Steps::of(command)
            .short(command)
            .map_or("(own text)".to_string(), |named| spoken(&named))
    }

    fn spoken(named: &Named) -> String {
        let mut out = String::new();
        if named.earlier > 0 {
            out.push_str(&format!("+{}, ", named.earlier));
        }
        out.push_str(&named.steps.join(", "));
        if named.more > 0 {
            out.push_str(&format!(" +{} more", named.more));
        }
        out
    }

    /// Every command in `commands` reads as `echo, ls`.
    fn all_echo_then_ls(commands: &[&str]) {
        for command in commands {
            assert_eq!(short(command), "echo, ls", "{command}");
        }
    }

    #[test]
    fn a_long_command_shows_its_steps_in_short_form() {
        for (command, expected) in [
            ("cd desktop && npm ci --no-audit --no-fund --loglevel=error && npm run build -- --mode production", "npm ci, npm run build"),
            ("gh issue list -R vercel-labs/fx --state open --limit 300 --json number,title,labels --jq 'length'; gh label list -R vercel-labs/fx", "gh issue list, gh label list"),
            ("cd desktop && git status --short --branch && git log --oneline -5", "git status, git log"),
            ("git fetch origin --quiet && git rev-list --left-right --count HEAD...origin/main", "git fetch origin, git rev-list"),
            // Variables, wrappers, redirections and output filters drop out.
            ("FORCE_COLOR=0 CI=1 timeout 300 zig build test --summary all 2>&1 | tail -20", "zig build test"),
            ("git -C /Users/example/fx worktree add --detach /Users/example/worktrees/task origin/main", "git worktree add"), // local-path-ok: a placeholder home
            ("cd tests/e2e && FX_SOUND=0 bun test tui-tool-story.test.ts", "bun test"),
            ("cd /tmp && sh ./scripts/run-everything.sh --verbose", "sh run-everything.sh"),
            ("make; echo \"exit: $?\"", "make, echo"),
            ("for i in $(seq 1 96); do printf 'marker %03d\\n' \"$i\"; sleep 0.03; done", "seq, printf, sleep"),
            ("echo \"$(date)\" started && npm test -- --run --reporter=dot --bail", "echo, npm test"),
            ("cat AGENTS.md && printf 'executed\\n' >> executions.log", "cat, printf"),
            // A command's own functions show their bodies, not their calls.
            ("p() { sed -n \"$2,+20p\" \"$1\"; }; p src/a.zig 675; p src/b.zig 86; p src/c.zig 857", "sed"),
            ("function show { cat \"$1\"; }; show src/a.zig; show src/b.zig; rg -n retry src", "cat, rg"),
            // A comment runs to the end of its line.
            ("# large lifecycle\nprintf 'LARGE_MARKER\\n' && seq 1 200000 > /dev/null", "printf, seq"),
            ("npm test -- --run --reporter=dot --bail # watch the flaky one && retry", "npm test"),
            // A shell's `-c` script shows its own steps.
            ("sh -c 'printf \"CTRL_O_LIVE_HEAD\\n\"; sleep 1; printf \"CTRL_O_LIVE_TAIL\\n\"'", "printf, sleep, printf"),
            ("zsh -lc 'for i in {1..80}; do printf \"%03d\\n\" \"$i\"; done; sleep 2; : > done.txt'", "printf, sleep"),
            ("bash -c \"cd desktop && npm ci && npm run build -- --mode production\"", "npm ci, npm run build"),
            // A `{ ...; }` group is not an expansion, so its commands show.
            ("{ make lint; make test; } 2>&1 | tail -40 && echo \"${status:-ok}\"", "make lint, make test, echo"),
            ("$(git rev-parse --show-toplevel)/scripts/check.sh --fast && make lint", "check.sh, make lint"),
            ("exec python3 '/Users/example/fx/terminal-session-fixture.py' '/Users/example/fx/state.json'", "python3 terminal-session-fixture.py"), // local-path-ok: a placeholder home
            ("cat <<'EOF' > notes.txt\nfirst line && more\nEOF\nsleep 300", "cat, sleep"),
            ("printf ok && printf '%s' alpha-beta-gamma-delta-epsilon-zeta-eta-theta >/dev/null", "printf"),
            ("make && npm test && cargo build --release && go vet ./... && zig build", "make, npm test, cargo build +2 more"),
            // Loops and conditions show the commands inside them.
            ("while true; do curl -s localhost:3000 && break; sleep 1; done", "curl, sleep"),
            ("if [ -f package.json ]; then npm test; fi", "npm test"),
            ("for f in src/*.zig; do zig fmt --check \"$f\"; done", "zig fmt"),
            // Short one-step commands stay whole.
            ("git status --short --branch", "(own text)"),
            ("pwd", "(own text)"),
            ("sh test.sh", "(own text)"),
            ("cd desktop", "(own text)"),
        ] {
            assert_eq!(short(command), expected, "{command}");
        }
    }

    #[test]
    fn the_short_form_names_only_the_commands_a_command_runs() {
        let loop_and_lists = "w=/srv/worktrees/cell-suffix; mb=$(git -C $w merge-base origin/main HEAD); \
            for f in $(git -C $w diff --name-only $mb HEAD -- src); do echo \"$f $(git -C $w diff $mb HEAD -- $f | \
            grep -c -E '^\\+test \"')\"; done; 69c=$(python3 -c \"import json;print(len(json.load(open('$w/scripts/pgso/corpus.json'))\
            .get('scenarios',[])))\" 2>/dev/null); echo \"corpus=${69c:-n/a}\"";
        for (command, expected) in [
            // A variable is not a command, and a statement that only sets
            // variables names none.
            ("AI_GATEWAY_API_KEY=x echo hi; rm f", "echo, rm"),
            ("N=~/notes/2080; M=1; cat $N/a.txt | wc -l && make lint", "cat, make lint"),
            ("N=1; M=2", "command"),
            // env's `-u NAME` names a variable, not the program env runs.
            ("env -u AI_GATEWAY_API_KEY -u AI_GATEWAY_TEST_API_KEY HOME=$T bun test tui-resume.test.ts", "bun test"),
            // A program a variable holds shows by its name.
            ("R=~/bin/review; $R status 2>&1 | tail -8; $R start 1634", "review status, review start"),
            ("R=~/bin/review; ${R} status; ls", "review status, ls"),
            // A here-document's body never shows, in a short command too, and
            // in one put on one line or cut short.
            ("python3 - <<'EOF'\ns = open(\"/tmp/followup-unit.sh\").read()\nprint(s)\nEOF", "python3"),
            ("python3 - <<'EOF' s = open(\"/tmp/followup-unit.sh\").read() print(s) EOF", "python3"),
            ("cat > f <<'EOF'\nit's\nEOF", "cat"),
            ("N=~/notes/2080; cat > $N/a.sh <<'EOF' set -u # Builds this side's fx the way", "cat"),
            // A loop's word list and a statement that only sets variables run
            // the commands in their `$( )`; one in a program's arguments is
            // part of them.
            (loop_and_lists, "git merge-base, git diff, echo +2 more"),
            ("echo \"started $(date)\" && npm test", "echo, npm test"),
            ("d=`git rev-parse HEAD`; make lint", "git rev-parse, make lint"),
            // Quotes inside a `$( )` inside quotes, a comment with an
            // apostrophe, and lines a backslash continues.
            ("for m in Debug ReleaseSafe; do echo \"== $m: $(zig build test -Doptimize=$m 2>&1 | grep -E \"passed|' failed\" | head -6)\"; done", "echo"),
            ("# don't print anything yet\nmake lint\nmake test", "make lint, make test"),
            ("gh pr create --draft --base main \\\n  --title \"Fix rows\" \\\n  --body \"$(cat <<'EOF'\n## Summary\n\nIt's done.\nEOF\n)\"", "gh pr create"),
            // A case pattern, an array, a process substitution, a glob
            // qualifier, and the rest of a word after a `$( )` run nothing.
            ("for f in $(ls); do case $f in *.sh) bash run.sh;; *.py) python3 run.py;; esac; done", "ls, bash run.sh, python3 run.py"),
            ("files=(LICENSE quickjs.c quickjs.h); cp ${files[@]} dst/ && ls dst", "cp, ls"),
            ("diff <(git show HEAD:AGENTS.md) AGENTS.md > /dev/null && echo same", "diff, echo"),
            ("for f in .zig-cache/o/*/test(N.om[1,4]); do nm \"$f\" | grep -c ubsan; done", "nm"),
            ("out=/tmp/gate-$(cat slug.txt)-$ts-$(cut -c1-12 sha.txt).md; echo \"$out\" > /tmp/report.txt", "cat, cut, echo"),
            // A command cut short inside a quote still names its program.
            ("echo 'unclosed && ls -la /a/very/long/path/that/goes/on/and/on/for/a/while", "echo"),
            // ANSI-C quotes hold an escaped quote.
            ("printf $'it\\'s; rm x' && ls -la", "printf, ls"),
            // An option is no program's name.
            ("$(which review) --fast --and-more-of-them --until-the-command-is-long; N=1", "which"),
        ] {
            assert_eq!(short(command), expected, "{command}");
        }
    }

    #[test]
    fn a_here_document_ends_its_step_whatever_it_says() {
        let opened_pr = "cd \"$(cat /tmp/work/dir)\"; b=fix-notes; cat > /tmp/work/body.md <<'EOF'\n## Summary\n\n\
            - That row now says why, as core's status counts it: `Couldn't run ls, printf \u{b7} 2 invalid fields`.\nEOF\n\
            url=$(gh pr create --draft --head \"$b\" --title \"Say why\" --body-file /tmp/work/body.md 2>&1 | tail -1); echo \"$url\"; \
            n=$(echo \"$url\" | grep -o '[0-9]*$'); echo $n > /tmp/work/pr; gh pr view $n --json isDraft -q '\"draft=\\(.isDraft)\"'; \
            gh pr view $n --json body -q .body | grep -c Summary || true";
        for (command, expected) in [
            (opened_pr, "cat, gh pr create, echo +1 more"),
            (
                "cat > notes.md <<'EOF'\nThe model's notes\nEOF\nwc -l notes.md",
                "cat, wc",
            ),
            // Two documents on one line, one with its tabs taken out.
            (
                "cat <<A <<-\"B\" > x\na's\nA\n\tb's\n\tB\nwc -l x",
                "cat, wc",
            ),
            // A shift in arithmetic and a here-string open no document.
            ("echo $((1 << 2))\nls -la", "echo, ls"),
            ("grep x <<< \"it's\" && wc -l y", "grep, wc"),
            // `<<` inside quotes or a comment opens no document either.
            ("echo \"a << b\" # c << d\nls -la", "echo, ls"),
            ("wc -c <<< \"it's\"\nls >/dev/null", "wc, ls"),
            // A word on the opening line that matches the delimiter closes
            // nothing: the body was on the lines after it.
            (
                "cat <<EOF > f.txt; echo EOF\nbody it's\nEOF\nls >/dev/null",
                "cat, echo, ls",
            ),
            // On one line the document still ends its step at the delimiter.
            ("cat <<'EOF' launch marker line EOF sleep 300", "cat, sleep"),
            // A `\r` is part of the delimiter, so `EOF` alone closes nothing.
            ("cat <<EOF\rX\nEOF\nls -la", "cat"),
            ("cat <<EOF\r\nhello\r\nEOF\r\nls -la", "cat, ls"),
            ("cat <<-EOF\r\n\thello\r\n\tEOF\r\nls -la", "cat, ls"),
            ("cat <<'EOF\r'\nhello\nEOF\r\nls -la", "cat, ls"),
            ("cat <<EOF\nhello\nEOF\r\nls -la", "cat"),
            // A double-quoted delimiter reads its escapes as the shell does.
            (
                "cat <<\"E\\\nOF\"\nThe model's notes\nEOF\nwc -l notes.md",
                "cat, wc",
            ),
            (
                "cat <<\"E\\\"F\"\nThe model's notes\nE\"F\nwc -l notes.md",
                "cat, wc",
            ),
            (
                "cat <<\"E\\\\F\"\nThe model's notes\nE\\F\nwc -l notes.md",
                "cat, wc",
            ),
            (
                "cat <<\"E\\xF\"\nThe model's notes\nE\\xF\nwc -l notes.md",
                "cat, wc",
            ),
            (
                "cat <<\"E\\$F\"\nThe model's notes\nE$F\nwc -l notes.md",
                "cat, wc",
            ),
            (
                "cat <<\"E\\`F\"\nThe model's notes\nE`F\nwc -l notes.md",
                "cat, wc",
            ),
        ] {
            assert_eq!(short(command), expected, "{command}");
        }
    }

    #[test]
    fn a_line_continuation_joins_the_bytes_around_it() {
        for (command, expected) in [
            // `a\<newline>#b` is the word `a#b`, not a comment.
            ("echo a\\\n#b; ls -la", "echo, ls"),
            // After an escaped `\` the newline is one, and `#b` a comment.
            ("echo a\\\\\n#b; ls -la", "(own text)"),
            ("echo $\\\n((1 << 2))\nls -la", "echo, ls"),
            ("x=\"$\\\n(id; ls)\"; wc -l x", "id, ls, wc"),
            // A `\` that ends a comment or a document's line joins nothing.
            ("echo hi # comment\\\n# second; ls -la", "(own text)"),
            ("cat <<'EOF\\'\nhi\nEOF\\\n# comment; ls -la", "cat"),
            (
                "echo $(( $(printf \"\\\\\n\" | wc -c) ))\nls -la",
                "echo, ls",
            ),
            ("echo $((1 <<\\\n 2))\nls -la", "echo, ls"),
            (
                "cat <\\\n<'EOF'\nThe model's notes\nEOF\nwc -l notes.md",
                "cat, wc",
            ),
            ("grep x <\\\n<\\\n< \"it's\" && wc -l y", "grep, wc"),
            ("files+\\\n=(a # it's\n b); ls -la; wc -l y", "ls, wc"),
            ("# a\\\n(ls)\nwc -l y", "ls, wc"),
            ("echo a\\\\\n(ls)\nwc -l y", "echo, ls, wc"),
        ] {
            assert_eq!(short(command), expected, "{command}");
        }
        // Each command reads as it does without the continuation, also past
        // the depth parts are read to.
        let deep = "$(".repeat(PART_DEPTH + 1);
        let closed = ")".repeat(PART_DEPTH + 1);
        let at_depth = |inner: &str| format!("echo {deep}\"{inner}\"{closed}; wc -l x");
        for (split, joined) in [
            ("x=$\\\n(id; ls); wc -l x", "x=$(id; ls); wc -l x"),
            (&*at_depth("$\\\n(echo \")\")"), &*at_depth("$(echo \")\")")),
            ("cat <\\\n(ls a) b\nwc -l b", "cat <(ls a) b\nwc -l b"),
            (
                "tee >\\\n\\\n(wc -l) < a\nls -la",
                "tee >(wc -l) < a\nls -la",
            ),
            (
                "grep x <\\\n<\\\n< \"it's\" && wc -l y",
                "grep x <<< \"it's\" && wc -l y",
            ),
            (
                "cat <<\\\n-EOF\n\tThe model's notes\n\tEOF\nwc -l notes.md",
                "cat <<-EOF\n\tThe model's notes\n\tEOF\nwc -l notes.md",
            ),
            (
                "cat << \\\nEOF\nThe model's notes\nEOF\nwc -l notes.md",
                "cat << EOF\nThe model's notes\nEOF\nwc -l notes.md",
            ),
            (
                "cat <<E\\\nOF\nThe model's notes\nEOF\nwc -l notes.md",
                "cat <<EOF\nThe model's notes\nEOF\nwc -l notes.md",
            ),
            (
                "files=\\\n(a b); ls -la; wc -l y",
                "files=(a b); ls -la; wc -l y",
            ),
            (
                "files\\\n=(a # it's\n b); ls -la; wc -l y",
                "files=(a # it's\n b); ls -la; wc -l y",
            ),
            (
                "files\\\n+=(a # it's\n b); ls -la; wc -l y",
                "files+=(a # it's\n b); ls -la; wc -l y",
            ),
            (
                "fi\\\nles=(a # it's\n b); ls -la; wc -l y",
                "files=(a # it's\n b); ls -la; wc -l y",
            ),
            ("ls *\\\n(N)\nwc -l y", "ls *(N)\nwc -l y"),
            ("ls *(\\\nN)\nwc -l y", "ls *(N)\nwc -l y"),
        ] {
            assert_eq!(short(split), short(joined), "{split}");
        }
    }

    #[test]
    fn a_part_of_a_word_hides_no_step_after_it() {
        // What `sh`, `bash` (with extglob) and `zsh` read in each: the word
        // goes on after a `$( )`, a `<( )`, arithmetic or a pattern, so a `#`
        // right after one starts no comment, and quotes inside one are its
        // own. A comment inside one runs to its newline.
        all_echo_then_ls(&[
            "echo \"$(( $(printf \"\\\\\n\" | wc -c) ))\"\nls -la",
            "echo \"$(( $(printf \"; rm x\") ))\"\nls -la",
            "echo \"$(( 2 \\) ))\"\nls -la",
            "echo \"$(( $(printf \")))\" | wc -c) ))\"\nls -la",
            "echo $(( $(printf \"(\" | wc -c) ))\nls -la",
            "echo $(( $(printf ')' | wc -c) ))\nls -la",
            "echo $(( $(printf '\\' | wc -c) ))\nls -la",
            "echo $(( 1 + $(echo 2 # don't\n) ))\nls -la",
            "echo $(( 1 + $( # don't\necho 2\n) ))\nls -la",
            "echo $(( 16#ff + 1 ))\nls -la",
            "echo $(( 1 + $(echo 2#1) ))\nls -la",
            "echo $(( 1 + $(printf %s $(echo 1)#2 | wc -c) ))\nls -la",
            "echo $(( 1 + $(printf %s \"$(echo 1)\"#2 | wc -c) ))\nls -la",
            "echo $(( 1 + $(printf %s $(( 1 + $(echo 2) ))#2 | wc -c) ))\nls -la",
            "echo $(( 1 + $(printf %s 'a'#2 | wc -c) ))\nls -la",
            "echo $(( $( (echo 2)# don't\n) ))\nls -la",
            "echo $(( 1 + $(printf %s <(echo 1)#2 | wc -c) ))\nls -la",
            "echo $(( 1 + $(printf %s >(cat >/dev/null)#2 | wc -c) ))\nls -la",
            "echo $(( 1 + $(printf %s <(echo 1)\\\n#2 | wc -c) ))\nls -la",
            "echo \"$(( $(echo \"$(printf \")))\" | wc -c)\") ))\"\nls -la",
            "echo $(( $(echo \"$(printf \")\")\" | wc -c) ))\nls -la",
            "echo $(( $(echo \"$(( 1 + $(printf \")\" | wc -c) ))\") ))\nls -la",
            "echo $(echo 1)#2; ls -la",
            "echo $(( 1 + 1 ))#2; ls -la",
            "echo $(printf %s $(echo 1)#2 | wc -c)\nls -la",
            "echo <(echo 1)#2; ls -la",
            "echo >(cat >/dev/null)#2; ls -la",
            "echo $(echo 1)\\\n#2; ls -la",
            // A blank before the `#`, or a subshell's `)`, still starts a
            // comment, which hides the `rm`.
            "echo $(echo 1) #2; rm -rf x\nls -la",
            "echo <(echo 1) #2; rm -rf x\nls -la",
            "(echo 2)#2; rm -rf x\nls -la",
            "(echo # don't\n)\nls -la",
            // A blank or an operator that a `\` quotes is part of its word.
            "echo x\\ #notacomment; ls -la",
            "echo x\\;#notacomment; ls -la",
            "echo x\\\\ # don't\nls -la",
            "echo a # x\\\n# don't\nls -la",
        ]);
    }

    #[test]
    fn a_pattern_an_array_and_a_function_keep_their_own_comment_rules() {
        all_echo_then_ls(&[
            // A glob qualifier or pattern right after a word is part of it.
            "echo test(N)#2; ls -la",
            "echo @(a|b)#2; ls -la",
            "echo $(( 1 + $(printf %s test(N)#2 | wc -c) ))\nls -la",
            "echo $(( 1 + $(printf %s @(a|b)#2 | wc -c) ))\nls -la",
            "echo $(( 1 + $(printf %s @(a|@(b|c))#2 | wc -c) ))\nls -la",
            "shopt -s extglob\necho @(a|b)#2; ls -la",
            "echo $(( $(f() { echo 2; }; f) ))\nls -la",
            "shopt -s extglob\necho @(#a|b)#2; ls -la",
            "shopt -s extglob\necho @(a|#b)#2; ls -la",
            "shopt -s extglob\necho +(#a)x; ls -la",
            "echo test(#qN); ls -la",
            "echo x\\ (#qN); ls -la",
            "echo x\\;(#qN); ls -la",
            "echo $(( $(printf %s x\\ (#qN) | wc -c) ))\nls -la",
            "echo $(( $(printf %s x\\;(#qN) | wc -c) ))\nls -la",
            "echo $(echo /tmp)(N)#2; ls -la",
            "echo /tmp(N)(.)#2; ls -la",
            "echo $(( $(printf %s /tmp(N)(.)#2 | wc -c) ))\nls -la",
            "echo $(( $(printf %s $(echo /tmp)(N)#2 | wc -c) ))\nls -la",
            "echo $(( $(printf %s /tmp\\ (N)#2 | wc -c) ))\nls -la",
            // A `#` that starts a word in an array's words is a comment, and
            // so is one right after the array.
            "echo $(( $(a=(\n 1 # don't\n 2\n); echo ${#a[@]}) ))\nls -la",
            "echo $(( $(a+=(\n 1 # don't\n 2\n); echo ${#a[@]}) ))\nls -la",
            "echo $(( $(a=( 1 # ) don't\n 2 ); echo ${#a[@]}) ))\nls -la",
            "echo $(( $(a=\\\n(\n 1 # don't\n 2\n); echo ${#a[@]}) ))\nls -la",
            "echo $(( $(a\\\n=(\n 1 # don't\n 2\n); echo ${#a[@]}) ))\nls -la",
            "echo $(( $(a+\\\n=(\n 1 # don't\n 2\n); echo ${#a[@]}) ))\nls -la",
            "echo $(( $(a=(1 2)# don't\necho ${#a[@]}) ))\nls -la",
            // A function's empty `()`, also with a blank in it.
            "echo $(( $(f( )# don't\n{ echo 2; }; f) ))\nls -la",
            "echo $(f( )# don't\n{ echo 2; }; f)\nls -la",
            // An array after the here-string `-`.
            "echo $(( $(<<<- a=(\n 1 # don't\n 2\n); echo ${#a[@]}) ))\nls -la",
            "<<<- a=(1 # don't\n); echo hi; ls -la",
            // `name=( )` as a redirection's target is a pattern.
            "echo hi > a=(x)#2; ls -la",
            "echo hi >| a=(x)#2; ls -la",
            "echo $(( $(echo hi > a=(x)#2; echo 1) ))\nls -la",
            // So it is after a quoted blank or a digit first.
            "echo x\\ a=(#qN); ls -la",
            "echo 1a=(#qN); ls -la",
            "echo x\\;a=(#qN); ls -la",
            // A `\` that ends a comment joins no array's name or `(`.
            "# a=\\\n(echo subshell_ok)\nls -la",
            "#\\\na=(\n 1 # don't\n 2\n); echo ${#a[@]}\nls -la",
            "# path/to/dir\\\na=(\n 1 # don't\n 2\n); echo ${#a[@]}\nls -la",
            "echo $(( $(\n#\\\na=(\n 1 # don't\n 2\n); echo ${#a[@]}) ))\nls -la",
            "# c\na\\\n=(\n 1 # don't\n 2\n); echo ${#a[@]}\nls -la",
            "echo $(( $( # x\\\n(echo 1 # don't\n) ) ))\nls -la",
            "echo $(( $( # x\\\n\\\n(echo 1 # don't\n) ) ))\nls -la",
            // A ksh pattern of blanks or of nothing is a pattern.
            "shopt -s extglob\necho @( )#2; ls -la",
            "shopt -s extglob\necho *( )#2; ls -la",
            "shopt -s extglob\necho +( )#2; ls -la",
            "shopt -s extglob\necho !( )#2; ls -la",
            "shopt -s extglob\necho ?( )#2; ls -la",
            "shopt -s extglob\necho @(\t)#2; ls -la",
            "shopt -s extglob\necho @()#2; ls -la",
            "shopt -s extglob\necho ${x#@( )#2}; ls -la",
            "shopt -s extglob\necho $(( $(printf %s @( )#2 | wc -c) ))\nls -la",
            // A `\` before the operator makes the `()` a function's.
            "echo $(f\\@()# don't\n{ echo 2; }; f@)\nls -la",
            "echo $(f\\@( )# don't\n{ echo 2; }; f@)\nls -la",
            "echo $(f\\*\\\n( )# don't\n{ echo 2; }; f\\*)\nls -la",
            "echo $(( $(f\\@( )# don't\n{ echo 2; }; f@) ))\nls -la",
            "echo $(f\\?()# don't\n{ echo 2; }; f\\?)\nls -la",
            "echo $(f\\+( )# don't\n{ echo 2; }; f+)\nls -la",
            "echo $(f\\!()# don't\n{ echo 2; }; f!)\nls -la",
            "shopt -s extglob\necho f\\\\@( )#2; ls -la",
            "shopt -s extglob\necho f\\\\?( )#2 f\\\\+()#2 f\\\\!( )#2; ls -la",
            "shopt -s extglob\necho $(( $(printf %s f\\\\@( )#2 | wc -c) ))\nls -la",
        ]);
        for command in [
            "cat <<'a=\\'\nhi\na=\\\n(echo subshell_ok)\nls -la",
            "cat <<'x-y\\'\nhi\nx-y\\\na=(\n 1 # don't\n 2\n); echo ${#a[@]}\nls -la",
        ] {
            assert_eq!(short(command), "cat, echo, ls", "{command}");
        }
        // `{\recho` is one word to the shell, not a `{ ... }` group.
        assert_eq!(short("{\recho a; }\nls -la"), "(own text)");
        assert_eq!(short("{ echo a; }\nls -la"), "echo, ls");
        assert_eq!(Steps::of("CI=1\rpython3").name, UNNAMED);
        assert_eq!(Steps::of("CI=1 python3").name, "python3");
    }

    #[test]
    fn a_command_nested_or_repeated_without_end_is_read_in_bounded_time() {
        let started = std::time::Instant::now();
        let levels = 50_000;
        let closes = ")".repeat(levels);
        let steps = 20_000;
        let numbered = |make: &dyn Fn(usize) -> String| (0..steps).map(make).collect::<String>();
        for (command, expected) in [
            // Never closed, as in a command cut short or a hostile one.
            (format!("echo {}x", "$(".repeat(levels)), "echo"),
            (format!("echo {}x", "\"$(".repeat(levels)), "echo"),
            // Closed, so the steps after the part still show.
            (
                format!("echo {}x{closes}; ls -la", "$(".repeat(levels)),
                "echo, ls",
            ),
            (
                format!("diff {}x{closes} b; ls -la", "<(".repeat(levels)),
                "diff, ls",
            ),
            (
                format!("files=({}x{closes}); ls -la", "$(".repeat(levels)),
                "ls",
            ),
            (format!("echo {}x; ls -la", "${a:-".repeat(levels)), "echo"),
            (format!("echo {}x; ls -la", "$((".repeat(levels)), "echo"),
            (format!("{}echo done", "a=$(b); ".repeat(steps)), "b, echo"),
            (
                format!(
                    "R=/opt/tools/bin/review; {}{}",
                    numbered(&|index| format!("v{index}=1; ")),
                    "$R status; ".repeat(steps)
                ),
                "review status",
            ),
            (
                format!(
                    "{}f1; f2; ls -la",
                    numbered(&|index| format!("f{index}() {{ make; }}; "))
                ),
                "make, ls",
            ),
        ] {
            assert_eq!(short(&command), expected, "{}", &command[..40]);
        }
        // Two orders over what it takes, so a busy machine passes and a walk
        // over everything before each step does not.
        assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());

        // What is kept is bounded too, whatever the command holds.
        let many = Steps::of(&numbered(&|index| format!("p{index}; ")));
        assert_eq!(many.last.len(), LAST_KEPT);
        assert_eq!(many.earlier, steps - LAST_KEPT);
        let long = Steps::of(&"\u{e9}".repeat(4 << 20));
        assert!(long.first[0].len() <= STEP_BYTES + "\u{2026}".len());
    }

    #[test]
    fn a_row_drops_the_newest_named_step_first_and_a_shared_row_the_oldest() {
        let five =
            Steps::of("make && npm test && cargo build --release && go vet ./... && zig build")
                .short("make && npm test && cargo build --release && go vet ./... && zig build")
                .expect("a long command");
        assert_eq!(spoken(&five), "make, npm test, cargo build +2 more");
        let two = five.fewer().expect("two steps left");
        assert_eq!(spoken(&two), "make, npm test +3 more");
        assert_eq!(spoken(&two.fewer().expect("one left")), "make +4 more");
        assert_eq!(two.fewer().and_then(|one| one.fewer()), None);

        // A shared row names the newest, each once where it last ran.
        let calls: Vec<Steps> = [
            "echo a",
            "cat notes.md",
            "git status",
            "sed -n 1p notes.md",
            "echo b",
        ]
        .iter()
        .map(|command| Steps::of(command))
        .collect();
        assert_eq!(spoken(&together(&calls)), "+1, git status, sed, echo");
        // One it can name no step of is named by its first program.
        assert_eq!(
            spoken(&together(&[Steps::of("cd a && cd b"), Steps::of("ls")])),
            "cd, ls"
        );
    }

    #[test]
    fn a_command_still_being_written_shows_programs_and_never_its_arguments() {
        let preview = |command: &str| Steps::of(command).preview().map(|named| spoken(&named));
        assert_eq!(
            preview("sleep 5; grep token secret.txt").as_deref(),
            Some("sleep, grep")
        );
        assert_eq!(
            preview("curl -H 'Authorization: Bearer x' host").as_deref(),
            Some("curl")
        );
        assert_eq!(preview("N=1; M=2"), None);
        assert_eq!(preview(""), None);
    }
}
