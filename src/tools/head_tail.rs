//! What is kept of text longer than its bound: its start and its end.
//!
//! A build prints its errors and its summary last, so a bound that keeps only
//! the first bytes keeps the part nobody asked for. fx v0.0.21 keeps both ends
//! of a command's streams (`StreamPreview`, `vercel-labs/fx@v0.0.21
//! src/core/execution/command_runner.zig:1416-1480`) and of a tool's result
//! (`planHeadTailSplit`, `src/core/tooling/tool_result_limits.zig:55-76`):
//! half the bound each, the odd byte the start's.
//!
//! One collector does it for a command's stdout and stderr, a server's answer
//! and any other result past the registry's bound, and one cut is made for all
//! of them, so the log, the model and the screen are given the same text.
//!
//! **No cut falls inside a secret.** The model is told what a tool returned as
//! it is, and the screen and the trace report mask it after the cut -- by how
//! a secret starts: the name before it, its issuer's prefix, a key block's
//! first line. Half of one is a run of letters no masker finds again, so the
//! screen's own scan ([`sanitize::ready`]) places both cuts, and a secret one
//! would split is left out whole and counted with the rest.

use std::collections::VecDeque;

use crate::tui::sanitize;

/// How far from a cut a secret it would split is looked for: the longest one
/// there is, with the name before it. A bearer token has to fit a request's
/// header, which servers hold to 8 KiB, and a key block is shorter.
const SECRET_REACH: usize = 8 * 1024;

/// Text as it arrives, at most `limit` bytes of it held however much comes.
pub(crate) struct HeadTail {
    limit: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: usize,
}

/// The two ends of a text, and how much was between them.
pub(crate) struct Kept {
    /// All of it when nothing was left out.
    pub(crate) head: String,
    pub(crate) tail: String,
    /// The bytes in neither, counted as they came.
    pub(crate) omitted: usize,
    total: usize,
}

impl HeadTail {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            head: Vec::new(),
            tail: VecDeque::new(),
            total: 0,
        }
    }

    pub(crate) fn of(text: &[u8], limit: usize) -> Self {
        let mut held = Self::new(limit);
        held.push(text);
        held
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len());
        let tail_limit = self.limit / 2;
        let head_limit = self.limit - tail_limit;
        if self.head.capacity() == 0 {
            self.head.reserve_exact(head_limit);
        }
        let room = head_limit - self.head.len();
        let (first, rest) = bytes.split_at(room.min(bytes.len()));
        self.head.extend_from_slice(first);
        if rest.is_empty() {
            return;
        }
        if self.tail.capacity() == 0 {
            self.tail.reserve_exact(tail_limit);
        }
        let rest = &rest[rest.len().saturating_sub(tail_limit)..];
        let over = (self.tail.len() + rest.len()).saturating_sub(tail_limit);
        self.tail.drain(..over);
        self.tail.extend(rest);
    }

    /// What has come since the last look, taken out, and how many bytes at its
    /// end are left for the next one.
    ///
    /// A look is one more cut, and it falls wherever the writer happens to be:
    /// in the middle of a token as likely as after one. So it is placed by the
    /// same scan as the other two ([`head_end`]), and what it would split stays
    /// here and is the start of the next look.
    pub(crate) fn so_far(&mut self) -> (Self, usize) {
        let mut taken = std::mem::replace(self, Self::new(self.limit));
        let last = if taken.total <= taken.limit {
            // Nothing has been left out, so the two ends are one text.
            let mut whole = std::mem::take(&mut taken.head);
            whole.extend_from_slice(taken.tail.make_contiguous());
            let end = look_end(&whole);
            taken = Self::of(&whole[..end], taken.limit);
            whole.split_off(end)
        } else {
            let last = taken.tail.make_contiguous();
            let end = look_end(last);
            let last = last[end..].to_vec();
            taken.tail.truncate(end);
            taken.total -= last.len();
            // The two ends are read as halves of the bound.
            if !last.is_empty() {
                taken.limit = 2 * end;
            }
            last
        };
        self.push(&last);
        (taken, last.len())
    }

    /// `render` of the most of it that `max` bytes hold.
    ///
    /// What a text becomes on its way to the model -- escaped, framed, put in
    /// JSON -- can be several times its size, so the bound is on what `render`
    /// returns and not on what it is given.
    pub(crate) fn fitted(mut self, max: usize, render: impl Fn(&Kept) -> String) -> String {
        let mut bytes = self.head;
        bytes.extend_from_slice(self.tail.make_contiguous());
        let within = |limit: usize| render(&cut(&bytes, self.total, limit));
        let whole = within(self.limit);
        if whole.len() <= max {
            return whole;
        }
        let (mut fits, mut over) = (0, self.limit);
        let mut best = within(fits);
        while over - fits > 1 {
            let limit = fits + (over - fits) / 2;
            let text = within(limit);
            if text.len() <= max {
                (fits, best) = (limit, text);
            } else {
                over = limit;
            }
        }
        best
    }
}

/// The ends of a text of `total` bytes whose first and last ones `bytes`
/// holds, `limit` bytes of it at most.
fn cut(bytes: &[u8], total: usize, limit: usize) -> Kept {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    if total <= limit {
        return Kept {
            head: text(bytes),
            tail: String::new(),
            omitted: 0,
            total,
        };
    }
    let head = &bytes[..limit - limit / 2];
    let head = &head[..head_end(head)];
    let tail = &bytes[bytes.len() - limit / 2..];
    let tail = &tail[tail_start(tail)..];
    Kept {
        head: text(head),
        tail: text(tail),
        omitted: total - head.len() - tail.len(),
        total,
    }
}

/// Where the start ends: at its last byte, or before the secret, the escape
/// sequence or the character that byte is inside.
fn head_end(head: &[u8]) -> usize {
    let from = head.len().saturating_sub(SECRET_REACH);
    let mut end = from + sanitize::ready(&scanned(&head[from..]));
    // Again after each: what ends one sequence is the start of another.
    while let Some(open) = open_escape(&head[from..end]) {
        end = from + open;
    }
    let lead = (1..=end.min(3)).find(|back| head[end - back] & 0xc0 != 0x80);
    match lead {
        Some(back) if head[end - back].leading_ones() as usize > back => end - back,
        _ => end,
    }
}

/// Where a look ends: where a start does, or before its last line when that
/// line is not over and its words can make a secret of what comes next, which
/// the next look would show without them.
fn look_end(text: &[u8]) -> usize {
    let end = head_end(text);
    let from = end.saturating_sub(SECRET_REACH);
    let line = crate::trace::names_a_secret_to_come(scanned(&text[from..end]).as_bytes());
    line.map_or(end, |line| from + line)
}

/// Where the end starts: at the first line of it that no secret reaches into.
///
/// What came before it is gone, so its first bytes may be the middle of
/// anything. They are read and not kept: a secret they were inside is over by
/// the time they are, and one that starts among them is seen from its start.
/// Text with no line to start at starts at the first place that will do.
fn tail_start(tail: &[u8]) -> usize {
    let before = SECRET_REACH.min(tail.len() / 4);
    let text = scanned(tail);
    let bytes = text.as_bytes();
    let clear = |end: usize| Some(sanitize::ready(&text[..end])).filter(|&at| at >= before);
    let mut lines = (before.max(1)..2 * before).filter(|&at| match bytes[at - 1] {
        b'\n' => true,
        b'\r' => bytes[at] != b'\n',
        _ => false,
    });
    let start = lines
        .clone()
        .take(128)
        .find(|&at| clear(at) == Some(at))
        .or_else(|| (before..=2 * before).step_by(256).find_map(clear))
        // Nothing this long is a secret: a quote or a key block nobody closed.
        .or_else(|| lines.next())
        .unwrap_or(2 * before);
    // Nor before a secret that what is left out names.
    let start = sanitize::past_fields(&text, start);
    // Not inside a character, or a colour whose letter would then stand
    // against the word after it.
    let inside = |at: &usize| {
        tail[*at] & 0xc0 == 0x80 || (bytes[*at] == b' ' && !matches!(tail[*at], b' ' | 0x1b))
    };
    start + (start..tail.len()).take(64).take_while(inside).count()
}

/// `bytes` as the masker reads them once a screen has taken the colours out,
/// each byte in its own place: a colour's are blanks, and those of a wider
/// character, or of none, a mark no name or token has in it.
fn scanned(bytes: &[u8]) -> String {
    let mut colour = false;
    let blanked = bytes.iter().enumerate().map(|(at, &byte)| {
        colour |= byte == 0x1b && bytes.get(at + 1) == Some(&b'[');
        let read = match byte {
            _ if colour => ' ',
            byte if byte.is_ascii() => char::from(byte),
            _ => '~',
        };
        colour &= byte == b'[' || !(0x40..=0x7e).contains(&byte);
        read
    });
    blanked.collect()
}

/// Where the escape sequence `text` ends inside starts. The screen reads one
/// to its end, and one with no end would take the rest of the text with it.
fn open_escape(text: &[u8]) -> Option<usize> {
    let start = text.iter().rposition(|&byte| byte == 0x1b)?;
    let rest = &text[start + 1..];
    let ended = match rest.first() {
        Some(b'[') => rest[1..].iter().any(|byte| (0x40..=0x7e).contains(byte)),
        Some(b']') => rest.contains(&0x07),
        first => first.is_some(),
    };
    (!ended).then_some(start)
}

impl Kept {
    /// The two ends with the words fx v0.0.21 puts between them in a tool's
    /// result (`head_tail_cut_marker_format`,
    /// `src/core/shared/tool_result_cut_marker.zig:16`).
    pub(crate) fn marked(&self, tool: &str, cap: usize) -> String {
        if self.omitted == 0 {
            return self.head.clone();
        }
        format!(
            "{}\n... [tool result truncated for {tool}: omitted {} bytes; original {} bytes; cap is {cap} bytes]\n{}",
            self.head, self.omitted, self.total, self.tail
        )
    }
}

/// `text` when `cap` bytes hold it, and its two ends in `cap` bytes, marked,
/// when they do not.
pub(crate) fn held(tool: &str, text: &str, cap: usize) -> String {
    HeadTail::of(text.as_bytes(), cap).fitted(cap, |kept| kept.marked(tool, cap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::mask_secrets;
    use crate::tui::sanitize;

    const LIMIT: usize = 64 * 1024;

    fn stream(text: &[u8], limit: usize) -> Kept {
        let HeadTail {
            mut head,
            mut tail,
            total,
            ..
        } = HeadTail::of(text, limit);
        head.extend_from_slice(tail.make_contiguous());
        cut(&head, total, limit)
    }

    #[test]
    fn text_within_the_bound_is_whole_and_past_it_both_ends_are_counted_exactly() {
        for length in [0, 1, LIMIT - 1, LIMIT] {
            let text = "a b\n".repeat(LIMIT)[..length].to_string();
            let kept = stream(text.as_bytes(), LIMIT);
            assert_eq!((kept.head, kept.omitted), (text, 0));
            assert_eq!(kept.tail, "");
        }
        let text: String = (1..=40_000).map(|line| format!("line {line}\n")).collect();
        for limit in [101, 4096, LIMIT - 1, LIMIT] {
            // Whatever the pieces it came in were.
            for piece in [1, 97, 8192, text.len()] {
                let mut held = HeadTail::new(limit);
                text.as_bytes()
                    .chunks(piece)
                    .for_each(|part| held.push(part));
                let mut bytes = held.head;
                bytes.extend_from_slice(held.tail.make_contiguous());
                let kept = cut(&bytes, held.total, limit);
                assert!(text.starts_with(&kept.head), "{limit}/{piece}");
                assert!(text.ends_with(&kept.tail), "{limit}/{piece}");
                assert!(kept.tail.ends_with("line 40000\n"), "{limit}/{piece}");
                assert_eq!(
                    kept.head.len() + kept.omitted + kept.tail.len(),
                    text.len(),
                    "{limit}/{piece}"
                );
                assert!(kept.head.len() + kept.tail.len() <= limit);
            }
        }
    }

    #[test]
    fn a_stream_without_end_is_held_in_the_bound() {
        let mut held = HeadTail::new(LIMIT);
        for piece in 0..4096_u32 {
            held.push(&[piece as u8; 4099]);
            let room = held.head.capacity() + held.tail.capacity();
            assert!(room <= LIMIT, "{room} bytes for a bound of {LIMIT}");
        }
        assert_eq!(held.total, 4096 * 4099);
        // And one that is being thrown away holds nothing at all.
        let mut held = HeadTail::new(0);
        held.push(b"x");
        assert_eq!((held.total, held.head.len() + held.tail.len()), (1, 0));
    }

    #[test]
    fn neither_cut_falls_inside_a_character() {
        for wide in ["\u{e9}", "\u{d55c}", "\u{1f600}"] {
            for shift in 0..4 {
                let text = format!("{}{}", "x".repeat(shift), wide.repeat(4000));
                for limit in 1000..1008 {
                    let kept = stream(text.as_bytes(), limit);
                    assert!(text.starts_with(&kept.head), "{wide} {shift} {limit}");
                    assert!(text.ends_with(&kept.tail), "{wide} {shift} {limit}");
                    assert_eq!(kept.head.len() + kept.omitted + kept.tail.len(), text.len());
                }
            }
        }
    }

    #[test]
    fn what_a_text_is_rendered_as_is_what_the_bound_holds() {
        let text: String = (1..=9000).map(|line| format!("<line> {line}\n")).collect();
        let escaped = |kept: &Kept| {
            format!("{}|{}|{}", kept.head, kept.omitted, kept.tail)
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let cap = 40_000;
        let out = HeadTail::of(text.as_bytes(), LIMIT).fitted(cap, escaped);
        assert!(out.len() <= cap && out.len() > cap / 2, "{}", out.len());
        assert!(out.starts_with("&lt;line&gt; 1\n"));
        assert!(out.ends_with("&lt;line&gt; 9000\n"));
    }

    #[test]
    fn a_result_over_its_cap_is_its_two_ends_and_fxs_marker_within_the_cap() {
        let text: String = (1..=900).map(|line| format!("line {line}\n")).collect();
        assert_eq!(held("t", &text, text.len()), text);
        let out = held("list_files", &text, 2000);
        assert!(out.len() <= 2000 && out.len() > 1500, "{}", out.len());
        let (head, rest) = out
            .split_once("\n... [tool result truncated for list_files: omitted ")
            .expect("the marker");
        let (omitted, tail) = rest
            .split_once(&format!(
                " bytes; original {} bytes; cap is 2000 bytes]\n",
                text.len()
            ))
            .expect("the marker's end");
        assert!(text.starts_with(head) && text.ends_with(tail));
        assert!(tail.ends_with("line 900\n"));
        assert_eq!(
            head.len() + omitted.parse::<usize>().unwrap() + tail.len(),
            text.len()
        );
    }

    /// Secrets of every shape a masker knows, each by what a cut must not
    /// show a piece of, and whether the trace report's masker knows it too.
    fn secrets() -> Vec<(String, Vec<String>, bool)> {
        let body = |seed: u32, length: usize| -> String {
            let mut state = seed;
            (0..length)
                .map(|_| {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    char::from(
                        b"abcdefghjkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789"
                            [(state >> 16) as usize % 55],
                    )
                })
                .collect()
        };
        let one = |lead: &str, secret: String, end: &str, known: bool| {
            (format!("{lead}{secret}{end}"), vec![secret], known)
        };
        let lines: Vec<String> = (0..12).map(|line| body(100 + line, 64)).collect();
        vec![
            one("DEPLOY_TOKEN=", body(1, 40), "", true),
            one(
                "PASSWORD=\"",
                "correct horse battery staple tomato".into(),
                "\"",
                true,
            ),
            one("", format!("sk-{}", body(2, 48)), "", true),
            one("", format!("ghp_{}", body(3, 36)), "", true),
            one(
                "",
                format!("eyJ{}.eyJ{}.{}", body(4, 40), body(5, 300), body(6, 43)),
                "",
                true,
            ),
            (
                format!(
                    "-----BEGIN {0}-----\n{1}\n-----END {0}-----",
                    "PRIVATE KEY",
                    lines.join("\n")
                ),
                lines,
                true,
            ),
            one("https://deploy:", body(7, 32), "@example.com/x", true),
            one("{\"password\": \"", body(8, 40), "\"}", true),
            one("psql --password ", body(11, 40), " -h db", true),
            one("mysql -u root -p", body(12, 40), " app", true),
            one("\nmachine h login a password ", body(13, 40), "", true),
            one("Cookie: sid=", body(14, 40), "; b=2", true),
            one("", format!("vck_{}", body(15, 48)), "", true),
            one("Authorization: Bearer ", body(9, 64), "", false),
            one(
                "\u{1b}[31m",
                format!("ghp_{}", body(10, 36)),
                "\u{1b}[0m",
                false,
            ),
        ]
    }

    /// Eight characters in a row of `secret` that `shown` holds.
    fn piece<'s>(shown: &str, secret: &'s str) -> Option<&'s str> {
        (0..=secret.len() - 8)
            .map(|at| &secret[at..at + 8])
            .find(|piece| shown.contains(piece))
    }

    #[test]
    fn no_half_of_a_secret_is_left_on_either_side_of_a_cut() {
        // The maskers know a secret by how it starts: the name before it, its
        // issuer's prefix, a key block's first line. Half of one is a run of
        // letters, and no masker finds it again.
        let as_shown = |text: &str| text.replace("\u{1b}[31m", "").replace("\u{1b}[0m", "");
        for (written, bodies, in_reports) in secrets() {
            // The product's bound scaled down: its reach is an eighth of the
            // bound here too, and longer than the secret.
            let limit = (written.len() * 9).next_power_of_two();
            let step = written.len() / 40 + 2;
            for filler in ["line of a log\n", "words on one line, "] {
                let filled = |bytes: usize| filler.repeat(bytes / filler.len() + 1);
                let leaks = |text: &str, reported: bool| {
                    let screen = sanitize::mask(&as_shown(text)).into_owned();
                    let report = mask_secrets(text).into_owned();
                    bodies.iter().any(|body| {
                        piece(&screen, body).is_some()
                            || (reported && piece(&report, body).is_some())
                    })
                };
                let whole = format!("{} {written} {}", filled(64), filled(64));
                assert!(!leaks(&whole, in_reports), "masked whole: {written:?}");
                // Across the start's cut, then across where the end is first
                // held and where it is first shown, by what follows it.
                let across =
                    |cut: usize| (cut.saturating_sub(written.len() + 32)..cut + 32).step_by(step);
                let before = across(limit / 2).map(|at| {
                    let text = &filled(at)[..at];
                    format!("{text} {written} {}", filled(3 * limit))
                });
                let ends = across(limit / 2).chain(across(limit / 2 - limit / 8));
                let after = ends.map(|left| {
                    let text = filled(left);
                    let text = &text[text.len() - left..];
                    format!("{} {written} {text}", filled(3 * limit))
                });
                let places = before.chain(after);
                for text in places {
                    let kept = stream(text.as_bytes(), limit);
                    assert!(kept.omitted > 0);
                    let out = format!(
                        "{}\n[... {} bytes truncated ...]\n{}",
                        kept.head, kept.omitted, kept.tail
                    );
                    if bodies.iter().all(|body| piece(&out, body).is_none()) {
                        continue;
                    }
                    assert!(
                        !leaks(&out, in_reports),
                        "half of {written:?} beside\n{:?}\n{:?}",
                        &kept.head[kept.head.len().saturating_sub(120)..],
                        &kept.tail[..120.min(kept.tail.len())],
                    );
                }
            }
        }
    }
    #[test]
    fn looks_in_turn_give_the_whole_text_once_and_split_nothing() {
        // Each look is a cut of its own, at a place the writer chose.
        let as_shown = |text: &str| text.replace("\u{1b}[31m", "").replace("\u{1b}[0m", "");
        for (written, bodies, _) in secrets() {
            let text = format!("some words\n{written}\nwords after\n");
            let step = written.len() / 60 + 1;
            for at in (0..text.len()).step_by(step) {
                let mut held = HeadTail::new(LIMIT);
                held.push(&text.as_bytes()[..at]);
                let (first, kept_back) = held.so_far();
                held.push(&text.as_bytes()[at..]);
                let first = first.fitted(LIMIT, |kept| kept.head.clone());
                let rest = held.fitted(LIMIT, |kept| kept.head.clone());
                assert_eq!(first.len() + kept_back, at);
                assert_eq!(format!("{first}{rest}"), text, "looked at {at}");
                for look in [&first, &rest] {
                    let screen = sanitize::mask(&as_shown(look)).into_owned();
                    for body in &bodies {
                        assert_eq!(piece(&screen, body), None, "looked at {at}: {look:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_look_at_more_than_the_bound_counts_every_byte_and_the_next_starts_after_it() {
        let limit = 4 * LIMIT;
        for wide in ["", "\u{d55c}"] {
            let mut held = HeadTail::new(limit);
            let line = "a line of a log\n";
            let text = format!("{}{wide}", line.repeat(limit / 8));
            let (now, later) = text.as_bytes().split_at(text.len() - wide.len() / 2);
            held.push(now);
            let (first, kept_back) = held.so_far();
            // The part of a character that had come by then.
            assert_eq!(kept_back, wide.len() - later.len());
            let kept = first.fitted(limit, |kept| {
                assert_eq!(
                    kept.head.len() + kept.omitted + kept.tail.len(),
                    now.len() - kept_back
                );
                assert!(text.starts_with(&kept.head));
                kept.tail.clone()
            });
            assert!(kept.ends_with(line), "{:?}", &kept[kept.len() - 40..]);
            held.push(later);
            held.push(b"next\n");
            let next = held.fitted(limit, |kept| kept.head.clone());
            assert_eq!(next, format!("{wide}next\n"));
        }
    }
}
