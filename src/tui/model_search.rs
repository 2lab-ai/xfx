//! `/model`'s search: how well a model's id matches what the composer holds,
//! and the order the matches are listed in.
//!
//! fx v0.0.20's `modelIdMatch` over the shared matcher
//! (`src/core/app/model_cache_runtime.zig:400-407@1da8221ca`;
//! [`super::fuzzy_match`]), and the ranking the menu and the `/model <query>`
//! column list by (`ModelMenuMatches`, `CatalogIdMatches`, `:409-462`;
//! `modelCompletions`, `:1150-1169`). The menu ([`super::model_menu`], and
//! `/settings`' Model row through it) and the column
//! ([`super::model_column`]) both list through [`ranked`]. `/model <word>`
//! sent as a command resolves by the router's own score
//! ([`crate::provider::model::fuzzy_model_score`]).
//!
//! The query is read against two name fields: the **whole** `provider/model`
//! id, so one query can name both the provider and the model, and the
//! model's own name after the last `/`, so typing that name exactly lists it
//! first (`gpt-4o` finds `openai/gpt-4o` before `openai/gpt-4o-mini`).
//!
//! fx v0.0.16 read only the whole id, in three ranks with no `exact` or
//! `prefix` (`matchModelQuery`, `model_cache_runtime.zig:349-447@481104fd`).
//! The two agree on what matches and in what order, but for three things
//! v0.0.20 changed: the as-typed rows are ordered among themselves (`exact`,
//! then `prefix`, then `substring`, the lower field first), a character
//! outside ASCII is one word character where v0.0.16 read each of its bytes
//! as punctuation, and a query over 64 characters matches only an id that
//! holds it as typed.

use super::fuzzy_match::{self, Field, Match, Ranking};

/// How well `id` matches `query` (`modelIdMatch`, `:404-407`): the whole id,
/// then the name after its last `/`, both name fields.
pub(crate) fn of(id: &str, query: &str) -> Option<Match> {
    match id.rfind('/') {
        Some(slash) => fuzzy_match::of(query, &[Field::name(id), Field::name(&id[slash + 1..])]),
        None => fuzzy_match::of(query, &[Field::name(id)]),
    }
}

/// The `items` whose id matches `query`, ranked by fuzzy_match's R10 --
/// better tiers first, then the lower field, equal ones in the order given
/// (`modelMenuItemAt` over `modelMenuRanking`, `:374-452`;
/// `modelCompletions`, `:1150-1169`). Each id is matched once.
pub(crate) fn ranked<'a, T>(
    items: impl IntoIterator<Item = &'a T>,
    id: impl Fn(&T) -> &str,
    query: &str,
) -> Vec<&'a T> {
    let items: Vec<&'a T> = items.into_iter().collect();
    let matches: Vec<Option<Match>> = items.iter().map(|item| of(id(item), query)).collect();
    Ranking::new(|position: usize| matches[position], items.len())
        .iter()
        .map(|position| items[position])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::fuzzy_match::Tier;

    fn tier(id: &str, query: &str) -> Option<Tier> {
        of(id, query).map(|found| found.tier)
    }

    fn found(tier: Tier, field: usize) -> Option<Match> {
        Some(Match { tier, field })
    }

    #[test]
    fn queries_match_the_full_id_as_typed_by_words_and_fuzzily() {
        // fx v0.0.16's table (`model queries match the full id verbatim, by
        // words, and fuzzily`, `model_cache_runtime.zig:2060-2084@481104fd`),
        // which v0.0.20 keeps, its as-typed rank split into three
        // (`fuzzy_match.zig:17-28@1da8221ca`).
        const ID: &str = "anthropic/claude-sonnet-4.5";
        for query in ["", " \t"] {
            assert_eq!(of(ID, query), found(Tier::Exact, 0), "{query:?}");
        }
        // The model's own name starts with it; the whole id starts with it.
        assert_eq!(of(ID, " Claude-Sonnet "), found(Tier::Prefix, 1));
        assert_eq!(of(ID, "ANTHROPIC/claude"), found(Tier::Prefix, 0));
        assert_eq!(of(ID, "sonnet-4"), found(Tier::Substring, 0));
        for query in [
            "claude sonnet 4.5",
            "anthropic sonnet",
            "Sonnet45",
            "sonnet 4-5",
            "anthropic / sonnet",
        ] {
            assert_eq!(of(ID, query), found(Tier::Words, 0), "{query:?}");
        }
        assert_eq!(tier(ID, "cs45"), Some(Tier::Fuzzy));
        assert_eq!(tier(ID, "anthropic sonet"), Some(Tier::Fuzzy));
        assert_eq!(tier("acme/gpt4omni", "omi"), Some(Tier::Fuzzy));
        assert_eq!(tier("acme/gpt4omni", "mi"), None);
        for query in ["opus", "sonnet opus", "nthrpc", "- /"] {
            assert_eq!(of(ID, query), None, "{query:?}");
        }
        assert_eq!(of("", "a"), None);
    }

    #[test]
    fn a_word_starts_after_punctuation_and_at_a_letter_digit_turn_only() {
        assert_eq!(tier("acme/DeepSeekCoder", "dsc"), Some(Tier::Fuzzy));
        assert_eq!(tier("acme/DeepSeekCoder", "sc"), None);
        assert_eq!(tier("openai/gpt-4o", "g4o"), Some(Tier::Fuzzy));
        assert_eq!(tier("openai/gpt-4o", "o4"), Some(Tier::Fuzzy), "openai's o");
        assert_eq!(tier("x/a1b2", "b"), Some(Tier::Substring));
        assert_eq!(tier("x/a1b2", "x12"), Some(Tier::Fuzzy));
        assert_eq!(tier("x/ab12", "b1"), Some(Tier::Substring));
        assert_eq!(tier("x/ab12", "bx"), None, "b is not a word start");
        // Only the first letter is anchored; the rest follow it in order.
        assert_eq!(tier("q/ab-ac-ad", "aad"), Some(Tier::Fuzzy));
        assert_eq!(tier("q/ab-ac", "aca"), None);
    }

    #[test]
    fn the_worst_word_decides_and_a_word_of_punctuation_only_is_passed_over() {
        let id = "anthropic/claude-sonnet-4.5";
        assert_eq!(tier(id, "sonet anthropic"), Some(Tier::Fuzzy));
        assert_eq!(tier(id, "anthropic sonet"), Some(Tier::Fuzzy));
        assert_eq!(tier(id, "claude - sonnet"), Some(Tier::Words));
        assert_eq!(tier(id, "-"), Some(Tier::Substring), "as typed");
        assert_eq!(tier(id, ". /"), None, "no word left, not as typed");
        assert_eq!(tier(id, "\u{e9}"), None);
        assert_eq!(of("acme/caf\u{e9}-1", "caf\u{e9}"), found(Tier::Prefix, 1));
        // fx v0.0.16 read `é`'s bytes as punctuation, so `caf1` ran as
        // words. v0.0.20 reads `é` as one word character (R8,
        // `fuzzy_match.zig:161-164@1da8221ca`), as it reads `e`: `caf1` no
        // longer runs, and has its letters in order from a word start.
        assert_eq!(tier("acme/caf\u{e9}-1", "caf1"), Some(Tier::Fuzzy));
        assert_eq!(tier("acme/cafe-1", "caf1"), Some(Tier::Fuzzy));
        assert_eq!(tier("acme/caf-1", "caf1"), Some(Tier::Words));
    }

    #[test]
    fn better_ranks_list_first_and_a_rank_keeps_the_order_given() {
        let ids = [
            "openai/gpt-5",
            "anthropic/claude-opus-4.8",
            "acme/gpt4omni",
            "acme/gpt5-lite",
            "openai/gpt-4.5-preview",
        ];
        let list = |query: &str| ranked(ids.iter(), |id: &&str| *id, query);
        assert_eq!(
            list("gpt5"),
            [
                &"acme/gpt5-lite",
                &"openai/gpt-5",
                &"openai/gpt-4.5-preview"
            ]
        );
        assert_eq!(
            list("gpt 5"),
            [
                &"openai/gpt-5",
                &"acme/gpt5-lite",
                &"openai/gpt-4.5-preview"
            ]
        );
        assert_eq!(list("   ").len(), ids.len());
        assert!(list("mi").is_empty());
    }

    #[test]
    fn the_menu_ranks_fuzzy_matches_below_verbatim_ones() {
        // `model menu ranks fuzzy matches below verbatim ones and keeps the
        // selection`, `model_cache_runtime.zig:2687-2711@1da8221ca`, and
        // `model completions rank fuzzy matches below verbatim ones`,
        // `:2772-2803`: the one ranking both read.
        let ids = [
            "openai/gpt-4.5-preview",
            "openai/gpt-5",
            "anthropic/claude-opus-4.8",
            "acme/gpt5-lite",
        ];
        let list = |query: &str| ranked(ids.iter(), |id: &&str| *id, query);
        assert_eq!(
            list("gpt5"),
            [
                &"acme/gpt5-lite",
                &"openai/gpt-5",
                &"openai/gpt-4.5-preview"
            ]
        );
        // Under the OpenAI tab: the menu leaves the other rows out first.
        let openai = ranked(
            ids.iter().filter(|id| id.starts_with("openai/")),
            |id: &&str| *id,
            "gpt5",
        );
        assert_eq!(openai, [&"openai/gpt-5", &"openai/gpt-4.5-preview"]);
        assert_eq!(list("anthropic opus"), [&"anthropic/claude-opus-4.8"]);
        assert_eq!(list(""), ids.iter().collect::<Vec<_>>());
    }

    #[test]
    fn a_models_own_name_ranks_it_above_longer_ids_that_contain_it() {
        // `model_cache_runtime.zig:2746-2770@1da8221ca`. fx v0.0.16 listed
        // the three `gpt-4o` rows as one rank, in catalog order.
        let ids = [
            "openai/gpt-4o-mini",
            "azure/gpt-4o-mini-tts",
            "openai/gpt-4o",
            "standalone",
        ];
        let list = |query: &str| ranked(ids.iter(), |id: &&str| *id, query);
        assert_eq!(
            list("GPT-4o"),
            [
                &"openai/gpt-4o",
                &"openai/gpt-4o-mini",
                &"azure/gpt-4o-mini-tts"
            ]
        );
        assert_eq!(list("stand").first(), Some(&&"standalone"));
        assert_eq!(of("standalone", "stand"), found(Tier::Prefix, 0));
        assert_eq!(of("openai/gpt-4o", "gpt-4o"), found(Tier::Exact, 1));
        assert_eq!(of("openai/gpt-4o", "ai/gpt"), found(Tier::Substring, 0));
    }

    #[test]
    fn a_query_over_64_characters_finds_only_an_id_that_holds_it() {
        // fuzzy_match's R12 (`max_fuzzy_chars`,
        // `fuzzy_match.zig:37-40@1da8221ca`), which fx v0.0.16 did not
        // have: a pasted paragraph finds a model only where its id holds the
        // paragraph as typed, however many of its words the id has.
        const ID: &str = "anthropic/claude-sonnet-4.5";
        let over = "claude sonnet ".repeat(5);
        assert_eq!(over.trim().len(), 69);
        assert_eq!(of(ID, &over), None);
        let fits = format!("{}sonnet", "claude sonnet ".repeat(4));
        assert_eq!(fits.len(), 62);
        assert_eq!(tier(ID, &fits), Some(Tier::Words));
        let id = format!("acme/{}", "m".repeat(70));
        assert_eq!(of(&id, &"m".repeat(70)), found(Tier::Exact, 1));
    }
}
