//! The one matcher for every menu and picker that filters a list as the user
//! types: [`of`] says whether an item matches a query and how well,
//! [`Ranking`] lists the matches best first and [`Filter`] keeps a caller's
//! own order. Each caller keeps its own base order, grouping and windowing.
//!
//! fx v0.0.20's `src/core/shared/fuzzy_match.zig@1da8221ca`, rule for rule
//! (R1 to R12 in fx's `tests/tla/fuzzy_match/design/GOAL.md:49-62`, which
//! `spec/FuzzyMatch.tla` defines step by step):
//!
//! - **R1** tiers rank `exact > prefix > substring > words > fuzzy`; no match
//!   is `None`.
//! - **R2** the query is trimmed of spaces, tabs, CRs and LFs; an empty one
//!   matches every item as `exact` on field 0.
//! - **R3** the whole query: a [`Kind::Name`] field gives `exact` when it is
//!   the query and `prefix` when it starts with it, any field `substring`
//!   when it holds it. The best tier wins, the lowest field on ties.
//! - **R4** words: the query splits at whitespace, a word with no word
//!   character is passed over, and a word matches a name when its word
//!   characters run consecutively among the name's (punctuation ignored on
//!   both sides), a [`Kind::Text`] field only when the field holds the word
//!   as typed.
//! - **R5** fuzzy: a word that misses by R4 still matches a name when its
//!   word characters appear in order, the first at a name word's start. A
//!   text field never matches so, nor gives `exact` or `prefix`.
//! - **R6** a query of only punctuation matches only as typed.
//! - **R7** `words`/`fuzzy` report the lowest field that gave a word its best
//!   match.
//! - **R8** ASCII letters and digits are word characters, letters folded;
//!   every other ASCII byte separates; a valid UTF-8 sequence, or one byte
//!   that starts none, is one word character compared exactly. No match
//!   splits a sequence.
//! - **R9** a name word starts at index 0, after a separator, and where a
//!   digit meets a non-digit (`gpt-4o` has `gpt`, `4`, `o`).
//! - **R10** [`Ranking`]: tier, best first, then the lowest field, then base
//!   order.
//! - **R11** [`Filter`]: base order, keeping only the as-typed matches
//!   (`substring` or better) whenever any item has one.
//! - **R12** a trimmed query over 64 characters (R8's count) matches only as
//!   typed.
//!
//! The text is bytes, not `str`: what a field holds is matched as fx matches
//! it, invalid UTF-8 included. Nothing here allocates or keeps state.

/// How well an item matches, worst first (R1; `Tier`,
/// `fuzzy_match.zig:17-35@1da8221ca`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Tier {
    /// Every query word matched, at least one only by its letters in order
    /// (R5).
    Fuzzy,
    /// Every query word matched as typed, ignoring punctuation in names (R4).
    Words,
    /// A field holds the whole query (R3).
    Substring,
    /// A name field starts with the whole query (R3).
    Prefix,
    /// A name field is the whole query (R3).
    Exact,
}

impl Tier {
    /// Whether this tier holds the whole query as typed (R3), the matches a
    /// filtered listing prefers (R11; `isAsTyped`, `:30-34`).
    // M2-2 and M2-4's filtered menus are the callers outside tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_as_typed(self) -> bool {
        self >= Tier::Substring
    }

    /// Where this tier sits in a ranking's buckets.
    fn rank(self) -> usize {
        self as usize
    }
}

/// R12: the most characters a query can have and still match by words or by
/// letters in order (`max_fuzzy_chars`, `:37-40`). A longer query matches only
/// as typed. Trimming and the literal comparison still inspect the input.
const MAX_FUZZY_CHARS: usize = 64;

/// What a field is (`Field.Kind`, `:46-52`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Short text people type from memory: ids, names, commands, titles.
    Name,
    /// Prose and paths: descriptions, previews, workspaces. Matched only as
    /// typed, never by letters in order (R5).
    // M2-2's menus (descriptions, previews, paths) construct it outside tests.
    #[cfg_attr(not(test), allow(dead_code))]
    Text,
}

/// One searchable piece of an item (`Field`, `:42-53`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Field<'a> {
    text: &'a [u8],
    kind: Kind,
}

impl<'a> Field<'a> {
    /// A [`Kind::Name`] field.
    pub(crate) fn name<T: AsRef<[u8]> + ?Sized>(text: &'a T) -> Self {
        Field {
            text: text.as_ref(),
            kind: Kind::Name,
        }
    }

    /// A [`Kind::Text`] field.
    // M2-2's menus (descriptions, previews, paths) are the callers outside
    // tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn text<T: AsRef<[u8]> + ?Sized>(text: &'a T) -> Self {
        Field {
            text: text.as_ref(),
            kind: Kind::Text,
        }
    }
}

/// How an item matched (`Match`, `:55-59`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Match {
    pub(crate) tier: Tier,
    /// The index into the fields passed to [`of`] (R3, R7).
    pub(crate) field: usize,
}

const WHITESPACE: &[u8] = b" \t\r\n";

/// Matches `query` against one item's `fields` (`match`, `:63-79`). `None`
/// when it does not match. An empty query matches every item as `exact` on
/// field 0 (R2), and a query of only punctuation matches only where a field
/// holds it as typed (R6). `fields` must not be empty.
pub(crate) fn of<Q: AsRef<[u8]> + ?Sized>(query: &Q, fields: &[Field<'_>]) -> Option<Match> {
    debug_assert!(!fields.is_empty(), "an item has a field to match");
    let text = trim(query.as_ref());
    if text.is_empty() {
        return Some(Match {
            tier: Tier::Exact,
            field: 0,
        });
    }

    let mut sets = [CharSet::ALL; CACHED_FIELD_SETS];
    for (field, set) in fields.iter().zip(sets.iter_mut()) {
        *set = CharSet::of(field.text);
    }

    if let Some(found) = whole_query_match(text, fields, &sets) {
        return Some(found);
    }
    if over_fuzzy_limit(text) {
        return None;
    }
    words_match(text, fields, &sets)
}

/// `std.mem.trim(u8, query, " \t\r\n")`.
fn trim(query: &[u8]) -> &[u8] {
    let start = query
        .iter()
        .position(|byte| !WHITESPACE.contains(byte))
        .unwrap_or(query.len());
    let end = query
        .iter()
        .rposition(|byte| !WHITESPACE.contains(byte))
        .map_or(start, |last| last + 1);
    &query[start..end]
}

/// Whether `text` has more than [`MAX_FUZZY_CHARS`] characters (R8, R12;
/// `overFuzzyLimit`, `:81-92`). It stops counting one character past the
/// limit. This bounds the count, not the literal search.
fn over_fuzzy_limit(text: &[u8]) -> bool {
    if text.len() <= MAX_FUZZY_CHARS {
        return false;
    }
    let mut count = 0;
    let mut index = 0;
    while index < text.len() {
        count += 1;
        if count > MAX_FUZZY_CHARS {
            return true;
        }
        index += char_len(text, index);
    }
    false
}

/// R3: the best tier any field gives the whole query, the lowest index on
/// ties (`wholeQueryMatch`, `:94-110`). A field shorter than the query cannot
/// hold it. Compute the query mask only if a field is long enough.
/// Repeated substrings can still require a comparison at many positions.
fn whole_query_match(
    text: &[u8],
    fields: &[Field<'_>],
    sets: &[CharSet; CACHED_FIELD_SETS],
) -> Option<Match> {
    let mut query: Option<(CharSet, bool)> = None;
    let mut best: Option<Match> = None;
    for (index, field) in fields.iter().enumerate() {
        if field.text.len() < text.len() {
            continue;
        }
        let (needed, ascii) = *query.get_or_insert_with(|| (CharSet::of(text), text.is_ascii()));
        if !field_set(sets, index).covers(needed) {
            continue;
        }
        let Some(tier) = whole_query_tier(*field, text, ascii) else {
            continue;
        };
        if best.is_none_or(|found| tier > found.tier) {
            best = Some(Match { tier, field: index });
        }
        if tier == Tier::Exact {
            break;
        }
    }
    best
}

/// `wholeQueryTier`, `:112-118`.
fn whole_query_tier(field: Field<'_>, text: &[u8], ascii: bool) -> Option<Tier> {
    if field.kind == Kind::Name {
        if let Some(end) = match_at(field.text, 0, text) {
            return Some(if end == field.text.len() {
                Tier::Exact
            } else {
                Tier::Prefix
            });
        }
    }
    contains(field.text, text, ascii).then_some(Tier::Substring)
}

/// R4 to R7: every word must match some field. The item takes its worst
/// word's tier and the lowest field that gave a word its best match
/// (`wordsMatch`, `:120-137`).
fn words_match(
    text: &[u8],
    fields: &[Field<'_>],
    sets: &[CharSet; CACHED_FIELD_SETS],
) -> Option<Match> {
    let mut tier = Tier::Words;
    let mut field = usize::MAX;
    let mut saw_word = false;
    for word in text
        .split(|byte| WHITESPACE.contains(byte))
        .filter(|word| !word.is_empty())
    {
        if skip_separators(word, 0) == word.len() {
            continue;
        }
        saw_word = true;
        let found = best_word_match(word, word.len() == text.len(), fields, sets)?;
        if found.tier == Tier::Fuzzy {
            tier = Tier::Fuzzy;
        }
        field = field.min(found.field);
    }
    // R6: only punctuation, and no field holds it as typed.
    saw_word.then_some(Match { tier, field })
}

/// The lowest field that gives `word` its best tier (`bestWordMatch`,
/// `:139-159`): `words` from any field beats `fuzzy` from a name, so the
/// fuzzy scan runs only when no field has the word as typed. When the word is
/// the whole query, the whole-query pass already found it in no text field.
fn best_word_match(
    word: &[u8],
    is_whole_query: bool,
    fields: &[Field<'_>],
    sets: &[CharSet; CACHED_FIELD_SETS],
) -> Option<Match> {
    let needed = CharSet::of_word_chars(word);
    let ascii = word.is_ascii();
    for (index, field) in fields.iter().enumerate() {
        if !field_set(sets, index).covers(needed) {
            continue;
        }
        let found = match field.kind {
            Kind::Name => contains_run(field.text, word, ascii),
            Kind::Text => !is_whole_query && contains(field.text, word, ascii),
        };
        if found {
            return Some(Match {
                tier: Tier::Words,
                field: index,
            });
        }
    }
    fields.iter().enumerate().find_map(|(index, field)| {
        (field.kind == Kind::Name
            && field_set(sets, index).covers(needed)
            && contains_word_start_subsequence(field.text, word))
        .then_some(Match {
            tier: Tier::Fuzzy,
            field: index,
        })
    })
}

// Characters (R8; `:161-164`). An ASCII byte is one character: letters and
// digits are word characters and letters fold case; every other ASCII byte
// separates words. A valid UTF-8 sequence, or one byte that does not start
// one, is one word character compared exactly.

/// The bytes of the character at `index` (`charLen`, `:166-169`, through
/// `display_width.decodeNextRune`, `display_width.zig:443-453@1da8221ca`):
/// 1 for an ASCII byte and for a byte that starts no valid sequence -- a
/// stray continuation byte, `0xf8` and up, a sequence the text cuts off, an
/// overlong form, a surrogate, or one past U+10FFFF.
fn char_len(text: &[u8], index: usize) -> usize {
    let lead = text[index];
    let len = match lead {
        0x00..=0x7f => return 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => return 1,
    };
    match text.get(index..index + len) {
        Some(sequence) if std::str::from_utf8(sequence).is_ok() => len,
        _ => 1,
    }
}

/// `isWordChar`, `:171-174`.
fn is_word_char(text: &[u8], index: usize) -> bool {
    let byte = text[index];
    byte >= 0x80 || byte.is_ascii_alphanumeric()
}

/// `sameChar`, `:183-187`: ASCII letters fold, anything else is compared
/// byte for byte.
fn same_char(
    a: &[u8],
    a_index: usize,
    a_len: usize,
    b: &[u8],
    b_index: usize,
    b_len: usize,
) -> bool {
    if a_len != b_len {
        return false;
    }
    if a_len == 1 {
        return a[a_index].eq_ignore_ascii_case(&b[b_index]);
    }
    a[a_index..a_index + a_len] == b[b_index..b_index + b_len]
}

/// The first word character at or after `index` (`skipSeparators`,
/// `:189-194`). Separators are single ASCII bytes, so this never lands inside
/// a sequence.
fn skip_separators(text: &[u8], index: usize) -> usize {
    let mut position = index;
    while position < text.len() && !is_word_char(text, position) {
        position += 1;
    }
    position
}

/// R9: a field word starts at the first character, after a separator, and
/// where digits meet non-digits, so `gpt-4o` has the words `gpt`, `4` and `o`
/// (`isWordStart`, `:196-203`). `previous` is where the character before
/// starts.
fn is_word_start(text: &[u8], previous: Option<usize>, index: usize) -> bool {
    if !is_word_char(text, index) {
        return false;
    }
    let Some(before) = previous else {
        return true;
    };
    if !is_word_char(text, before) {
        return true;
    }
    text[before].is_ascii_digit() != text[index].is_ascii_digit()
}

/// The end of `needle` matched character by character from `start`, or
/// `None` (`matchAt`, `:205-218`).
fn match_at(haystack: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    let mut h = start;
    let mut n = 0;
    while n < needle.len() {
        if h >= haystack.len() {
            return None;
        }
        let h_len = char_len(haystack, h);
        let n_len = char_len(needle, n);
        if !same_char(haystack, h, h_len, needle, n, n_len) {
            return None;
        }
        h += h_len;
        n += n_len;
    }
    Some(h)
}

/// Whether `haystack` holds `needle` starting on a character boundary
/// (`contains`, `:220-231`). An ASCII needle can only match ASCII bytes,
/// which are always boundaries, so it takes the byte search
/// (`ascii_case.containsIgnoreCase`, `ascii_case.zig:10-21@1da8221ca`).
fn contains(haystack: &[u8], needle: &[u8], needle_is_ascii: bool) -> bool {
    if needle_is_ascii {
        return needle.is_empty()
            || haystack
                .windows(needle.len())
                .any(|window| window.eq_ignore_ascii_case(needle));
    }
    if needle.len() > haystack.len() {
        return false;
    }
    let mut start = 0;
    while start < haystack.len() {
        if match_at(haystack, start, needle).is_some() {
            return true;
        }
        start += char_len(haystack, start);
    }
    false
}

/// R4 for names: `word`'s word characters appear consecutively among
/// `field`'s word characters, skipping separators on both sides
/// (`containsRun`, `:233-256`).
fn contains_run(field: &[u8], word: &[u8], word_is_ascii: bool) -> bool {
    let first = skip_separators(word, 0);
    let first_lower = word[first].to_ascii_lowercase();
    // A run needs at least the word's word-character bytes after its start.
    let needed = word
        .iter()
        .filter(|byte| **byte >= 0x80 || byte.is_ascii_alphanumeric())
        .count();
    if needed > field.len() {
        return false;
    }
    let last_start = field.len() - needed;

    let mut start = 0;
    while start <= last_start {
        // A run starts with the word's first character, whose first byte
        // must match.
        if field[start].to_ascii_lowercase() == first_lower {
            let found = if word_is_ascii {
                run_at_ascii(field, start, &word[first..])
            } else {
                run_at(field, start, word)
            };
            if found {
                return true;
            }
        }
        // An ASCII first character only matches an ASCII byte, which is
        // always a boundary, so the ASCII path steps by byte.
        start += if word_is_ascii {
            1
        } else {
            char_len(field, start)
        };
    }
    false
}

/// [`run_at`] for an ASCII word, byte by byte (`runAtAscii`, `:258-273`). A
/// byte from 0x80 up is a word character in the field that no ASCII word
/// character equals, so it ends the run exactly as the character comparison
/// would.
fn run_at_ascii(field: &[u8], start: usize, word: &[u8]) -> bool {
    let mut f = start;
    let mut w = 0;
    loop {
        while w < word.len() && !word[w].is_ascii_alphanumeric() {
            w += 1;
        }
        if w == word.len() {
            return true;
        }
        while f < field.len() && field[f] < 0x80 && !field[f].is_ascii_alphanumeric() {
            f += 1;
        }
        if f == field.len() {
            return false;
        }
        if !field[f].eq_ignore_ascii_case(&word[w]) {
            return false;
        }
        f += 1;
        w += 1;
    }
}

/// `runAt`, `:275-288`.
fn run_at(field: &[u8], start: usize, word: &[u8]) -> bool {
    let mut f = start;
    let mut w = skip_separators(word, 0);
    while w < word.len() {
        f = skip_separators(field, f);
        if f >= field.len() {
            return false;
        }
        let f_len = char_len(field, f);
        let w_len = char_len(word, w);
        if !same_char(field, f, f_len, word, w, w_len) {
            return false;
        }
        f += f_len;
        w = skip_separators(word, w + w_len);
    }
    true
}

/// R5: `word`'s word characters appear in order in `field`, the first at a
/// field word start (`containsWordStartSubsequence`, `:290-320`). Taking the
/// first such start and then each next character greedily finds a match
/// whenever one exists (L7).
fn contains_word_start_subsequence(field: &[u8], word: &[u8]) -> bool {
    let first = skip_separators(word, 0);
    let first_len = char_len(word, first);

    let mut f = 0;
    let mut previous = None;
    let mut anchored = false;
    while f < field.len() {
        let f_len = char_len(field, f);
        let starts =
            is_word_start(field, previous, f) && same_char(field, f, f_len, word, first, first_len);
        previous = Some(f);
        f += f_len;
        if starts {
            anchored = true;
            break;
        }
    }
    if !anchored {
        return false;
    }

    let mut w = skip_separators(word, first + first_len);
    while w < word.len() {
        let w_len = char_len(word, w);
        loop {
            if f >= field.len() {
                return false;
            }
            let f_len = char_len(field, f);
            let same = same_char(field, f, f_len, word, w, w_len);
            f += f_len;
            if same {
                break;
            }
        }
        w = skip_separators(word, w + w_len);
    }
    true
}

/// The bytes a text holds, for rejecting a field that cannot match before
/// scanning it (`CharSet`, `:322-366`). Each letter, in either case, and each
/// digit has its own bit; every byte from 0x80 up shares one, and the
/// remaining ASCII bytes share the rest. A field that lacks one of the
/// query's bits cannot hold the query's characters, so the filter never
/// rejects a real match.
#[derive(Debug, Clone, Copy)]
struct CharSet {
    bits: u64,
}

impl CharSet {
    const ALL: CharSet = CharSet { bits: u64::MAX };

    fn of(text: &[u8]) -> CharSet {
        CharSet {
            bits: text
                .iter()
                .fold(0, |bits, byte| bits | BYTE_BITS[usize::from(*byte)]),
        }
    }

    fn of_word_chars(word: &[u8]) -> CharSet {
        CharSet {
            bits: word
                .iter()
                .filter(|byte| **byte >= 0x80 || byte.is_ascii_alphanumeric())
                .fold(0, |bits, byte| bits | BYTE_BITS[usize::from(*byte)]),
        }
    }

    fn covers(self, needed: CharSet) -> bool {
        needed.bits & !self.bits == 0
    }
}

/// The matcher builds a set for every field on every keystroke. Map
/// bytes to masks at compile time so scanning long prose fields stays cheap
/// (`CharSet.byte_bits`, `fuzzy_match.zig:350-365@1da8221ca`).
const BYTE_BITS: [u64; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    while index < table.len() {
        table[index] = byte_bit(index as u8);
        index += 1;
    }
    table
};

const fn byte_bit(byte: u8) -> u64 {
    let position = if byte >= 0x80 {
        36
    } else if byte.is_ascii_alphabetic() {
        byte.to_ascii_lowercase() - b'a'
    } else if byte.is_ascii_digit() {
        26 + byte - b'0'
    } else {
        37 + byte % 27
    };
    1 << position
}

/// Fields past this many are scanned without the character filter
/// (`cached_field_sets`, `:368-373`).
const CACHED_FIELD_SETS: usize = 8;

fn field_set(sets: &[CharSet; CACHED_FIELD_SETS], index: usize) -> CharSet {
    sets.get(index).copied().unwrap_or(CharSet::ALL)
}

/// The match for the item at a base position of a listing, or `None` when it
/// does not match or does not belong in the listing (`Ranking`'s `Context`,
/// `:379-383`). It must give the same answer every time. A caller whose base
/// order is not its item order maps positions to items here.
pub(crate) trait Matches {
    fn match_at(&self, position: usize) -> Option<Match>;
}

impl<F: Fn(usize) -> Option<Match>> Matches for F {
    fn match_at(&self, position: usize) -> Option<Match> {
        self(position)
    }
}

/// The most fields a ranked listing orders by (R10; `ranked_field_limit`,
/// `:524-532`): a ranked match's `field` must be below it. A caller that
/// builds its fields in a fixed buffer sizes the buffer with this.
pub(crate) const RANKED_FIELD_LIMIT: usize = 8;
const RANK_BUCKETS: usize = (Tier::Exact as usize + 1) * RANKED_FIELD_LIMIT;
const _: () = assert!(RANK_BUCKETS <= 64);

/// Higher is listed first: the tier, then the lower field (`rankBucket`,
/// `:534-538`). A field at or past [`RANKED_FIELD_LIMIT`] is a caller's bug;
/// it ranks as the last field rather than wrapping.
fn rank_bucket(found: Match) -> usize {
    debug_assert!(
        found.field < RANKED_FIELD_LIMIT,
        "a ranked match's field is below RANKED_FIELD_LIMIT"
    );
    let field = found.field.min(RANKED_FIELD_LIMIT - 1);
    found.tier.rank() * RANKED_FIELD_LIMIT + (RANKED_FIELD_LIMIT - 1 - field)
}

/// A ranked listing (R10) over a caller's base positions `0..len`, computed
/// on demand without allocating (`Ranking`, `:375-466`). Matches list best
/// tier first, then lowest field, and otherwise in base order.
pub(crate) struct Ranking<C> {
    context: C,
    len: usize,
}

impl<C: Matches> Ranking<C> {
    pub(crate) fn new(context: C, len: usize) -> Self {
        Ranking { context, len }
    }

    /// How many items match (`count`, `:391-397`).
    // M2-2's ranked menus (the `/` popup, `/skills`) count with it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn count(&self) -> usize {
        (0..self.len)
            .filter(|position| self.context.match_at(*position).is_some())
            .count()
    }

    /// The base position listed at `rank`, or `None` past the end (`at`,
    /// `:399-420`).
    // M2-2's ranked menus read a row with it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn at(&self, rank: usize) -> Option<usize> {
        let mut counts = [0usize; RANK_BUCKETS];
        for position in 0..self.len {
            if let Some(found) = self.context.match_at(position) {
                counts[rank_bucket(found)] += 1;
            }
        }
        let mut remaining = rank;
        let mut target = None;
        for bucket in (0..RANK_BUCKETS).rev() {
            if remaining < counts[bucket] {
                target = Some(bucket);
                break;
            }
            remaining -= counts[bucket];
        }
        let target = target?;
        for position in 0..self.len {
            let Some(found) = self.context.match_at(position) else {
                continue;
            };
            if rank_bucket(found) != target {
                continue;
            }
            if remaining == 0 {
                return Some(position);
            }
            remaining -= 1;
        }
        None
    }

    /// The rank of the item at base `position`, or `None` when it does not
    /// match: the inverse of [`Self::at`] (`rankOf`, `:422-433`).
    // M2-2's ranked menus keep their mark with it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn rank_of(&self, position: usize) -> Option<usize> {
        let target = rank_bucket(self.context.match_at(position)?);
        let mut rank = 0;
        for other in 0..self.len {
            let Some(found) = self.context.match_at(other) else {
                continue;
            };
            let bucket = rank_bucket(found);
            if bucket > target || (bucket == target && other < position) {
                rank += 1;
            }
        }
        Some(rank)
    }

    /// Walks the listing in rank order, one pass per tier and field present,
    /// plus one to find which are (`iterator`, `:435-464`).
    pub(crate) fn iter(&self) -> RankingIter<'_, C> {
        let mut present = 0u64;
        for position in 0..self.len {
            if let Some(found) = self.context.match_at(position) {
                present |= 1 << rank_bucket(found);
            }
        }
        RankingIter {
            ranking: self,
            present,
            position: 0,
        }
    }
}

/// [`Ranking::iter`]'s walk (`Ranking.Iterator`, `:445-464`).
pub(crate) struct RankingIter<'r, C> {
    ranking: &'r Ranking<C>,
    present: u64,
    position: usize,
}

impl<C: Matches> Iterator for RankingIter<'_, C> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        while self.present != 0 {
            let bucket = 63 - self.present.leading_zeros() as usize;
            while self.position < self.ranking.len {
                let position = self.position;
                self.position += 1;
                let Some(found) = self.ranking.context.match_at(position) else {
                    continue;
                };
                if rank_bucket(found) == bucket {
                    return Some(position);
                }
            }
            self.present &= !(1 << bucket);
            self.position = 0;
        }
        None
    }
}

/// A filtered listing (R11) over a caller's base positions, in base order:
/// the items that match as typed, `substring` or better, when any does, and
/// otherwise every item that matches (`Filter`, `:468-512`). A list without a
/// ranking cannot push near-misses below exact hits, so it shows them only
/// when nothing matches as typed.
// M2-2 and M2-4's filtered menus (`/resume`, `/mcp`, `/help`, `/settings`,
// `/effort`, `/usage`) are the callers outside tests.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct Filter<C> {
    context: C,
    len: usize,
    /// The worst tier the listing keeps.
    floor: Tier,
}

#[cfg_attr(not(test), allow(dead_code))]
impl<C: Matches> Filter<C> {
    /// `init`, `:482-488`.
    pub(crate) fn new(context: C, len: usize) -> Self {
        let as_typed = (0..len).any(|position| {
            context
                .match_at(position)
                .is_some_and(|found| found.tier.is_as_typed())
        });
        let floor = if as_typed {
            Tier::Substring
        } else {
            Tier::Fuzzy
        };
        Filter {
            context,
            len,
            floor,
        }
    }

    /// The worst tier the listing keeps.
    pub(crate) fn floor(&self) -> Tier {
        self.floor
    }

    /// Whether the item at base `position` is listed (`keeps`, `:490-493`).
    pub(crate) fn keeps(&self, position: usize) -> bool {
        self.context
            .match_at(position)
            .is_some_and(|found| found.tier >= self.floor)
    }

    /// How many items are listed (`count`, `:495-499`).
    pub(crate) fn count(&self) -> usize {
        (0..self.len)
            .filter(|position| self.keeps(*position))
            .count()
    }

    /// The base position listed at `index`, or `None` past the end (`at`,
    /// `:501-510`).
    pub(crate) fn at(&self, index: usize) -> Option<usize> {
        (0..self.len)
            .filter(|position| self.keeps(*position))
            .nth(index)
    }
}

/// One name field per label, for pickers that list plain labels
/// (`LabelMatches`, `:514-522`): `/effort`'s levels, a runtime argument list.
// M2-4's `/effort` filter is the caller outside tests.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct LabelMatches<'a, L> {
    labels: &'a [L],
    query: &'a [u8],
}

#[cfg_attr(not(test), allow(dead_code))]
impl<'a, L: AsRef<[u8]>> LabelMatches<'a, L> {
    pub(crate) fn new<Q: AsRef<[u8]> + ?Sized>(labels: &'a [L], query: &'a Q) -> Self {
        LabelMatches {
            labels,
            query: query.as_ref(),
        }
    }
}

impl<L: AsRef<[u8]>> Matches for LabelMatches<'_, L> {
    fn match_at(&self, position: usize) -> Option<Match> {
        of(self.query, &[Field::name(self.labels[position].as_ref())])
    }
}

#[cfg(test)]
mod tests;
