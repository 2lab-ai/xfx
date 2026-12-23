//! The targets of `/copy`, with the inputs and expected bytes of fx's own
//! tests (`src/core/app/copy_targets.zig:865-2205@1790ba8e6`).

use super::{collect, Target, MAX_NAME, MAX_NESTING, MAX_TARGETS};

/// What `replies` offer, as names and texts.
fn offered(replies: &[&str]) -> Vec<(String, String)> {
    collect(replies)
        .into_iter()
        .map(|Target { name, text }| (name, text))
        .collect()
}

/// What `reply` offers after `all`, which is the reply itself.
#[track_caller]
fn offers(reply: &str, expected: &[(&str, &str)]) {
    let found = offered(&[reply]);
    let mut found: Vec<(&str, &str)> = found
        .iter()
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    assert_eq!(found.remove(0), ("all", reply));
    assert_eq!(found, expected);
}

/// The text of the target `name` of `reply`.
#[track_caller]
fn text_of(reply: &str, name: &str) -> String {
    let found = offered(&[reply]);
    found
        .iter()
        .find(|(offered, _)| offered == name)
        .unwrap_or_else(|| panic!("no {name}: {found:?}"))
        .1
        .clone()
}

/// The commands that a shell block holding `transcript` offers.
#[track_caller]
fn commands(transcript: &str, expected: &str) {
    let found = offered(&[&format!("```bash\n{transcript}```\n")]);
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(found[1].1, expected);
}

#[test]
fn all_is_the_newest_reply_and_is_there_with_none() {
    assert_eq!(offered(&[]), [("all".into(), String::new())]);
    assert_eq!(offered(&["newest", "older"])[0].1, "newest");
}

#[test]
fn three_replies_offer_their_blocks_in_the_order_they_stand() {
    let replies = [
        "> Once upon a time...\r\n> the end\r\n\r\n| A | B | C |\r\n| - | - | - |\r\n| 1 | 2 | 3 |\r\n",
        "# Second heading\n\n- [x] One item\n- Two items\n\n    indented code\n    more code\n",
        "Older heading\n---\n\n> Old quote\ncontinued lazily\n\n```sh\nfind . -name ...\n```",
    ];
    let expected: [(&str, &str); 8] = [
        ("all", replies[0]),
        (
            "quote_once_upon_a_time",
            "> Once upon a time...\r\n> the end\r\n",
        ),
        (
            "table_a_b_c",
            "| A | B | C |\r\n| - | - | - |\r\n| 1 | 2 | 3 |\r\n",
        ),
        ("heading_second_heading", "# Second heading\n"),
        (
            "list_one_item",
            "- [x] One item\n- Two items\n\n    indented code\n    more code\n",
        ),
        ("heading_older_heading", "Older heading\n---\n"),
        ("quote_old_quote", "> Old quote\ncontinued lazily\n"),
        ("cmd_find_name", "find . -name ...\n"),
    ];
    let found = offered(&replies);
    let found: Vec<(&str, &str)> = found
        .iter()
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    assert_eq!(found, expected);
}

#[test]
fn a_target_keeps_the_line_endings_of_its_reply() {
    offers(
        "intro\r\n| A | B |\r\n| :--- | ---: |\r\n| x | y |\r\n\r\n~~~~ zig\r\n| not | a table |\r\n| --- | --- |\r\n```\r\n~~~~\r\n```\nsecond\n```\n",
        &[
            ("paragraph_intro", "intro\r\n"),
            (
                "table_a_b",
                "| A | B |\r\n| :--- | ---: |\r\n| x | y |\r\n",
            ),
            (
                "code_not_a_table",
                "| not | a table |\r\n| --- | --- |\r\n```\r\n",
            ),
            ("code_second", "second\n"),
        ],
    );
}

#[test]
fn a_fence_ends_at_its_own_marker_or_with_its_reply() {
    offers(
        "```\n```\n~~~\nlast\r\nline",
        &[("code", ""), ("code_last", "last\r\nline")],
    );
    offers("```", &[("code", "")]);
    offers(
        "  ````lang\n  keep\n```\n~~~~\n````extra\n  `````\n",
        &[("code_keep", "keep\n```\n~~~~\n````extra\n")],
    );
    // A pipe in the info string does not make the fence a table.
    offers(
        "~~~foo | bar\nsecret\n~~~\nafter\n",
        &[("code_secret", "secret\n"), ("paragraph_after", "after\n")],
    );
    // A lone CR ends no line: it is all the fence's info string.
    offers("~~~\rsecret\r~~~\rafter", &[("code_secret_after", "")]);
}

#[test]
fn a_table_needs_a_separator_under_its_first_row() {
    offers(
        "a | b\n--- | :---:\nx\\|y | z\n\na | b\n--- | nope\n\na | b\n--- | --- | ---\n\na\\|b | c\n--- | ---\nrow | x\n",
        &[
            ("table_a_b", "a | b\n--- | :---:\nx\\|y | z\n"),
            ("paragraph_a_b", "a | b\n--- | nope\n"),
            ("table_a_b_2", "a | b\n--- | --- | ---\n"),
            ("table_a_b_c", "a\\|b | c\n--- | ---\nrow | x\n"),
        ],
    );
    offers(
        "- A | B\n--- | ---\nrow | value\n\n# C | D\n--- | ---\n",
        &[
            ("table_a_b", "- A | B\n--- | ---\nrow | value\n"),
            ("table_c_d", "# C | D\n--- | ---\n"),
        ],
    );
    offers(
        "| A | B |\r\n| --- |\r\n``` | row |\r\n| x | y |\r\n\r\nA\n| - |\n| value |\n\n| first |\n| not separator |\n| later |\n| --- |\n",
        &[
            (
                "table_a_b",
                "| A | B |\r\n| --- |\r\n``` | row |\r\n| x | y |\r\n",
            ),
            ("paragraph_a", "A\n"),
            ("paragraph", "| - |\n| value |\n"),
            (
                "paragraph_first",
                "| first |\n| not separator |\n| later |\n| --- |\n",
            ),
        ],
    );
}

#[test]
fn a_table_is_no_longer_than_the_screen_draws_one() {
    let most = super::super::ansi::MAX_PIPE_BUFFER_BYTES;
    let table = format!("|{}|\n| - |\n", "x".repeat(most - 9));
    assert_eq!(table.len(), most);
    let found = offered(&[&format!("{table}| row |\n")]);
    assert_eq!(found.len(), 3);
    assert!(found[1].0.starts_with("table_"));
    assert_eq!(found[1].1, table);
    assert_eq!(found[2].1, "| row |\n");
}

#[test]
fn a_list_and_a_quote_offer_what_they_hold() {
    offers(
        "- ```sh\r\n  echo one\r\n  ```\r\n- next\r\n  ~~~zig\r\n  const x = 1;\r\n\r\nend",
        &[
            (
                "list_sh",
                "- ```sh\r\n  echo one\r\n  ```\r\n- next\r\n  ~~~zig\r\n  const x = 1;\r\n\r\n",
            ),
            ("cmd_echo_one", "echo one\r\n"),
            ("code_const_x_1", "const x = 1;\r\n\r\n"),
            ("paragraph_end", "end"),
        ],
    );
    let quoted = "> > | A | B |\r\n> > | - | - |\r\n> > | x | y |\r\n> >\r\n> > ```python\r\n> > if True:\r\n> >     print(1)\r\n> > ```\r\n";
    let listed = "- Parent\n  | H | V |\n  | - | - |\n  | x | y |\n\n  - nested\n    > ```python\n    > if True:\n    >     print(2)\n    > ```\n\n        if True:\n            print(3)\n";
    offers(
        &format!("{quoted}\r\n{listed}"),
        &[
            ("quote_a_b", quoted),
            ("table_a_b", "| A | B |\r\n| - | - |\r\n| x | y |\r\n"),
            ("code_if_true", "if True:\r\n    print(1)\r\n"),
            ("list_parent", listed),
            ("table_h_v", "| H | V |\n| - | - |\n| x | y |\n"),
            (
                "list_nested",
                "- nested\n  > ```python\n  > if True:\n  >     print(2)\n  > ```\n\n      if True:\n          print(3)\n",
            ),
            ("code_if_true_2", "if True:\n    print(2)\n"),
            ("code_if_true_3", "if True:\n    print(3)\n"),
        ],
    );
    offers(
        "- A | B\n  --- | ---\n  x | y\n",
        &[
            ("list_a_b", "- A | B\n  --- | ---\n  x | y\n"),
            ("table_a_b", "A | B\n--- | ---\nx | y\n"),
        ],
    );
    offers(
        "> # Project\n> - Parent\n>   - Child\n>\n> Nested title\n> ===\n",
        &[
            (
                "quote_project",
                "> # Project\n> - Parent\n>   - Child\n>\n> Nested title\n> ===\n",
            ),
            ("heading_project", "# Project\n"),
            ("list_parent", "- Parent\n  - Child\n"),
            ("list_child", "- Child\n"),
            ("heading_nested_title", "Nested title\n===\n"),
        ],
    );
}

#[test]
fn a_list_goes_on_past_blank_lines_and_lazy_text() {
    let list = "1. Start\n   continuation\n   - nested\n     nested text\n\n     ```sh\n     echo hello\n     ```\n   ```sh\n   echo parent\n   ```\n\n2. Next\nlazy continuation\n";
    offers(
        &format!("{list}\nOutside paragraph\n\n    standalone code\n    second line\n"),
        &[
            ("list_start", list),
            (
                "list_nested",
                "- nested\n  nested text\n\n  ```sh\n  echo hello\n  ```\n",
            ),
            ("cmd_echo_hello", "echo hello\n"),
            ("cmd_echo_parent", "echo parent\n"),
            ("paragraph_outside_paragraph", "Outside paragraph\n"),
            ("code_standalone_code", "standalone code\nsecond line\n"),
        ],
    );
}

#[test]
fn indented_code_loses_its_indent_and_the_blank_lines_after_it() {
    offers(
        "    if True:\r\n        print(1)\r\n",
        &[("code_if_true", "if True:\r\n    print(1)\r\n")],
    );
    offers(
        "Intro\n\n    first line\n\n    after a gap\n\n\nNext paragraph\n\n    last block\r\n\r\n  \r\n",
        &[
            ("paragraph_intro", "Intro\n"),
            ("code_first_line", "first line\n\nafter a gap\n"),
            ("paragraph_next_paragraph", "Next paragraph\n"),
            ("code_last_block", "last block\r\n"),
        ],
    );
}

#[test]
fn a_fence_after_a_task_box_keeps_the_codes_own_indent() {
    let reply = "Task list test:\n- [x] ```sh\n      echo task_secret_cmd\n      ```\n- [ ] # Task Heading\n\n- [X] ```\n  two space body\n  ```\n";
    assert_eq!(
        text_of(reply, "cmd_echo_task_secret_cmd"),
        "echo task_secret_cmd\n"
    );
    assert_eq!(text_of(reply, "heading_task_heading"), "# Task Heading\n");
    assert_eq!(text_of(reply, "code_two_space_body"), "two space body\n");
    let reply = "- [X] ```python\n  def f():\n\n      return 1\n  ```\n- [ ] ```\n    four\n      six\n    ```\n- [x] ```\n      flush\n        nested\n      ```\n";
    assert_eq!(text_of(reply, "code_def_f"), "def f():\n\n    return 1\n");
    assert_eq!(text_of(reply, "code_four"), "four\n  six\n");
    assert_eq!(text_of(reply, "code_flush"), "flush\n  nested\n");
    let reply = "- [X]   ```python\n  def extra_sp():\n      return 2\n  ```\n- [ ]     ```\n          deep\n            nested\n          ```\n-   ```\n  def g():\n      return 3\n  ```\n";
    assert_eq!(
        text_of(reply, "code_def_extra_sp"),
        "def extra_sp():\n    return 2\n"
    );
    assert_eq!(text_of(reply, "code_deep"), "deep\n  nested\n");
    // With no box the fence takes its own indent off, as CommonMark reads it.
    assert_eq!(text_of(reply, "code_def_g"), "def g():\n  return 3\n");
}

#[test]
fn a_quote_goes_on_lazily_only_from_a_paragraph() {
    offers(
        "> ```sh\n> echo quoted\noutside paragraph\n",
        &[
            ("quote_sh", "> ```sh\n> echo quoted\n"),
            ("cmd_echo_quoted", "echo quoted\n"),
            ("paragraph_outside_paragraph", "outside paragraph\n"),
        ],
    );
    offers(
        "> before\nlazy prose\n\n> ```sh\n> echo a\n> ```\n> after\nlazy after\n\n> | h |\n> | - |\n> ``` | row |\n> | end |\noutside\n",
        &[
            ("quote_before", "> before\nlazy prose\n"),
            (
                "quote_sh",
                "> ```sh\n> echo a\n> ```\n> after\nlazy after\n",
            ),
            ("cmd_echo_a", "echo a\n"),
            ("quote_h", "> | h |\n> | - |\n> ``` | row |\n> | end |\n"),
            ("table_h", "| h |\n| - |\n``` | row |\n| end |\n"),
            ("paragraph_outside", "outside\n"),
        ],
    );
    offers(
        "> ~~~~sh\r\n> echo yes\r\n> ~~~\r\noutside\r\n",
        &[
            ("quote_sh", "> ~~~~sh\r\n> echo yes\r\n> ~~~\r\n"),
            ("cmd_echo_yes", "echo yes\r\n~~~\r\n"),
            ("paragraph_outside", "outside\r\n"),
        ],
    );
    offers(
        "> - ```sh\n>   echo quoted\noutside\n",
        &[
            ("quote_sh", "> - ```sh\n>   echo quoted\n"),
            ("list_sh", "- ```sh\n  echo quoted\n"),
            ("cmd_echo_quoted", "echo quoted\n"),
            ("paragraph_outside", "outside\n"),
        ],
    );
}

#[test]
fn a_footnote_a_definition_and_a_rule_are_targets_of_their_own() {
    offers(
        "First paragraph\r\ncontinues here\r\nTerm\r\n: first\r\n: second\r\n```\r\ncode\r\n```\r\n: orphan\r\n\r\n[^id]: footnote body\r\n  continuation\r\n\tlast\r\nAfter footnote\r\n\r\n***\r\n\r\n***\r\n",
        &[
            (
                "paragraph_first_paragraph",
                "First paragraph\r\ncontinues here\r\n",
            ),
            ("definition_term", "Term\r\n: first\r\n: second\r\n"),
            ("code_code", "code\r\n"),
            ("paragraph_orphan", ": orphan\r\n"),
            (
                "footnote_id",
                "[^id]: footnote body\r\n  continuation\r\n\tlast\r\n",
            ),
            ("paragraph_after_footnote", "After footnote\r\n"),
            ("thematic_break", "***\r\n"),
            ("thematic_break_2", "***\r\n"),
        ],
    );
    offers(
        "[^note]: explanation\r\n  ```python\r\n  if True:\r\n      print(1)\r\n  ```\r\noutside\r\n\r\n[^cmd]: ```sh\n  echo yes\n  ```\n",
        &[
            (
                "footnote_note",
                "[^note]: explanation\r\n  ```python\r\n  if True:\r\n      print(1)\r\n  ```\r\n",
            ),
            ("code_if_true", "if True:\r\n    print(1)\r\n"),
            ("paragraph_outside", "outside\r\n"),
            ("footnote_cmd", "[^cmd]: ```sh\n  echo yes\n  ```\n"),
            ("cmd_echo_yes", "echo yes\n"),
        ],
    );
    offers(
        "[^n]: # Note\n  - one\n  - two\n",
        &[
            ("footnote_n", "[^n]: # Note\n  - one\n  - two\n"),
            ("heading_note", "# Note\n"),
            ("list_one", "- one\n- two\n"),
        ],
    );
    offers(
        "> [^nested]: Example\n>   ```zig\n>   const x = 1;\n>   ```\n",
        &[
            (
                "quote_nested_example",
                "> [^nested]: Example\n>   ```zig\n>   const x = 1;\n>   ```\n",
            ),
            ("code_const_x_1", "const x = 1;\n"),
        ],
    );
}

#[test]
fn a_reply_of_a_thousand_blocks_offers_no_more_than_the_cap() {
    let newest: String = (0..MAX_TARGETS + 50)
        .map(|index| format!("# heading {index}\n"))
        .collect();
    let found = offered(&[&newest, "# older\n"]);
    assert_eq!(found.len(), MAX_TARGETS);
    assert_eq!(MAX_TARGETS, 1000);
    assert_eq!(found[0].0, "all");
    assert_eq!(found[1].0, "heading_heading_0");
    assert!(!found.iter().any(|(name, _)| name == "heading_older"));
}

#[test]
fn blocks_nested_deeper_than_the_cap_are_not_read() {
    assert_eq!(MAX_NESTING, 16);
    for depth in [MAX_NESTING, MAX_NESTING + 1, 200] {
        let reply: String = ["```\n", "hello\n", "```\n"]
            .into_iter()
            .map(|line| "> ".repeat(depth) + line)
            .collect();
        let found = offered(&[&reply]);
        assert_eq!(found[0].1, reply);
        if depth <= MAX_NESTING {
            assert_eq!(found.len(), 3);
            assert_eq!(found[2].1, "hello\n");
        } else {
            assert_eq!(found.len(), 2, "{depth}");
        }
    }
}

#[test]
fn a_name_is_four_short_words_that_no_reply_can_forge() {
    let long = "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz";
    let reply = format!(
        "> \u{1b}]0;danger\u{7} Once\n\n> \u{2603}\n\n> \u{2603}\n\n> {long}\n\n> {long}\n\n> a\n\n> a 2\n\n> a\n"
    );
    let names: Vec<String> = offered(&[&reply])
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    for name in &names {
        assert!(name.len() <= MAX_NAME, "{name}");
        assert!(
            name.bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'),
            "{name}"
        );
    }
    assert_eq!(names[2..4], ["quote", "quote_2"]);
    assert_eq!((names[4].len(), names[5].len()), (MAX_NAME, MAX_NAME));
    assert_ne!(names[4], names[5]);
    assert_eq!(names[6..], ["quote_a", "quote_a_2", "quote_a_3"]);
}

#[test]
fn names_cut_to_one_beginning_count_on_together() {
    // Two hundred different names, each used twice, that all end up as the same
    // 26 letters and a number: the numbers go on and none is looked for twice.
    let reply: String = (0..200)
        .flat_map(|index| {
            let quote = format!("> {}{index:03}\n\n", "a".repeat(39));
            [quote.clone(), quote]
        })
        .collect();
    let names: Vec<String> = offered(&[&reply])
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let mut seen = names.clone();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), names.len(), "a name was used twice");
    assert_eq!(names.len(), 401);
    assert!(names[400].ends_with("a_201"), "{}", names[400]);
}

#[test]
fn a_block_is_a_command_by_its_language_or_its_prompt() {
    offers(
        "```bash\n# comment\nfind . -name '*.zig'\n```\n```\n$ find . -name '*.zig'\n```\n```python\nfind . -name '*.zig'\n```\n```\nfind . -name '*.zig'\n```\n```python\n$ echo hi\n```\n",
        &[
            (
                "cmd_find_name_zig",
                "# comment\nfind . -name '*.zig'\n",
            ),
            ("cmd_find_name_zig_2", "find . -name '*.zig'\n"),
            ("code_find_name_zig", "find . -name '*.zig'\n"),
            ("code_find_name_zig_2", "find . -name '*.zig'\n"),
            ("code_echo_hi", "$ echo hi\n"),
        ],
    );
}

#[test]
fn a_transcript_offers_its_commands_without_prompts_or_output() {
    offers(
        "```bash\n# comment\n$ npm test -- --watch\n```\n```\r\n$ git status\r\nOn branch main\r\n  $ docker run \\\r\n    -it ubuntu\r\nexited\r\n```\r\n```sh\n# setup\necho plain\n```\n",
        &[
            ("cmd_npm_test_watch", "npm test -- --watch\n"),
            (
                "cmd_git_status",
                "git status\r\ndocker run \\\r\n    -it ubuntu\r\n",
            ),
            ("cmd_echo_plain", "# setup\necho plain\n"),
        ],
    );
    // A `$ ` that is not the first command's is text of the block.
    offers(
        "```bash\ncat <<'EOF' > docs.md\n$ rm -rf build\nEOF\n```\n",
        &[(
            "cmd_cat_eof_docs_md",
            "cat <<'EOF' > docs.md\n$ rm -rf build\nEOF\n",
        )],
    );
    offers(
        "```bash\n\r$ echo bare_cr\noutput\n```\n",
        &[("cmd_echo_bare_cr", "echo bare_cr\n")],
    );
    offers(
        "```bash\r\n$ printf '%s\\n' \\\r\n  $ HOME \\\r\n\\\r\n  last\r\nprinted\r\n$ echo done\r\n```\r\n",
        &[(
            "cmd_printf_s_n",
            "printf '%s\\n' \\\r\n  $ HOME \\\r\n\\\r\n  last\r\necho done\r\n",
        )],
    );
}

#[test]
fn a_command_goes_on_past_a_backslash_unless_it_is_quoted_or_a_comments() {
    commands(
        "$ echo foo\\\\\nfoo\\\n$ echo done\ndone\n",
        "echo foo\\\\\necho done\n",
    );
    commands(
        "$ echo hi # note \\\nhi\n$ echo a;# also a comment \\\na\n$ echo done\ndone\n",
        "echo hi # note \\\necho a;# also a comment \\\necho done\n",
    );
    commands(
        "$ echo a \\\n# comment \\\nout\n$ echo a\\\n#notcomment\na#notcomment\n",
        "echo a \\\n# comment \\\necho a\\\n#notcomment\n",
    );
}

#[test]
fn a_command_goes_on_while_a_quote_or_a_substitution_is_open() {
    commands(
        "$ echo \"first\r\nsecond\" 'x # \\' \\\r\n  third\r\nout\r\n$ echo a#b \\\r\n  more\r\n$ echo '#' # tail \\\r\ngone\r\n",
        "echo \"first\r\nsecond\" 'x # \\' \\\r\n  third\r\necho a#b \\\r\n  more\r\necho '#' # tail \\\r\n",
    );
    commands(
        "$ name=\"$(awk -F'\"' '{print $2}' config.json)\"\n$ echo \"$name\"\nfx\n$ echo \"msg: $(echo \"don't\")\"\nmsg: don't\n$ echo \"$(echo \"a # b\")\" \\\n  next\na # b next\n$ echo \"${msg:-\"don't\"}\"\ndon't\n$ echo ${x:-'a }'} $((16#ff)) $( (cd /; pwd) )\na } 255 /\n",
        "name=\"$(awk -F'\"' '{print $2}' config.json)\"\necho \"$name\"\necho \"msg: $(echo \"don't\")\"\necho \"$(echo \"a # b\")\" \\\n  next\necho \"${msg:-\"don't\"}\"\necho ${x:-'a }'} $((16#ff)) $( (cd /; pwd) )\n",
    );
    commands(
        "$ echo `echo hi # note` \\\n  more\nhi more\n$ echo done\ndone\n",
        "echo `echo hi # note` \\\n  more\necho done\n",
    );
    commands(
        "$ echo $'it\\'s fine'\nit's fine\n$ echo \"cost: $'5\"\ncost: $'5\n$ echo after_ansic\nafter_ansic\n",
        "echo $'it\\'s fine'\necho \"cost: $'5\"\necho after_ansic\n",
    );
    commands(
        "$ echo \"a \\\" b\"\na \" b\n$ echo \"a\\\\\"\na\\\n$ echo ok\nok\n",
        "echo \"a \\\" b\"\necho \"a\\\\\"\necho ok\n",
    );
    commands(
        "$ echo \"open\nstill quoted\n",
        "echo \"open\nstill quoted\n",
    );
}

#[test]
fn a_dollar_or_an_angle_before_a_continued_line_opens_what_that_line_starts() {
    commands(
        "$ echo $\\\n(echo a;\necho b)\na b\n$ echo done\ndone\n",
        "echo $\\\n(echo a;\necho b)\necho done\n",
    );
    commands(
        "$ echo $\\\n\\(echo a;\necho b)\n$ echo done\ndone\n",
        "echo $\\\n\\(echo a;\necho done\n",
    );
    commands(
        "$ echo \"$\\\n\n(hello\"\n$\n(hello\n$ echo done\ndone\n",
        "echo \"$\\\n\n(hello\"\necho done\n",
    );
    commands(
        "$ printf \"${x:-$\\\n\n(hello}\"\n$\n(hello\n$ echo done\ndone\n",
        "printf \"${x:-$\\\n\n(hello}\"\necho done\n",
    );
    commands(
        "$ echo $\\\n\\\n(echo a;\necho b)\na b\n$ echo $\\\n{x:-a\nb}\na\nb\n$ echo $\\\n'a\nb'\na\nb\n$ echo done\ndone\n",
        "echo $\\\n\\\n(echo a;\necho b)\necho $\\\n{x:-a\nb}\necho $\\\n'a\nb'\necho done\n",
    );
    commands(
        "$ echo b1 <\\\n(echo 1)#2 'a\nb'\n/dev/fd/63#2 a\nb\n$ echo b2 >\\\n(cat >/dev/null)#2 'a\nb'\nout\nb\n$ echo b3 $(printf %s <\\\n(echo 1)#2)\nout\n$ echo b4 <\\\n\\\n(echo 1)#2 'a\nb'\nout\nb\n$ echo next\nnext\n",
        "echo b1 <\\\n(echo 1)#2 'a\nb'\necho b2 >\\\n(cat >/dev/null)#2 'a\nb'\necho b3 $(printf %s <\\\n(echo 1)#2)\necho b4 <\\\n\\\n(echo 1)#2 'a\nb'\necho next\n",
    );
    commands(
        "$ echo c1 <\\\n\\(echo 1)#2 'a\nb'\n$ echo c2 $(printf %s <\\\n\n(echo 1)#2 'a\n)\n$ echo c3 $(printf %s <\n(echo 1)#2 'a\n)\n$ echo c4 $(printf %s <\\\n(echo 1)#2\n(echo 2)# don't\n)\nout\n$ echo next\nnext\n",
        "echo c1 <\\\n\\(echo 1)#2 'a\necho c2 $(printf %s <\\\n\n(echo 1)#2 'a\n)\necho c3 $(printf %s <\n(echo 1)#2 'a\n)\necho c4 $(printf %s <\\\n(echo 1)#2\n(echo 2)# don't\n)\necho next\n",
    );
}

#[test]
fn a_hash_is_a_comment_only_where_the_shell_starts_a_word() {
    commands(
        "$ x=$(echo a\n# 1) step\necho b)\n$ echo next\nnext\n$ y=$(echo a\n# don't print\necho b)\n$ echo after\nafter\n$ z=$(echo \"a\nb\"#c)\n$ echo end\nend\n",
        "x=$(echo a\n# 1) step\necho b)\necho next\ny=$(echo a\n# don't print\necho b)\necho after\nz=$(echo \"a\nb\"#c)\necho end\n",
    );
    commands(
        "$ x=$(echo a # (not closed)\necho b)\n$ echo next\nnext\n",
        "x=$(echo a # (not closed)\necho b)\necho next\n",
    );
    commands(
        "$ echo $( (echo 2)# don't\n)\n2\n$ echo next\nnext\n",
        "echo $( (echo 2)# don't\n)\necho next\n",
    );
    commands(
        "$ echo <(echo 1)#2 'a\nb'\nout\nb\n$ echo 2>(cat)#x 'a\nb'\nout\nb\n$ echo $(printf %s <(echo 1)#2)\nout\n$ echo $(( 1 + 1 ))#2 'a\nb'\n2#2 a\nb\n$ echo next\nnext\n",
        "echo <(echo 1)#2 'a\nb'\necho 2>(cat)#x 'a\nb'\necho $(printf %s <(echo 1)#2)\necho $(( 1 + 1 ))#2 'a\nb'\necho next\n",
    );
    commands(
        "$ echo x\\ #'q\nr'\nx #q\nr\n$ echo x\\;#'q\nr'\nx;#q\nr\n$ echo x\\ (#qN)#'q\nr'\nout\n$ echo x\\\\ # don't\nx\\\n$ echo next\nnext\n",
        "echo x\\ #'q\nr'\necho x\\;#'q\nr'\necho x\\ (#qN)#'q\nr'\necho x\\\\ # don't\necho next\n",
    );
}

#[test]
fn a_pattern_is_part_of_its_word_and_an_array_or_a_function_is_not() {
    commands(
        "$ echo @( )#'q\nr'\nout\nr\n$ echo *()#'q\nr'\nout\nr\n$ echo @(a|b)#'multi\nline'\nout\nline\n$ echo test(N)#'multi\nline'\nout\nline\n$ echo $(printf %s @(a|b)#2 | wc -c)\n8\n$ echo @(a|\nb)#2\nout\nb)#2\n$ echo @(#a|b)#2 'x\ny'\nout\ny\n$ echo 'a'(N)#'q\nr'\nout\nr\n$ echo @\\\n(a|b)#'q\nr'\nout\nr\n$ echo next\nnext\n",
        "echo @( )#'q\nr'\necho *()#'q\nr'\necho @(a|b)#'multi\nline'\necho test(N)#'multi\nline'\necho $(printf %s @(a|b)#2 | wc -c)\necho @(a|\nb)#2\necho @(#a|b)#2 'x\ny'\necho 'a'(N)#'q\nr'\necho @\\\n(a|b)#'q\nr'\necho next\n",
    );
    commands(
        "$ a=(1 2) #x 'q\nout\n$ a=(1 2)#x 'q\nout\n$ a+=(3)#x 'q\nout\n$ f()# don't\nout\n$ f( )# don't\nout\n$ echo next\nnext\n",
        "a=(1 2) #x 'q\na=(1 2)#x 'q\na+=(3)#x 'q\nf()# don't\nf( )# don't\necho next\n",
    );
    // A redirection's target assigns nothing, so its `(` is a pattern's.
    commands(
        "$ echo hi > a=(x)#'q\nr'\nout\n$ echo hi >| a=(x)#'q\nr'\nout\n$ echo next\nnext\n",
        "echo hi > a=(x)#'q\nr'\necho hi >| a=(x)#'q\nr'\necho next\n",
    );
    commands(
        "$ <<<- a=(1 2)#x 'q\nout\n$ echo next\nnext\n",
        "<<<- a=(1 2)#x 'q\necho next\n",
    );
    // A `\` before the operator makes it a letter of a function's name.
    commands(
        "$ f\\@()# don't\nout\n$ f\\@( )# don't\nout\n$ f\\*()# don't\nout\n$ f\\@\\\n()# don't\nout\n$ echo f\\\\@()#'q\nr'\nout\nr\n$ f\\?()# don't\nout\n$ f\\+( )# don't\nout\n$ f\\!()# don't\nout\n$ echo next\nnext\n",
        "f\\@()# don't\nf\\@( )# don't\nf\\*()# don't\nf\\@\\\n()# don't\necho f\\\\@()#'q\nr'\nf\\?()# don't\nf\\+( )# don't\nf\\!()# don't\necho next\n",
    );
}

#[test]
fn a_continued_line_changes_nothing_about_a_pattern_an_array_or_a_function() {
    commands(
        "$ echo a1 @\\\n( )#'q\nr'\nout\nr\n$ echo a2 *\\\n()#'q\nr'\nout\nr\n$ echo a3 @\\\n\\\n()#'q\nr'\nout\nr\n$ echo a4 $(printf %s @\\\n( )#2 | wc -c)\na4 6\n$ echo a5 test(\\\nN)#'q\nr'\nout\nr\n$ echo next\nnext\n",
        "echo a1 @\\\n( )#'q\nr'\necho a2 *\\\n()#'q\nr'\necho a3 @\\\n\\\n()#'q\nr'\necho a4 $(printf %s @\\\n( )#2 | wc -c)\necho a5 test(\\\nN)#'q\nr'\necho next\n",
    );
    commands(
        "$ echo b1 $(a=\\\n(1 # 'q\n2); echo \"${#a[@]}\")\nb1 2\n$ echo b2 $(a\\\n=(1 # 'q\n2); echo \"${#a[@]}\")\nb2 2\n$ echo b3 $(a+\\\n=(1 # 'q\n2); echo \"${#a[@]}\")\nb3 2\n$ echo b4 $(fi\\\nles=(1 # 'q\n2); echo \"${#files[@]}\")\nb4 2\n$ f(\\\n)# don't\nout\n$ f( \\\n )# don't\nout\n$ f(\t\\\n\\\n)# don't\nout\n$ echo next\nnext\n",
        "echo b1 $(a=\\\n(1 # 'q\n2); echo \"${#a[@]}\")\necho b2 $(a\\\n=(1 # 'q\n2); echo \"${#a[@]}\")\necho b3 $(a+\\\n=(1 # 'q\n2); echo \"${#a[@]}\")\necho b4 $(fi\\\nles=(1 # 'q\n2); echo \"${#files[@]}\")\nf(\\\n)# don't\nf( \\\n )# don't\nf(\t\\\n\\\n)# don't\necho next\n",
    );
    commands(
        "$ echo c1 @\\\r\n( )#'q\r\nr'\r\nout\r\nr\r\n$ echo c2 $(a=\\\r\n(1 # 'q\r\n2); echo \"${#a[@]}\")\r\nc2 2\r\n$ f(\\\r\n)# don't\r\nout\r\n$ echo next\r\nnext\r\n",
        "echo c1 @\\\r\n( )#'q\r\nr'\r\necho c2 $(a=\\\r\n(1 # 'q\r\n2); echo \"${#a[@]}\")\r\nf(\\\r\n)# don't\r\necho next\r\n",
    );
    // However much of the command came before it.
    let words = "word \\\n".repeat(100);
    let name = "n".repeat(100);
    let command =
        format!("echo $(echo {words}; a=\\\n(1 # 'q\n2); {name}\\\n=(1 # 'q\n2); echo 2)\n");
    commands(
        &format!("$ {command}out\n$ echo next\nnext\n"),
        &format!("{command}echo next\n"),
    );
}

#[test]
fn a_command_nested_past_the_cap_ends_at_its_line() {
    let command = format!("echo {}\n", "\"$(".repeat(17));
    commands(
        &format!("$ {command}output\n$ echo after\n"),
        &format!("{command}echo after\n"),
    );
    let command = format!("echo {}\n", "\"$(".repeat(8));
    commands(
        &format!("$ {command}output\n$ echo after\n"),
        &format!("{command}output\n$ echo after\n"),
    );
}

#[test]
fn whatever_a_model_writes_the_names_are_safe_and_the_texts_are_its_own() {
    for input in [
        "",
        "```sh\n$ x=$(echo a\n# 1) don't\necho \"b\nc\"#d)\n$ y\nout\n```\n",
        "> quote\n> - item\n>   ```sh\n>   $ echo hi\n>   ```\n\0| a | b |\n| - | - |\n| 1 | 2 |\n",
        "- one\n  - two\n    - three\n\n    indented\n\n\n[^1]: note\n  more\0Term\n: definition\n\n---\n\n\u{65e5}\u{672c}\u{8a9e}\n\0older",
        "~~~~\n```\nunclosed\r\n",
        "```sh\n$ echo \"$(printf \"%s\" \"${x:-'y'}\" `a # b` $'c\\'d') # e\" \\\n$((1#2)) (f)\nout\n$ x=$(y # )\nz)\n```\n",
        "- [X]   ```python\n  def f():\n      return 1\n  ```\n- [ ]     ~~~\n          x\n  ~~~\n-   ```\n  y\n",
    ] {
        let replies: Vec<&str> = input.split('\0').collect();
        let found = offered(&replies);
        assert_eq!(found[0], ("all".into(), replies[0].into()));
        let longest = replies.iter().map(|reply| reply.len()).max().unwrap_or(0);
        for (name, text) in &found {
            assert!(name.starts_with(|first: char| first.is_ascii_lowercase()));
            assert!(name.len() <= MAX_NAME && text.len() <= longest, "{name}");
        }
    }
}
