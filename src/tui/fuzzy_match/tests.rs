//! fx v0.0.20's fuzzy-match corpus, ported case for case. Every case cites
//! where fx holds it, at the v0.0.20 tag `1da8221ca`:
//!
//! - the engine's own tests, `src/core/shared/fuzzy_match.zig:552-858`;
//! - the hand-worked edge table the TLA drivers check (`cases.ts:25-44`
//!   loads it), `tests/tla/fuzzy_match/cases/edge.json:4-127`, E1 to E95;
//! - the drivers' seeded random cases and listings (`cases.ts:46-163`,
//!   `mutations.ts:81-122`), judged by a port of their oracle
//!   (`tests/tla/drivers/fuzzy_match/oracle.ts:1-154`, over `lib.ts:48-97`'s
//!   character atoms). See the M2-1 receipt for a second check against
//!   the original TypeScript generator and oracle.
//!
//! `tlc-cases.ts` holds no cases (it hands cases to TLC), and fx keeps no
//! saved fuzz inputs for this target at v0.0.20 (no
//! `tests/fuzz/corpus/fuzzy_match/`), so the inline seeds are the whole fuzz
//! corpus.
//!
//! The rules (`GOAL.md:49-62`) and where each is held:
//!
//! | Rule | Tests |
//! | --- | --- |
//! | R1 tiers | `tiers_rank_exact_prefix_substring_words_fuzzy`, `whole_queries_rank_exact_then_prefix_then_substring`, E78 |
//! | R2 trim, empty query | E1, E2, E61-E64, E77, E92 |
//! | R3 whole query | `whole_queries_rank_exact_then_prefix_then_substring`, E3-E5, E35-E46 |
//! | R4 words | `words_match_across_punctuation_in_names_and_as_typed_in_text`, E6-E9, E30-E36 |
//! | R5 fuzzy, names only | `fuzzy_letters_start_at_a_field_word_and_never_match_text`, `text_fields_never_match_exact_prefix_or_fuzzy`, E10-E17, E38 |
//! | R6 punctuation only | `a_query_of_only_punctuation_matches_only_as_typed`, E26-E29, E81-E85 |
//! | R7 lowest field | E32, E36, E37, E45-E51, E66, E67 |
//! | R8 characters | `non_ascii_characters_are_word_characters_compared_whole`, E18-E25, E74, E75, E79, E80 |
//! | R9 word starts | `fuzzy_letters_start_at_a_field_word_and_never_match_text`, E12, E15-E17, E69 |
//! | R10 `Ranking` | `rankings_list_matches_by_tier_then_field_then_base_order`, `rankings_agree_with_a_stable_sort_on_random_items`, `listings_agree_with_the_oracle` |
//! | R11 `Filter` | `filters_keep_as_typed_matches_when_any_exist_and_otherwise_fall_back`, `listings_agree_with_the_oracle` |
//! | R12 64 characters | `queries_over_64_characters_match_only_as_typed`, E86-E95 |

use super::*;

fn name(text: &(impl AsRef<[u8]> + ?Sized)) -> Field<'_> {
    Field::name(text)
}

fn text(text: &(impl AsRef<[u8]> + ?Sized)) -> Field<'_> {
    Field::text(text)
}

fn found(tier: Tier, field: usize) -> Option<Match> {
    Some(Match { tier, field })
}

#[track_caller]
fn expect_match(
    expected: Option<Match>,
    query: &(impl AsRef<[u8]> + ?Sized),
    fields: &[Field<'_>],
) {
    let query = query.as_ref();
    assert_eq!(
        of(query, fields),
        expected,
        "query {:?} against {:?}",
        String::from_utf8_lossy(query),
        fields
            .iter()
            .map(|field| (field.kind, String::from_utf8_lossy(field.text)))
            .collect::<Vec<_>>()
    );
}

// --- Matcher behavior -------------------------------------------------

#[test]
fn slash_mdl_finds_slash_model() {
    // `fuzzy_match.zig:586@1da8221ca` and `edge.json:62@1da8221ca` (E41):
    // `m` starts a word after the `/`, and `d` and `l` follow it in order.
    expect_match(found(Tier::Fuzzy, 0), "/mdl", &[name("/model")]);
    expect_match(found(Tier::Fuzzy, 0), "mdl", &[name("/model")]);
    // This checks the actual command names. The popup's choice of names,
    // aliases and skills is a separate integration test in M2-2.
    let registry = crate::interactive::SLASH_REGISTRY;
    let ranking = Ranking::new(
        |position: usize| of("/mdl", &[name(registry[position].name)]),
        registry.len(),
    );
    let names: Vec<_> = ranking.iter().map(|i| registry[i].name).collect();
    assert_eq!(names, ["/model"]);
}

#[test]
fn tiers_rank_exact_prefix_substring_words_fuzzy() {
    // R1 (`GOAL.md:51@1da8221ca`, `Tier`, `fuzzy_match.zig:17-28`): worst
    // first in the type, best first in a ranking.
    assert!(Tier::Exact > Tier::Prefix);
    assert!(Tier::Prefix > Tier::Substring);
    assert!(Tier::Substring > Tier::Words);
    assert!(Tier::Words > Tier::Fuzzy);
    assert!(Tier::Substring.is_as_typed() && !Tier::Words.is_as_typed());
    // One item per tier, listed worst first, and one that misses.
    let items = [
        "gaxpxt",       // fuzzy: `g` starts a word, `p` and `t` follow
        "g-p-t",        // words: `gpt` runs once the dashes are dropped
        "openai/gpt-5", // substring
        "gpt-5",        // prefix
        "gpt",          // exact
        "agpt-x",       // also substring: no rule for where it sits
        "zzz",          // none
    ];
    let tiers: Vec<_> = items
        .iter()
        .map(|item| of("gpt", &[name(item)]).map(|found| found.tier))
        .collect();
    assert_eq!(
        tiers,
        [
            Some(Tier::Fuzzy),
            Some(Tier::Words),
            Some(Tier::Substring),
            Some(Tier::Prefix),
            Some(Tier::Exact),
            Some(Tier::Substring),
            None
        ]
    );
    let ranking = Ranking::new(
        |position: usize| of("gpt", &[name(items[position])]),
        items.len(),
    );
    assert_eq!(ranking.iter().collect::<Vec<_>>(), [4, 3, 2, 5, 1, 0]);
}

#[test]
fn text_fields_never_match_exact_prefix_or_fuzzy() {
    // L5 (`GOAL.md:74@1da8221ca`): a text field equal to the query gives
    // substring, never exact (E56, `edge.json:84-86`; `fuzzy_match.zig:560`).
    expect_match(
        found(Tier::Substring, 0),
        "fix renderer",
        &[text("fix renderer")],
    );
    expect_match(
        found(Tier::Substring, 3),
        "on",
        &[name("x"), name("y"), text("z"), text("on")],
    );
    // A text field that starts with the query gives substring, not prefix.
    expect_match(found(Tier::Substring, 0), "rel", &[text("release")]);
    // Letters in order never match a text field (`fuzzy_match.zig:595`; E38,
    // `edge.json:53-55`), where the same letters in a name do.
    expect_match(None, "zbp", &[text("zig-best-practices")]);
    expect_match(found(Tier::Fuzzy, 0), "zbp", &[name("zig-best-practices")]);
    expect_match(
        None,
        "sgnd",
        &[
            name("fx-commit"),
            text("Land vercel-labs/fx work with a signed commit"),
        ],
    );
    // Nor do punctuation-free runs across a text field's punctuation.
    expect_match(None, "fxcommit", &[text("fx-commit")]);
}

#[test]
fn queries_over_64_characters_match_only_as_typed() {
    // R12 (`GOAL.md:62@1da8221ca`, `max_fuzzy_chars`, `fuzzy_match.zig:37-40`).
    let run_of = |count: usize| "a-".repeat(count);
    let at_limit = "a".repeat(64);
    let over_limit = "a".repeat(65);
    // 64 characters still match by words across separators; 65 do not.
    expect_match(found(Tier::Words, 0), &at_limit, &[name(&run_of(64))]);
    expect_match(None, &over_limit, &[name(&run_of(65))]);
    // ... nor by letters in order.
    let spaced = format!("{} b", "a".repeat(63));
    assert_eq!(spaced.len(), 65);
    expect_match(None, &spaced, &[name(&format!("{}-x-b", "a".repeat(63)))]);
    expect_match(
        found(Tier::Words, 0),
        &spaced[1..],
        &[name(&format!("{}-x-b", "a".repeat(62)))],
    );
    // Over the limit, a field that holds the query as typed still matches,
    // exact, prefix or substring.
    expect_match(found(Tier::Exact, 0), &over_limit, &[name(&over_limit)]);
    expect_match(
        found(Tier::Prefix, 0),
        &over_limit,
        &[name(&format!("{over_limit}z"))],
    );
    expect_match(
        found(Tier::Substring, 0),
        &over_limit,
        &[text(&format!("y{over_limit}z"))],
    );
    // The limit counts characters after the trim, not bytes.
    expect_match(
        found(Tier::Words, 0),
        &format!("  {at_limit}\t"),
        &[name(&run_of(64))],
    );
    let accented = "\u{e9}".repeat(64);
    assert_eq!(accented.len(), 128);
    expect_match(
        found(Tier::Words, 0),
        &accented,
        &[name(&"\u{e9}-".repeat(64))],
    );
    expect_match(None, &"\u{e9}".repeat(65), &[name(&"\u{e9}-".repeat(65))]);
}

// --- fuzzy_match.zig's own tests ---------------------------------------------

#[test]
fn whole_queries_rank_exact_then_prefix_then_substring() {
    // `fuzzy_match.zig:552-564@1da8221ca`.
    let id = [name("anthropic/claude-sonnet-4.5")];
    expect_match(found(Tier::Exact, 0), "Anthropic/Claude-Sonnet-4.5", &id);
    expect_match(found(Tier::Prefix, 0), "  anthropic/cl ", &id);
    expect_match(found(Tier::Substring, 0), "claude-sonnet", &id);
    expect_match(found(Tier::Exact, 0), " \t", &id);

    // Text fields give only substring (R3, L5).
    expect_match(
        found(Tier::Substring, 0),
        "fix renderer",
        &[text("fix renderer")],
    );
    // The best tier wins, and ties go to the lower field.
    expect_match(
        found(Tier::Prefix, 1),
        "rel",
        &[text("release"), name("release-notes")],
    );
    expect_match(
        found(Tier::Substring, 0),
        "notes",
        &[text("notes"), name("release-notes")],
    );
}

#[test]
fn words_match_across_punctuation_in_names_and_as_typed_in_text() {
    // `fuzzy_match.zig:566-580@1da8221ca`.
    let id = [name("anthropic/claude-sonnet-4.5")];
    expect_match(found(Tier::Words, 0), "anthropic sonnet", &id);
    expect_match(found(Tier::Words, 0), "sonnet45", &id);
    expect_match(found(Tier::Words, 0), "fxcommit", &[name("fx-commit")]);
    expect_match(found(Tier::Words, 0), "z.ai glm", &[name("zai/glm-4.7")]);

    // A text word must appear as typed, punctuation included.
    expect_match(None, "fxcommit", &[text("fx-commit")]);
    expect_match(
        found(Tier::Words, 0),
        "renderer fix",
        &[text("Fix the renderer")],
    );

    // Each word picks its best field; the item reports the lowest of those.
    expect_match(
        found(Tier::Words, 0),
        "commit land",
        &[name("fx-commit"), text("land a change")],
    );
    expect_match(
        None,
        "commit nowhere",
        &[name("fx-commit"), text("land a change")],
    );
}

#[test]
fn fuzzy_letters_start_at_a_field_word_and_never_match_text() {
    // `fuzzy_match.zig:582-598@1da8221ca`.
    expect_match(
        found(Tier::Fuzzy, 0),
        "cs45",
        &[name("anthropic/claude-sonnet-4.5")],
    );
    expect_match(
        found(Tier::Fuzzy, 0),
        "sonet 4.6",
        &[name("anthropic/claude-sonnet-4.6")],
    );
    expect_match(found(Tier::Fuzzy, 0), "zbp", &[name("zig-best-practices")]);
    expect_match(found(Tier::Fuzzy, 0), "/mdl", &[name("/model")]);
    // Only the first letter must start a word: `g` in `gpt-4o` does, `p` does not.
    expect_match(found(Tier::Fuzzy, 0), "go", &[name("gpt-4o")]);
    expect_match(None, "pg", &[name("gpt-4o")]);
    // Digits next to letters start a word, so `omni` after `4` does.
    expect_match(found(Tier::Fuzzy, 0), "omi", &[name("acme/gpt4omni")]);
    expect_match(None, "mi", &[name("acme/gpt4omni")]);
    // A run of word characters needs no word start.
    expect_match(found(Tier::Words, 0), "pt4", &[name("gpt-4o")]);
    expect_match(None, "zbp", &[text("zig-best-practices")]);
    // One fuzzy word makes the whole item fuzzy (R5).
    expect_match(
        found(Tier::Fuzzy, 0),
        "zig bp",
        &[name("zig-best-practices")],
    );
}

#[test]
fn a_query_of_only_punctuation_matches_only_as_typed() {
    // `fuzzy_match.zig:600-609@1da8221ca`.
    expect_match(found(Tier::Prefix, 0), "/", &[name("/model")]);
    expect_match(None, "-", &[name("model")]);
    expect_match(None, "- /", &[text("x"), name("y")]);
    // `//` sends a literal slash, so it must not open every command.
    expect_match(None, "//", &[name("/help")]);
    expect_match(
        found(Tier::Substring, 1),
        "--",
        &[name("x"), text("use -- to stop")],
    );
    // A word of only punctuation is ignored beside a word with letters.
    expect_match(found(Tier::Words, 0), "a -", &[name("a")]);
}

#[test]
fn non_ascii_characters_are_word_characters_compared_whole() {
    // `fuzzy_match.zig:611-623@1da8221ca`.
    expect_match(
        found(Tier::Words, 0),
        "réglages café",
        &[text("café et réglages")],
    );
    expect_match(found(Tier::Words, 0), "cafe2", &[name("Cafe-2")]);
    expect_match(None, "CAFÉ", &[name("café")]);
    expect_match(found(Tier::Substring, 0), "AFÉ", &[name("cAfÉ")]);
    // A non-ASCII letter joins its neighbors into one word, so `f` starts a
    // word after a hyphen but not after `É`.
    expect_match(found(Tier::Fuzzy, 0), "fz", &[name("c-faz")]);
    expect_match(None, "fz", &[name("cÉfaz")]);
    // No match splits a sequence: the lone lead byte is not the start of `é`.
    expect_match(None, b"\xc3", &[name(b"caf\xc3\xa9")]);
    expect_match(found(Tier::Substring, 0), b"\xc3", &[name(b"caf\xc3x")]);
}

#[test]
fn the_character_filter_keeps_every_field_that_can_match() {
    // `fuzzy_match.zig:625-635@1da8221ca`.
    // Digits, punctuation, and bytes from 0x80 up all reach the filter.
    expect_match(found(Tier::Substring, 0), "4.5", &[name("sonnet-4.5")]);
    expect_match(found(Tier::Substring, 0), b"\xff", &[text(b"a \xff b")]);
    expect_match(found(Tier::Words, 0), b"\xff b", &[text(b"b x \xff")]);
    // Fields past the cached ones are still matched.
    let mut many = [name("zzz"); 12];
    many[11] = name("needle-here");
    expect_match(found(Tier::Prefix, 11), "needle", &many);
    expect_match(found(Tier::Fuzzy, 11), "nh", &many);
}

#[test]
fn rankings_list_matches_by_tier_then_field_then_base_order() {
    // `fuzzy_match.zig:654-676@1da8221ca`.
    let items: [[Field<'_>; 2]; 6] = [
        [name("zig-best-practices"), text("zig code")],
        [name("zig"), text("compiler")],
        [name("ziggy"), text("zig zag")],
        [name("other"), text("zig")],
        [name("unrelated"), text("none")],
        [name("zag-ig"), text("x")],
    ];
    let ranking = Ranking::new(|position: usize| of("zig", &items[position]), items.len());
    let expected = [1, 0, 2, 3, 5];
    assert_eq!(ranking.count(), expected.len());
    for (rank, position) in expected.iter().enumerate() {
        assert_eq!(ranking.at(rank), Some(*position));
        assert_eq!(ranking.rank_of(*position), Some(rank));
    }
    assert_eq!(ranking.at(expected.len()), None);
    assert_eq!(ranking.rank_of(4), None);
    assert_eq!(ranking.iter().collect::<Vec<_>>(), expected);
}

/// A small seeded generator for the random tests (SplitMix64).
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

#[test]
fn rankings_agree_with_a_stable_sort_on_random_items() {
    // `fuzzy_match.zig:678-736@1da8221ca`: 300 rounds of up to 24 items of up
    // to 3 fields over a small alphabet, the ranking against a stable sort
    // by tier, then field, then base order. fx's generator is
    // `std.Random.DefaultPrng.init(0x6a7a)`; this one is seeded the same and
    // draws its own sequence.
    const ALPHABET: [&[u8]; 8] = [b"a", b"b", b"A", b"1", b"-", b" ", b"\xc3\xa9", b"\xc3"];
    let mut random = Seeded(0x6a7a);
    for _ in 0..300 {
        let item_count = 1 + random.below(24);
        let mut texts: Vec<Vec<(Kind, Vec<u8>)>> = Vec::new();
        for _ in 0..item_count {
            let field_count = 1 + random.below(3);
            let mut fields = Vec::new();
            for _ in 0..field_count {
                let mut bytes = Vec::new();
                while bytes.len() < 5 {
                    let piece = ALPHABET[random.below(ALPHABET.len())];
                    if bytes.len() + piece.len() > 8 || random.below(4) == 0 {
                        break;
                    }
                    bytes.extend_from_slice(piece);
                }
                let kind = if random.below(2) == 0 {
                    Kind::Name
                } else {
                    Kind::Text
                };
                fields.push((kind, bytes));
            }
            texts.push(fields);
        }
        let mut query = Vec::new();
        while query.len() < 3 {
            let piece = ALPHABET[random.below(6)];
            if random.below(3) == 0 {
                break;
            }
            query.push(piece[0]);
        }

        let items: Vec<Vec<Field<'_>>> = texts
            .iter()
            .map(|fields| {
                fields
                    .iter()
                    .map(|(kind, bytes)| Field {
                        text: bytes,
                        kind: *kind,
                    })
                    .collect()
            })
            .collect();
        let mut entries: Vec<(usize, Match)> = (0..item_count)
            .filter_map(|position| of(&query, &items[position]).map(|found| (position, found)))
            .collect();
        entries.sort_by(|(a_position, a), (b_position, b)| {
            b.tier
                .cmp(&a.tier)
                .then(a.field.cmp(&b.field))
                .then(a_position.cmp(b_position))
        });

        let ranking = Ranking::new(|position: usize| of(&query, &items[position]), item_count);
        assert_eq!(ranking.count(), entries.len());
        let mut walk = ranking.iter();
        for (rank, (position, _)) in entries.iter().enumerate() {
            assert_eq!(ranking.at(rank), Some(*position));
            assert_eq!(ranking.rank_of(*position), Some(rank));
            assert_eq!(walk.next(), Some(*position));
        }
        assert_eq!(walk.next(), None);
        assert_eq!(ranking.at(entries.len()), None);
    }
}

#[test]
fn filters_keep_as_typed_matches_when_any_exist_and_otherwise_fall_back() {
    // `fuzzy_match.zig:738-767@1da8221ca`.
    let items: [[Field<'_>; 2]; 3] = [
        [
            name("Save the workspace A transcript."),
            text("/tmp/3b0sh/workspace-a"),
        ],
        [
            name("Save the workspace B transcript."),
            text("/tmp/x/workspace-b"),
        ],
        [name("Unrelated"), text("/tmp/y")],
    ];
    // `workspace B` matches A only by words, through the `b` in its path,
    // and B as typed, so only B is kept.
    let exact = Filter::new(
        |position: usize| of("workspace B", &items[position]),
        items.len(),
    );
    assert_eq!(exact.floor(), Tier::Substring);
    assert_eq!(exact.count(), 1);
    assert_eq!(exact.at(0), Some(1));
    assert_eq!(exact.at(1), None);
    assert!(!exact.keeps(0));

    // Nothing holds `wrkspc trnscrpt` as typed, so every match is kept, in
    // base order.
    let fallback = Filter::new(
        |position: usize| of("wrkspc trnscrpt", &items[position]),
        items.len(),
    );
    assert_eq!(fallback.floor(), Tier::Fuzzy);
    assert_eq!(fallback.count(), 2);
    assert_eq!(fallback.at(0), Some(0));
    assert_eq!(fallback.at(1), Some(1));

    let none = Filter::new(|position: usize| of("zzz", &items[position]), items.len());
    assert_eq!(none.count(), 0);

    let labels = ["low", "medium", "high"];
    let picked = Filter::new(LabelMatches::new(&labels, "hgh"), labels.len());
    assert_eq!(picked.at(0), Some(2));
}

/// fx's `fuzzMatchLaws` (`fuzzy_match.zig:773-843@1da8221ca`) on one input:
/// the input splits at zero bytes into the query and up to five fields, a
/// field that starts with 0x01 being text.
fn laws_hold(input: &[u8]) {
    let mut parts = input.split(|byte| *byte == 0);
    let query = parts.next().unwrap_or_default();
    let mut item: Vec<Field<'_>> = Vec::new();
    for part in parts {
        if item.len() == 5 {
            break;
        }
        item.push(match part.split_first() {
            Some((&1, rest)) => text(rest),
            _ => name(part),
        });
    }
    if item.is_empty() {
        item.push(name(b""));
    }
    let context = || format!("input {input:?}");

    // Well formed and repeatable.
    let answer = of(query, &item);
    assert_eq!(answer, of(query, &item), "{}", context());
    if let Some(found) = answer {
        assert!(found.field < item.len(), "{}", context());
    }
    let trimmed = trim(query);
    if trimmed.is_empty() {
        assert_eq!(answer, found(Tier::Exact, 0), "{}", context());
    }

    // Case never matters for ASCII letters (L4).
    assert_eq!(
        answer,
        of(&query.to_ascii_uppercase(), &item),
        "{}",
        context()
    );

    // Narrowing (L2): once the query has a word character, or while it is
    // blank, every prefix of a matching query matches too.
    if answer.is_some() {
        let mut end = 0;
        let mut has_word = false;
        while end < query.len() {
            has_word = has_word || is_word_char(query, end);
            end += char_len(query, end);
            let blank = trim(&query[..end]).is_empty();
            if has_word || blank {
                assert!(of(&query[..end], &item).is_some(), "{} at {end}", context());
            }
        }
    }

    // Only punctuation (L10): a match exactly where a field holds it.
    let punctuation_only = !trimmed.is_empty()
        && trimmed
            .iter()
            .all(|byte| *byte < 0x80 && !byte.is_ascii_alphanumeric());
    if punctuation_only {
        let held = item.iter().any(|field| holds(field.text, trimmed));
        assert_eq!(held, answer.is_some(), "{}", context());
    }
    // Over the limit (L12): only as typed.
    if let Some(found) = answer {
        if over_fuzzy_limit(trimmed) {
            assert!(found.tier.is_as_typed(), "{}", context());
        }
    }
    // A field equal to the query gives the best tier its kind allows.
    for (index, field) in item.iter().enumerate() {
        if trimmed.is_empty() || field.text != trimmed {
            continue;
        }
        let best = if field.kind == Kind::Name {
            Tier::Exact
        } else {
            Tier::Substring
        };
        let found = answer.unwrap_or_else(|| panic!("{}", context()));
        assert!(found.tier >= best, "{}", context());
        if field.kind == Kind::Name {
            assert!(found.field <= index, "{}", context());
        }
    }
    // Adding a field never lowers the tier (L6).
    item.push(name(query));
    let wider = of(query, &item).unwrap_or_else(|| panic!("{}", context()));
    if let Some(found) = answer {
        assert!(wider.tier >= found.tier, "{}", context());
    }
}

/// `std.mem.find`: whether `haystack` holds `needle`, byte for byte.
fn holds(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[test]
fn fuzzy_match_keeps_the_models_laws_on_arbitrary_bytes() {
    // The inline seeds, `fuzzy_match.zig:847-856@1da8221ca` (each is the
    // input itself: `fuzz_seed.slices` only frames it for `Smith`).
    for seed in [
        b"".as_slice(),
        b"sonet 4.6\x00anthropic/claude-sonnet-4.6",
        b"fx commit\x00fx-commit\x00\x01Land a change",
        b"cs45\x00anthropic/claude-sonnet-4.5\x00\x01Claude Sonnet 4.5",
        b"- /\x00model",
        b"caf\xc3\xa9 \xc3\x00Caf\xc3\xa9\x00\x01caf\xc3x",
        b"\xff\xfe\x00\xff\x00\x01\xfe",
        b" \t\r\n\x00\x00\x00",
    ] {
        laws_hold(seed);
    }
    // And seeded inputs in place of the fuzzer's: mostly the bytes the rules
    // turn on, short enough to keep every prefix check cheap, and a few up
    // to fx's 512-byte buffer (`:769-771`).
    const BYTES: [u8; 20] = [
        0, 0, 1, b'a', b'A', b'b', b'B', b'1', b'2', b'-', b'/', b' ', b'\t', 0xc3, 0xa9, 0xe2,
        0x82, 0xac, 0xff, 0x80,
    ];
    let mut random = Seeded(20_261_028 + 11);
    for round in 0..4_000 {
        let len = if round % 40 == 0 {
            random.below(513)
        } else {
            random.below(49)
        };
        let input: Vec<u8> = (0..len)
            .map(|_| {
                if random.below(2) == 0 {
                    BYTES[random.below(BYTES.len())]
                } else {
                    random.below(256) as u8
                }
            })
            .collect();
        laws_hold(&input);
    }
}

// --- The TLA drivers' edge table ---------------------------------------------

/// One row of `tests/tla/fuzzy_match/cases/edge.json@1da8221ca`.
struct Edge {
    id: &'static str,
    /// The row's line in `edge.json`.
    line: u32,
    query: &'static [u8],
    fields: &'static [(Kind, &'static [u8])],
    /// `field` counts from 0; `None` is the model's tier `none`.
    expect: Option<(Tier, usize)>,
}

/// One line per upstream fixture so failures can cite the original row.
#[rustfmt::skip]
const EDGES: &[Edge] = &[
    Edge { id: "E1", line: 4, query: "".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Exact, 0)) },
    Edge { id: "E2", line: 5, query: "  \t ".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Exact, 0)) },
    Edge { id: "E3", line: 6, query: "Anthropic/Claude-Sonnet-4.5".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Exact, 0)) },
    Edge { id: "E4", line: 7, query: "anthropic/cl".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Prefix, 0)) },
    Edge { id: "E5", line: 8, query: "claude-sonnet".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E6", line: 9, query: "anthropic sonnet".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E7", line: 10, query: "claude sonnet 4.5".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E8", line: 11, query: "sonnet45".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E9", line: 12, query: "sonnet 4-5".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E10", line: 13, query: "cs45".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E11", line: 14, query: "anthropic sonet".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E12", line: 15, query: "nthrpc".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: None },
    Edge { id: "E13", line: 16, query: "opus".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: None },
    Edge { id: "E14", line: 17, query: "sonnet opus".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: None },
    Edge { id: "E15", line: 18, query: "omi".as_bytes(), fields: &[(Kind::Name, "acme/gpt4omni".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E16", line: 19, query: "mi".as_bytes(), fields: &[(Kind::Name, "acme/gpt4omni".as_bytes())], expect: None },
    Edge { id: "E17", line: 20, query: "g4o".as_bytes(), fields: &[(Kind::Name, "acme/gpt4omni".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E18", line: 21, query: "café crème".as_bytes(), fields: &[(Kind::Name, "café-crème".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E19", line: 22, query: "CAFÉ".as_bytes(), fields: &[(Kind::Name, "café".as_bytes())], expect: None },
    Edge { id: "E20", line: 23, query: "渲染".as_bytes(), fields: &[(Kind::Name, "修复渲染器".as_bytes())], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E21", line: 24, query: "🚀".as_bytes(), fields: &[(Kind::Name, "🚀 launch plan".as_bytes())], expect: Some((Tier::Prefix, 0)) },
    Edge { id: "E22", line: 25, query: "ab".as_bytes(), fields: &[(Kind::Name, b"\x61\xff\x62")], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E23", line: 26, query: b"\xff", fields: &[(Kind::Name, b"\x61\xff\x62")], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E24", line: 27, query: b"\xe2", fields: &[(Kind::Name, b"\x61\xe2\x82")], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E25", line: 28, query: b"\xc3", fields: &[(Kind::Name, "é".as_bytes())], expect: None },
    Edge { id: "E26", line: 29, query: "-".as_bytes(), fields: &[(Kind::Name, "openai/gpt-5".as_bytes())], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E27", line: 30, query: "-".as_bytes(), fields: &[(Kind::Name, "openai".as_bytes())], expect: None },
    Edge { id: "E28", line: 31, query: "/".as_bytes(), fields: &[(Kind::Name, "zai/glm-4.7".as_bytes())], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E29", line: 32, query: " - / ".as_bytes(), fields: &[(Kind::Name, "openai".as_bytes())], expect: None },
    Edge { id: "E30", line: 33, query: "gpt - 5".as_bytes(), fields: &[(Kind::Name, "openai/gpt-5".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E31", line: 34, query: "GPT".as_bytes(), fields: &[(Kind::Name, "openai/gpt-5".as_bytes())], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E32", line: 35, query: "fx commit".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes()), (Kind::Text, "Land vercel-labs/fx work with a signed commit".as_bytes()), (Kind::Text, "global .codex".as_bytes()), (Kind::Text, "/Users/example/.codex/skills/fx-commit/SKILL.md".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E33", line: 38, query: "fxcommit".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes()), (Kind::Text, "Land vercel-labs/fx work with a signed commit".as_bytes()), (Kind::Text, "global .codex".as_bytes()), (Kind::Text, "/Users/example/.codex/skills/fx-commit/SKILL.md".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E34", line: 41, query: "fxc".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes()), (Kind::Text, "Land vercel-labs/fx work with a signed commit".as_bytes()), (Kind::Text, "global .codex".as_bytes()), (Kind::Text, "/Users/example/.codex/skills/fx-commit/SKILL.md".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E35", line: 44, query: "signed".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes()), (Kind::Text, "Land vercel-labs/fx work with a signed commit".as_bytes()), (Kind::Text, "global .codex".as_bytes()), (Kind::Text, "/Users/example/.codex/skills/fx-commit/SKILL.md".as_bytes())], expect: Some((Tier::Substring, 1)) },
    Edge { id: "E36", line: 47, query: "commit signed".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes()), (Kind::Text, "Land vercel-labs/fx work with a signed commit".as_bytes()), (Kind::Text, "global .codex".as_bytes()), (Kind::Text, "/Users/example/.codex/skills/fx-commit/SKILL.md".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E37", line: 50, query: "codex".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes()), (Kind::Text, "Land vercel-labs/fx work with a signed commit".as_bytes()), (Kind::Text, "global .codex".as_bytes()), (Kind::Text, "/Users/example/.codex/skills/fx-commit/SKILL.md".as_bytes())], expect: Some((Tier::Substring, 2)) },
    Edge { id: "E38", line: 53, query: "sgnd".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes()), (Kind::Text, "Land vercel-labs/fx work with a signed commit".as_bytes()), (Kind::Text, "global .codex".as_bytes()), (Kind::Text, "/Users/example/.codex/skills/fx-commit/SKILL.md".as_bytes())], expect: None },
    Edge { id: "E39", line: 56, query: "fx-commit".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes()), (Kind::Text, "Land vercel-labs/fx work with a signed commit".as_bytes()), (Kind::Text, "global .codex".as_bytes()), (Kind::Text, "/Users/example/.codex/skills/fx-commit/SKILL.md".as_bytes())], expect: Some((Tier::Exact, 0)) },
    Edge { id: "E40", line: 59, query: "fx-c".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes()), (Kind::Text, "Land vercel-labs/fx work with a signed commit".as_bytes()), (Kind::Text, "global .codex".as_bytes()), (Kind::Text, "/Users/example/.codex/skills/fx-commit/SKILL.md".as_bytes())], expect: Some((Tier::Prefix, 0)) },
    Edge { id: "E41", line: 62, query: "mdl".as_bytes(), fields: &[(Kind::Name, "/model".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E42", line: 63, query: "/Model".as_bytes(), fields: &[(Kind::Name, "/model".as_bytes())], expect: Some((Tier::Exact, 0)) },
    Edge { id: "E43", line: 64, query: "/m".as_bytes(), fields: &[(Kind::Name, "/model".as_bytes())], expect: Some((Tier::Prefix, 0)) },
    Edge { id: "E44", line: 65, query: "m".as_bytes(), fields: &[(Kind::Name, "/fast-mode".as_bytes())], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E45", line: 66, query: "/im".as_bytes(), fields: &[(Kind::Name, "/image".as_bytes()), (Kind::Name, "/img".as_bytes())], expect: Some((Tier::Prefix, 0)) },
    Edge { id: "E46", line: 67, query: "/img".as_bytes(), fields: &[(Kind::Name, "/image".as_bytes()), (Kind::Name, "/img".as_bytes())], expect: Some((Tier::Exact, 1)) },
    Edge { id: "E47", line: 68, query: "renderer fix".as_bytes(), fields: &[(Kind::Name, "Fix renderer".as_bytes()), (Kind::Text, "/Users/example/projects/fx".as_bytes()), (Kind::Text, "inspect footer state".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E48", line: 70, query: "fx".as_bytes(), fields: &[(Kind::Name, "Fix renderer".as_bytes()), (Kind::Text, "/Users/example/projects/fx".as_bytes()), (Kind::Text, "inspect footer state".as_bytes())], expect: Some((Tier::Substring, 1)) },
    Edge { id: "E49", line: 72, query: "footer".as_bytes(), fields: &[(Kind::Name, "Fix renderer".as_bytes()), (Kind::Text, "/Users/example/projects/fx".as_bytes()), (Kind::Text, "inspect footer state".as_bytes())], expect: Some((Tier::Substring, 2)) },
    Edge { id: "E50", line: 74, query: "fr".as_bytes(), fields: &[(Kind::Name, "Fix renderer".as_bytes()), (Kind::Text, "/Users/example/projects/fx".as_bytes()), (Kind::Text, "inspect footer state".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E51", line: 76, query: "insp state".as_bytes(), fields: &[(Kind::Name, "Fix renderer".as_bytes()), (Kind::Text, "/Users/example/projects/fx".as_bytes()), (Kind::Text, "inspect footer state".as_bytes())], expect: Some((Tier::Words, 2)) },
    Edge { id: "E52", line: 78, query: "createissue".as_bytes(), fields: &[(Kind::Name, "create_issue".as_bytes()), (Kind::Text, "Create an issue in a project".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E53", line: 79, query: "create issue".as_bytes(), fields: &[(Kind::Name, "create_issue".as_bytes()), (Kind::Text, "Create an issue in a project".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E54", line: 80, query: "ci".as_bytes(), fields: &[(Kind::Name, "create_issue".as_bytes()), (Kind::Text, "Create an issue in a project".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E55", line: 81, query: "scrollbck".as_bytes(), fields: &[(Kind::Name, "Startup scrollback".as_bytes()), (Kind::Name, "startup_scrollback".as_bytes()), (Kind::Text, "Show earlier conversation when fx starts".as_bytes()), (Kind::Text, "on".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E56", line: 84, query: "on".as_bytes(), fields: &[(Kind::Name, "Startup scrollback".as_bytes()), (Kind::Name, "startup_scrollback".as_bytes()), (Kind::Text, "Show earlier conversation when fx starts".as_bytes()), (Kind::Text, "on".as_bytes())], expect: Some((Tier::Substring, 2)) },
    Edge { id: "E57", line: 87, query: "startup_scroll".as_bytes(), fields: &[(Kind::Name, "Startup scrollback".as_bytes()), (Kind::Name, "startup_scrollback".as_bytes()), (Kind::Text, "Show earlier conversation when fx starts".as_bytes()), (Kind::Text, "on".as_bytes())], expect: Some((Tier::Prefix, 1)) },
    Edge { id: "E58", line: 90, query: "acme corp".as_bytes(), fields: &[(Kind::Name, "Acme Corp".as_bytes()), (Kind::Name, "acme-corp".as_bytes())], expect: Some((Tier::Exact, 0)) },
    Edge { id: "E59", line: 91, query: "acme corp".as_bytes(), fields: &[(Kind::Name, "acme-corp".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E60", line: 92, query: "hi".as_bytes(), fields: &[(Kind::Name, "xhigh".as_bytes())], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E61", line: 93, query: "  claude  ".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E62", line: 94, query: "claude\tsonnet".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E63", line: 95, query: "claude\nsonnet".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E64", line: 96, query: "claude  sonnet".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E65", line: 97, query: "sonnet sonnet".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E66", line: 98, query: "beta alpha".as_bytes(), fields: &[(Kind::Name, "alpha".as_bytes()), (Kind::Text, "beta".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E67", line: 99, query: "alpha".as_bytes(), fields: &[(Kind::Name, "zeta".as_bytes()), (Kind::Name, "alpha".as_bytes())], expect: Some((Tier::Exact, 1)) },
    Edge { id: "E68", line: 100, query: "ab".as_bytes(), fields: &[(Kind::Name, "a-xb".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E69", line: 101, query: "ab".as_bytes(), fields: &[(Kind::Name, "b-a-x-b".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E70", line: 102, query: "aa".as_bytes(), fields: &[(Kind::Name, "a-b-a".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E71", line: 103, query: "gpt".as_bytes(), fields: &[(Kind::Name, "openai/gpt-5".as_bytes())], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E72", line: 104, query: &[b'a'; 256], fields: &[(Kind::Name, &[b'a'; 255])], expect: None },
    Edge { id: "E73", line: 105, query: &[b'a'; 255], fields: &[(Kind::Name, &[b'a'; 256])], expect: Some((Tier::Prefix, 0)) },
    Edge { id: "E74", line: 106, query: "claude\u{a0}sonnet".as_bytes(), fields: &[(Kind::Name, "anthropic/claude-sonnet-4.5".as_bytes())], expect: None },
    Edge { id: "E75", line: 107, query: "a\u{1}b".as_bytes(), fields: &[(Kind::Name, "ab".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E76", line: 108, query: "a".as_bytes(), fields: &[(Kind::Name, "".as_bytes())], expect: None },
    Edge { id: "E77", line: 109, query: "".as_bytes(), fields: &[(Kind::Text, "".as_bytes())], expect: Some((Tier::Exact, 0)) },
    Edge { id: "E78", line: 110, query: "ci ticket".as_bytes(), fields: &[(Kind::Name, "create_issue".as_bytes()), (Kind::Text, "Make a ticket".as_bytes())], expect: Some((Tier::Fuzzy, 0)) },
    Edge { id: "E79", line: 111, query: "éa".as_bytes(), fields: &[(Kind::Name, "é-a".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E80", line: 112, query: "crèmecafé".as_bytes(), fields: &[(Kind::Name, "Crème-CafÉ".as_bytes())], expect: None },
    Edge { id: "E81", line: 113, query: "//".as_bytes(), fields: &[(Kind::Name, "/help".as_bytes())], expect: None },
    Edge { id: "E82", line: 114, query: "!!".as_bytes(), fields: &[(Kind::Name, "high".as_bytes())], expect: None },
    Edge { id: "E83", line: 115, query: "- /".as_bytes(), fields: &[(Kind::Name, "a - / b".as_bytes())], expect: Some((Tier::Substring, 0)) },
    Edge { id: "E84", line: 116, query: "a -".as_bytes(), fields: &[(Kind::Name, "a".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E85", line: 117, query: "--".as_bytes(), fields: &[(Kind::Name, "x".as_bytes()), (Kind::Text, "use -- to stop".as_bytes())], expect: Some((Tier::Substring, 1)) },
    Edge { id: "E86", line: 118, query: "commit                                                        fx".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E87", line: 119, query: "commit                                                         fx".as_bytes(), fields: &[(Kind::Name, "fx-commit".as_bytes())], expect: None },
    Edge { id: "E88", line: 120, query: "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx".as_bytes(), fields: &[(Kind::Name, "short".as_bytes()), (Kind::Text, "yxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxz".as_bytes())], expect: Some((Tier::Substring, 1)) },
    Edge { id: "E89", line: 121, query: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".as_bytes(), fields: &[(Kind::Name, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".as_bytes())], expect: Some((Tier::Exact, 0)) },
    Edge { id: "E90", line: 122, query: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".as_bytes(), fields: &[(Kind::Name, "a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-".as_bytes())], expect: None },
    Edge { id: "E91", line: 123, query: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".as_bytes(), fields: &[(Kind::Name, "a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E92", line: 124, query: " aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  ".as_bytes(), fields: &[(Kind::Name, "a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-a-".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E93", line: 125, query: "éééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééé".as_bytes(), fields: &[(Kind::Name, "é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-".as_bytes())], expect: Some((Tier::Words, 0)) },
    Edge { id: "E94", line: 126, query: "ééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééé".as_bytes(), fields: &[(Kind::Name, "é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-é-".as_bytes())], expect: None },
    Edge { id: "E95", line: 127, query: "-----------------------------------------------------------------".as_bytes(), fields: &[(Kind::Text, "x-----------------------------------------------------------------".as_bytes())], expect: Some((Tier::Substring, 0)) },
];

fn edge_fields(edge: &Edge) -> Vec<Field<'static>> {
    edge.fields
        .iter()
        .map(|(kind, bytes)| Field {
            text: bytes,
            kind: *kind,
        })
        .collect()
}

#[test]
fn edge_table_agrees_with_the_model() {
    assert_eq!(EDGES.len(), 95, "E1 to E95");
    let wrong: Vec<String> = EDGES
        .iter()
        .filter_map(|edge| {
            let got = of(edge.query, &edge_fields(edge)).map(|found| (found.tier, found.field));
            (got != edge.expect).then(|| {
                format!(
                    "{} (edge.json:{}@1da8221ca) {:?}: got {got:?}, want {:?}",
                    edge.id,
                    edge.line,
                    String::from_utf8_lossy(edge.query),
                    edge.expect
                )
            })
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {} edge cases differ:\n{}",
        wrong.len(),
        EDGES.len(),
        wrong.join("\n")
    );
}

// --- The drivers' oracle, and their seeded cases and listings -----------------

/// `oracle.ts:1-154@1da8221ca`, a second implementation of the model over
/// `lib.ts:48-97`'s character atoms. It decodes UTF-8 on its own, so the
/// engine is not checked against itself.
mod oracle {
    use super::super::{Kind, Tier};

    /// One character as the model has it (`atoms`, `lib.ts:76-97`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Atom {
        /// An ASCII letter or digit.
        Alnum(u8),
        /// Any other ASCII byte.
        Sep(u8),
        /// A valid UTF-8 sequence, by its code point.
        Point(u32),
        /// A byte that starts no valid sequence.
        Byte(u8),
    }

    /// `utf8SequenceLength`, `lib.ts:48-64`: 0 when the byte at `index`
    /// starts no valid sequence.
    fn sequence_length(bytes: &[u8], index: usize) -> usize {
        let lead = bytes[index];
        let len = match lead {
            0x00..=0x7f => return 1,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => return 0,
        };
        if index + len > bytes.len() {
            return 0;
        }
        if bytes[index + 1..index + len]
            .iter()
            .any(|byte| byte & 0xc0 != 0x80)
        {
            return 0;
        }
        let point = code_point(bytes, index, len);
        let valid = match len {
            2 => point >= 0x80,
            3 => point >= 0x800 && !(0xd800..=0xdfff).contains(&point),
            _ => (0x10000..=0x10ffff).contains(&point),
        };
        if valid {
            len
        } else {
            0
        }
    }

    fn code_point(bytes: &[u8], index: usize, len: usize) -> u32 {
        let masks = [0, 0x7f, 0x1f, 0x0f, 0x07];
        bytes[index + 1..index + len]
            .iter()
            .fold(u32::from(bytes[index] & masks[len]), |point, byte| {
                (point << 6) | u32::from(byte & 0x3f)
            })
    }

    pub(super) fn atoms(bytes: &[u8]) -> Vec<Atom> {
        let mut out = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte < 0x80 {
                out.push(if byte.is_ascii_alphanumeric() {
                    Atom::Alnum(byte)
                } else {
                    Atom::Sep(byte)
                });
                index += 1;
                continue;
            }
            let len = sequence_length(bytes, index);
            if len >= 2 {
                out.push(Atom::Point(code_point(bytes, index, len)));
                index += len;
            } else {
                out.push(Atom::Byte(byte));
                index += 1;
            }
        }
        out
    }

    fn fold(atom: Atom) -> Atom {
        match atom {
            Atom::Alnum(byte) => Atom::Alnum(byte.to_ascii_lowercase()),
            other => other,
        }
    }

    fn same(a: Atom, b: Atom) -> bool {
        fold(a) == fold(b)
    }

    fn is_sep(atom: Atom) -> bool {
        matches!(atom, Atom::Sep(_))
    }

    fn is_digit(atom: Atom) -> bool {
        matches!(atom, Atom::Alnum(byte) if byte.is_ascii_digit())
    }

    fn is_blank(atom: Atom) -> bool {
        matches!(atom, Atom::Sep(b' ' | b'\t' | b'\n' | b'\r'))
    }

    fn same_seq(a: &[Atom], b: &[Atom]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(*x, *y))
    }

    fn starts_with(s: &[Atom], p: &[Atom]) -> bool {
        p.len() <= s.len() && same_seq(&s[..p.len()], p)
    }

    fn contains(s: &[Atom], n: &[Atom]) -> bool {
        (0..=s.len().saturating_sub(n.len()))
            .any(|i| i + n.len() <= s.len() && same_seq(&s[i..i + n.len()], n))
    }

    fn trim(s: &[Atom]) -> &[Atom] {
        let start = s
            .iter()
            .position(|atom| !is_blank(*atom))
            .unwrap_or(s.len());
        let end = s
            .iter()
            .rposition(|atom| !is_blank(*atom))
            .map_or(start, |last| last + 1);
        &s[start..end]
    }

    fn words(s: &[Atom]) -> Vec<&[Atom]> {
        s.split(|atom| is_blank(*atom))
            .filter(|word| !word.is_empty())
            .collect()
    }

    fn compact(s: &[Atom]) -> Vec<Atom> {
        s.iter().copied().filter(|atom| !is_sep(*atom)).collect()
    }

    /// R9, `wordStart`, `oracle.ts:64-70`.
    fn word_start(f: &[Atom], i: usize) -> bool {
        if is_sep(f[i]) {
            return false;
        }
        if i == 0 || is_sep(f[i - 1]) {
            return true;
        }
        is_digit(f[i - 1]) != is_digit(f[i])
    }

    fn run_in(f: &[Atom], w: &[Atom]) -> bool {
        let cw = compact(w);
        !cw.is_empty() && contains(&compact(f), &cw)
    }

    fn fuzzy_in(f: &[Atom], w: &[Atom]) -> bool {
        let cw = compact(w);
        let Some(first) = cw.first() else {
            return false;
        };
        let Some(anchor) = (0..f.len()).find(|&i| word_start(f, i) && same(f[i], *first)) else {
            return false;
        };
        let mut at = anchor + 1;
        for c in &cw[1..] {
            while at < f.len() && !same(f[at], *c) {
                at += 1;
            }
            if at >= f.len() {
                return false;
            }
            at += 1;
        }
        true
    }

    fn whole_tier(kind: Kind, f: &[Atom], t: &[Atom]) -> Option<Tier> {
        if kind == Kind::Name && same_seq(f, t) {
            Some(Tier::Exact)
        } else if kind == Kind::Name && starts_with(f, t) {
            Some(Tier::Prefix)
        } else if contains(f, t) {
            Some(Tier::Substring)
        } else {
            None
        }
    }

    fn word_tier(kind: Kind, f: &[Atom], w: &[Atom]) -> Option<Tier> {
        match kind {
            Kind::Name if run_in(f, w) => Some(Tier::Words),
            Kind::Name if fuzzy_in(f, w) => Some(Tier::Fuzzy),
            Kind::Name => None,
            Kind::Text => contains(f, w).then_some(Tier::Words),
        }
    }

    /// R1 to R7 and R12 (`match`, `oracle.ts:118-138`); `field` counts
    /// from 0.
    pub(super) fn match_atoms(q: &[Atom], fields: &[(Kind, Vec<Atom>)]) -> Option<(Tier, usize)> {
        let t = trim(q);
        if t.is_empty() {
            return Some((Tier::Exact, 0));
        }
        let whole: Vec<Option<Tier>> = fields
            .iter()
            .map(|(kind, f)| whole_tier(*kind, f, t))
            .collect();
        let top = whole.iter().copied().max().flatten();
        if let Some(tier) = top.filter(|tier| *tier >= Tier::Substring) {
            return Some((
                tier,
                whole.iter().position(|each| *each == top).unwrap_or(0),
            ));
        }
        if t.len() > 64 {
            return None;
        }
        let ws: Vec<&[Atom]> = words(t)
            .into_iter()
            .filter(|w| w.iter().any(|atom| !is_sep(*atom)))
            .collect();
        if ws.is_empty() {
            return None;
        }
        let per: Vec<Vec<Option<Tier>>> = ws
            .iter()
            .map(|w| {
                fields
                    .iter()
                    .map(|(kind, f)| word_tier(*kind, f, w))
                    .collect()
            })
            .collect();
        let level: Vec<Option<Tier>> = per
            .iter()
            .map(|row| row.iter().copied().max().flatten())
            .collect();
        if level.contains(&None) {
            return None;
        }
        let tier = level.iter().copied().min().flatten()?;
        let field = per
            .iter()
            .zip(&level)
            .map(|(row, best)| row.iter().position(|each| each == best).unwrap_or(0))
            .min()
            .unwrap_or(0);
        Some((tier, field))
    }

    /// R10 and R11 (`listing`, `oracle.ts:140-154`): the positions a
    /// listing shows, from 0, in order.
    pub(super) fn listing(
        items: &[Vec<(Kind, Vec<Atom>)>],
        q: &[Atom],
        ranked: bool,
    ) -> Vec<usize> {
        let matches: Vec<Option<(Tier, usize)>> =
            items.iter().map(|fields| match_atoms(q, fields)).collect();
        let mut shown: Vec<usize> = (0..items.len()).filter(|i| matches[*i].is_some()).collect();
        if !ranked {
            let as_typed: Vec<usize> = shown
                .iter()
                .copied()
                .filter(|i| matches[*i].is_some_and(|(tier, _)| tier >= Tier::Substring))
                .collect();
            return if as_typed.is_empty() { shown } else { as_typed };
        }
        shown.sort_by(|i, j| {
            let (a_tier, a_field) = matches[*i].unwrap_or((Tier::Fuzzy, 0));
            let (b_tier, b_field) = matches[*j].unwrap_or((Tier::Fuzzy, 0));
            b_tier
                .cmp(&a_tier)
                .then(a_field.cmp(&b_field))
                .then(i.cmp(j))
        });
        shown
    }
}

/// `seededRandom`, `lib.ts:119-129@1da8221ca` (Mulberry32).
struct Mulberry(u32);

impl Mulberry {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = self.0;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        f64::from(t ^ (t >> 14)) / 4_294_967_296.0
    }

    /// `pick`, `cases.ts:65-67`.
    fn pick<'l, T>(&mut self, list: &'l [T]) -> &'l T {
        &list[(self.next() * list.len() as f64) as usize]
    }

    /// `int`, `cases.ts:69-71`: `lo..=hi`.
    fn int(&mut self, lo: usize, hi: usize) -> usize {
        lo + (self.next() * (hi - lo + 1) as f64) as usize
    }

    /// `fromList`, `cases.ts:73-78`.
    fn sample_string(&mut self, list: &[&str], max_len: usize) -> String {
        let len = self.int(0, max_len);
        (0..len).map(|_| *self.pick(list)).collect()
    }
}

// `cases.ts:46-63@1da8221ca`: model ids, skill names and descriptions,
// command names, session titles, MCP tools, settings labels, team slugs.
const NAMES: [&str; 27] = [
    "anthropic/claude-sonnet-4.5",
    "anthropic/claude-opus-4.8",
    "openai/gpt-5.4",
    "openai/gpt-4o-mini",
    "google/gemini-3.1-pro-preview",
    "zai/glm-4.7",
    "xai/grok-4.6",
    "deepseek/deepseek-v4.1-flash-1017",
    "fx-commit",
    "zig-best-practices",
    "workflow-helper",
    "/model",
    "/mcp",
    "/fast-mode",
    "/image",
    "Fix renderer",
    "Add OAuth login",
    "create_issue",
    "list_projects",
    "Startup scrollback",
    "acme-corp",
    "Acme Corp",
    "xhigh",
    "ultrafast",
    "修复渲染器",
    "café-crème",
    "🚀 launch plan",
];
const TEXTS: [&str; 13] = [
    "Land vercel-labs/fx work with a signed commit",
    "global .codex",
    "workspace skills/",
    "/Users/example/.codex/skills/fx-commit/SKILL.md",
    "/Users/example/projects/fx",
    "inspect footer state",
    "Create an issue in a project",
    "Show earlier conversation when fx starts",
    "on",
    "off",
    "choose what model and reasoning effort to use",
    "Make a ticket",
    "",
];
const ATOMS_TINY: [&str; 7] = ["a", "A", "b", "1", "-", " ", "é"];
const UNICODE: [&str; 14] = [
    "é", "É", "渲", "染", "🚀", "\u{a0}", "\u{301}", "ß", "İ", "ﬁ", "\u{200b}", "a", "-", " ",
];
const PUNCT: [&str; 13] = [
    "-", "_", ".", "/", ":", " ", "\t", "@", "#", "(", ")", "a", "1",
];
const EDGE_BYTES: [u8; 17] = [
    0x61, 0x41, 0x62, 0x31, 0x2d, 0x20, 0x09, 0xc3, 0xa9, 0xe2, 0x82, 0xac, 0xf0, 0x9f, 0x80, 0xff,
    0xc0,
];

/// `target.split(/[^A-Za-z0-9]+/)`, empty pieces at either end kept.
fn split_words(target: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut in_gap = false;
    for (index, c) in target.char_indices() {
        let word = c.is_ascii_alphanumeric();
        if !word && !in_gap {
            pieces.push(&target[start..index]);
            in_gap = true;
        } else if word && in_gap {
            start = index;
            in_gap = false;
        }
    }
    pieces.push(if in_gap { "" } else { &target[start..] });
    pieces
}

/// `realisticQuery`, `cases.ts:80-107`: a slice, its words, a typo, swapped
/// case or separators, or something unrelated.
fn realistic_query(random: &mut Mulberry, target: &str) -> String {
    let chars: Vec<char> = target.chars().collect();
    let last = chars.len().saturating_sub(1);
    match random.int(0, 7) {
        0 => {
            let start = random.int(0, last);
            let end = (start + random.int(1, 8)).min(chars.len());
            chars[start.min(chars.len())..end].iter().collect()
        }
        1 => split_words(target)
            .into_iter()
            .filter(|_| random.next() < 0.6)
            .collect::<Vec<_>>()
            .join(" "),
        2 => {
            let at = random.int(0, last);
            chars
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != at)
                .map(|(_, c)| *c)
                .collect()
        }
        3 => chars
            .iter()
            .flat_map(|c| {
                if random.next() < 0.4 {
                    c.to_uppercase().collect::<Vec<_>>()
                } else {
                    vec![*c]
                }
            })
            .collect(),
        4 => chars
            .iter()
            .map(|c| {
                if matches!(c, '-' | '_' | '/' | '.') {
                    (*random.pick(&[" ", "", "-", "_"])).to_string()
                } else {
                    c.to_string()
                }
            })
            .collect(),
        5 => split_words(target)
            .into_iter()
            .map(|word| {
                let keep = random.int(1, 3);
                word.chars().take(keep).collect::<String>()
            })
            .collect(),
        6 => random.sample_string(&["a", "e", "o", "s", "t", "4", "-", " "], 4),
        _ => {
            let name = *random.pick(&NAMES);
            let keep = random.int(1, 6);
            String::from_utf16_lossy(&name.encode_utf16().take(keep).collect::<Vec<_>>())
        }
    }
}

#[test]
fn a_seeded_slice_can_end_in_the_middle_of_a_surrogate_pair() {
    // The default arm in cases.ts uses String.slice, which counts UTF-16
    // units. This seed takes just the first half of 🚀. TextEncoder writes
    // U+FFFD for that unpaired surrogate.
    assert_eq!(realistic_query(&mut Mulberry(471), "unused"), "�");
}

/// `randomBytes`, `cases.ts:109-120`.
fn random_bytes(random: &mut Mulberry, max_len: usize) -> Vec<u8> {
    let len = random.int(0, max_len);
    (0..len)
        .map(|_| {
            if random.next() < 0.5 {
                *random.pick(&EDGE_BYTES)
            } else {
                random.int(0, 255) as u8
            }
        })
        .collect()
}

/// One seeded case: the query and an item's fields.
struct Case {
    id: String,
    query: Vec<u8>,
    fields: Vec<(Kind, Vec<u8>)>,
}

/// `randomCases`, `cases.ts:122-163`: `count` cases cycling through the
/// `tiny`, `realistic`, `unicode`, `punct` and `bytes` families.
fn random_cases(seed: u32, count: usize, max_bytes: usize) -> Vec<Case> {
    let mut random = Mulberry(seed);
    let families = ["tiny", "realistic", "unicode", "punct", "bytes"];
    (0..count)
        .map(|n| {
            let family = families[n % families.len()];
            let field_count = random.int(1, 4);
            let kinds: Vec<Kind> = (0..field_count)
                .map(|index| {
                    if index == 0 || random.next() < 0.4 {
                        Kind::Name
                    } else {
                        Kind::Text
                    }
                })
                .collect();
            let (query, fields) = match family {
                "tiny" => {
                    let fields = kinds
                        .iter()
                        .map(|kind| (*kind, random.sample_string(&ATOMS_TINY, 6).into_bytes()))
                        .collect();
                    (random.sample_string(&ATOMS_TINY, 5).into_bytes(), fields)
                }
                "realistic" => {
                    let fields: Vec<(Kind, Vec<u8>)> = kinds
                        .iter()
                        .map(|kind| {
                            let text = if *kind == Kind::Name {
                                *random.pick(&NAMES)
                            } else {
                                *random.pick(&TEXTS)
                            };
                            (*kind, text.as_bytes().to_vec())
                        })
                        .collect();
                    let picked = String::from_utf8_lossy(&random.pick(&fields).1).into_owned();
                    let target = if picked.is_empty() {
                        (*random.pick(&NAMES)).to_string()
                    } else {
                        picked
                    };
                    (realistic_query(&mut random, &target).into_bytes(), fields)
                }
                "unicode" => {
                    let fields = kinds
                        .iter()
                        .map(|kind| (*kind, random.sample_string(&UNICODE, 8).into_bytes()))
                        .collect();
                    (random.sample_string(&UNICODE, 4).into_bytes(), fields)
                }
                "punct" => {
                    let fields = kinds
                        .iter()
                        .map(|kind| (*kind, random.sample_string(&PUNCT, 8).into_bytes()))
                        .collect();
                    (random.sample_string(&PUNCT, 5).into_bytes(), fields)
                }
                _ => {
                    let fields = kinds
                        .iter()
                        .map(|kind| (*kind, random_bytes(&mut random, max_bytes)))
                        .collect();
                    (random_bytes(&mut random, max_bytes.min(16)), fields)
                }
            };
            Case {
                id: format!("{family}-{seed}-{n}"),
                query,
                fields,
            }
        })
        .collect()
}

fn as_fields(fields: &[(Kind, Vec<u8>)]) -> Vec<Field<'_>> {
    fields
        .iter()
        .map(|(kind, bytes)| Field {
            text: bytes,
            kind: *kind,
        })
        .collect()
}

fn as_atoms(fields: &[(Kind, Vec<u8>)]) -> Vec<(Kind, Vec<oracle::Atom>)> {
    fields
        .iter()
        .map(|(kind, bytes)| (*kind, oracle::atoms(bytes)))
        .collect()
}

/// `verify.ts:32@1da8221ca`: the drivers' default seed.
const DRIVER_SEED: u32 = 20_261_028;

#[test]
fn the_oracle_agrees_with_the_edge_table() {
    // The drivers' `oracle` stage (`GOAL.md:107@1da8221ca`, G5): the port
    // must hold the hand-worked table before it judges the engine.
    let wrong: Vec<_> = EDGES
        .iter()
        .filter_map(|edge| {
            let fields: Vec<_> = edge
                .fields
                .iter()
                .map(|(kind, bytes)| (*kind, oracle::atoms(bytes)))
                .collect();
            let got = oracle::match_atoms(&oracle::atoms(edge.query), &fields);
            (got != edge.expect).then_some(edge.id)
        })
        .collect();
    assert!(wrong.is_empty(), "the oracle port misses {wrong:?}");
}

#[test]
fn the_engine_agrees_with_the_oracle_on_seeded_cases() {
    // `randomThroughEngine` (`engine.ts:113-126@1da8221ca`): the drivers'
    // 20,000 differential cases, seed + 7, fields up to 64 bytes
    // (`verify.ts:34,131`).
    let cases = random_cases(DRIVER_SEED + 7, 20_000, 64);
    let differ: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            let got =
                of(&case.query, &as_fields(&case.fields)).map(|found| (found.tier, found.field));
            let want = oracle::match_atoms(&oracle::atoms(&case.query), &as_atoms(&case.fields));
            (got != want).then(|| {
                format!(
                    "{} query {:?}: got {got:?}, oracle {want:?}",
                    case.id, case.query
                )
            })
        })
        .take(20)
        .collect();
    assert!(
        differ.is_empty(),
        "the engine and the oracle differ:\n{}",
        differ.join("\n")
    );
}

/// A listing to check: items, the query, ranked or filtered.
struct Listing {
    items: Vec<Vec<(Kind, Vec<u8>)>>,
    query: Vec<u8>,
    ranked: bool,
}

/// `randomListings`, `mutations.ts:81-95@1da8221ca`: consecutive cases'
/// fields as items, one of their queries, ranked and filtered by turns, and
/// every fourth list repeating its first item.
fn random_listings(cases: &[Case]) -> Vec<Listing> {
    const MAX_ITEMS: usize = 6;
    let mut lists = Vec::new();
    let mut start = 0;
    let mut n = 0;
    while start + 2 <= cases.len() {
        let size = 2 + n % (MAX_ITEMS - 1);
        let group = &cases[start..(start + size).min(cases.len())];
        start += size;
        let mut items: Vec<Vec<(Kind, Vec<u8>)>> =
            group.iter().map(|case| case.fields.clone()).collect();
        if n % 4 == 0 {
            items.push(items[0].clone());
        }
        lists.push(Listing {
            items,
            query: group[n % group.len()].query.clone(),
            ranked: n % 2 == 0,
        });
        n += 1;
    }
    lists
}

/// `floorListings`, `mutations.ts:97-122@1da8221ca`: lists that make R11
/// matter -- an item holding an ASCII query as typed, one holding only its
/// word characters with a hyphen between each, and one that misses.
fn floor_listings(cases: &[Case], count: usize) -> Vec<Listing> {
    let mut lists = Vec::new();
    for case in cases {
        if lists.len() >= count {
            break;
        }
        if !case.query.is_ascii() {
            continue;
        }
        let word_bytes: Vec<u8> = case
            .query
            .iter()
            .copied()
            .filter(u8::is_ascii_alphanumeric)
            .collect();
        if word_bytes.len() < 2 {
            continue;
        }
        let spread: Vec<u8> = word_bytes
            .iter()
            .enumerate()
            .flat_map(|(index, byte)| {
                if index == 0 {
                    vec![*byte]
                } else {
                    vec![b'-', *byte]
                }
            })
            .collect();
        let mut as_typed = vec![b'~'];
        as_typed.extend_from_slice(&case.query);
        as_typed.push(b'~');
        let near_miss = vec![(Kind::Name, spread)];
        let as_typed = vec![(Kind::Name, as_typed)];
        let other = vec![(Kind::Name, b"#".to_vec())];
        let n = lists.len();
        let items = match n % 3 {
            0 => vec![near_miss, as_typed, other],
            1 => vec![as_typed, other, near_miss],
            _ => vec![other, near_miss],
        };
        lists.push(Listing {
            items,
            query: case.query.clone(),
            ranked: n % 2 != 0,
        });
    }
    lists
}

#[test]
fn listings_agree_with_the_oracle() {
    // `listingsThroughEngine` (`engine.ts:96-104@1da8221ca`): 3,000 cases at
    // seed + 19 with fields up to 32 bytes, 400 floor listings and the
    // random ones, each listed by the real `Ranking` or `Filter`.
    let cases = random_cases(DRIVER_SEED + 19, 3_000, 32);
    let mut lists = floor_listings(&cases, 400);
    lists.extend(random_listings(&cases));
    assert!(lists.len() > 1_000, "only {} listings", lists.len());
    let mut differ = Vec::new();
    for (index, list) in lists.iter().enumerate() {
        let items: Vec<Vec<Field<'_>>> =
            list.items.iter().map(|fields| as_fields(fields)).collect();
        let matches = |position: usize| of(&list.query, &items[position]);
        let shown: Vec<usize> = if list.ranked {
            let ranking = Ranking::new(matches, items.len());
            let walked: Vec<usize> = ranking.iter().collect();
            assert_eq!(ranking.count(), walked.len(), "listing {index}");
            for (rank, position) in walked.iter().enumerate() {
                assert_eq!(ranking.at(rank), Some(*position), "listing {index}");
                assert_eq!(ranking.rank_of(*position), Some(rank), "listing {index}");
            }
            walked
        } else {
            let filter = Filter::new(matches, items.len());
            (0..filter.count()).filter_map(|at| filter.at(at)).collect()
        };
        let atom_items: Vec<_> = list.items.iter().map(|fields| as_atoms(fields)).collect();
        let want = oracle::listing(&atom_items, &oracle::atoms(&list.query), list.ranked);
        if shown != want {
            differ.push(format!(
                "listing {index} (ranked {}): got {shown:?}, oracle {want:?}",
                list.ranked
            ));
        }
    }
    assert!(
        differ.is_empty(),
        "{} listings differ:\n{}",
        differ.len(),
        differ.join("\n")
    );
}
