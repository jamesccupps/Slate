//! Find and replace over documents of any size. The text is searched in windows of a few MB (zero-copy when a
//! window sits in one in-memory piece), so even multi-GB files stream through at disk speed. Every query becomes
//! a byte regex (plain text is escaped). Plain text without Whole word is helped along, finding exactly what the
//! regex would (`Literal`): with Match case byte for byte (`memmem`); ignoring case, a query like
//! `"status":"refunded"` (the commonest search in a JSON file) by its rarest-looking part first.
//!
//! A window is searched together with an overlap after it, so a match that starts in it can finish there; one that
//! runs into the end of that is searched again in a bigger window. A match that ends even further on can't be told
//! from no match there (a regex like `"[^"]*"` over a long string), so what's exact (the same matches as one search
//! of the whole text) is:
//! - plain text, always: the overlap is longer than anything the query can match;
//! - a regex in a document up to 64 MiB: the whole text is one window (Find previous too, from its start);
//! - a regex in a bigger one: Count all and Replace all search 64 MiB at a time with 16 MiB after it, so they're
//!   exact while no match is longer than 16 MiB; Find next and previous 8 MB with 1 MiB after it (the first match
//!   comes quickly), exact while none is longer than 1 MiB. Find previous starts its window before the caret, where
//!   a match can be cut in two: the app takes the previous match from the count's list when it has it.
//!
//! A longer match where two windows meet is missed or cut short, and the matches after it can be wrong too: the
//! search goes on from inside it.

use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use memchr::memmem;
use regex::bytes::{Regex, RegexBuilder};

use super::buffer::Snapshot;
use super::document::Document;
use super::job::Ctx;
use super::source::IndexBuilder;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub match_case: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// Bytes before a window kept for look-behind (`^`, `\b`).
const CTX: u64 = 16;
/// Extra bytes after a window so matches that start inside it can finish (plain text: as long as the query). The
/// sizes are small in tests, so they cross many seams.
const OVERLAP: u64 = if cfg!(test) { 64 } else { 64 << 10 };
/// The window searched at a time, and the overlap for a regex, whose matches can be of any length (Find next and
/// previous; see the module docs).
const WINDOW: u64 = if cfg!(test) { 1000 } else { 8 << 20 };
const OVERLAP_REGEX: u64 = if cfg!(test) { 256 } else { 1 << 20 };
/// A regex searches documents up to this size in one window (exact).
const ONE_WINDOW: u64 = if cfg!(test) { 4096 } else { 64 << 20 };
/// The window and overlap of Count all and Replace all with a regex in bigger documents.
const BIG_WINDOW: u64 = if cfg!(test) { 2048 } else { 64 << 20 };
const BIG_OVERLAP: u64 = if cfg!(test) { 1500 } else { 16 << 20 };
/// Largest window tried when a match keeps running into the window's end.
const MAX_WINDOW: u64 = 256 << 20;

pub trait Haystack {
    fn hay_len(&self) -> u64;
    /// The bytes `[a, b)`, without copying when possible.
    fn hay<'a>(&'a self, a: u64, b: u64, scratch: &'a mut Vec<u8>) -> &'a [u8];
}

impl Haystack for Snapshot {
    fn hay_len(&self) -> u64 {
        self.len()
    }
    fn hay<'a>(&'a self, a: u64, b: u64, scratch: &'a mut Vec<u8>) -> &'a [u8] {
        self.slice(a, b, scratch)
    }
}

impl Haystack for Document {
    fn hay_len(&self) -> u64 {
        self.len()
    }
    fn hay<'a>(&'a self, a: u64, b: u64, scratch: &'a mut Vec<u8>) -> &'a [u8] {
        scratch.clear();
        self.read_into(a, b, scratch);
        scratch
    }
}

#[derive(Clone)]
pub struct Matcher {
    re: Regex,
    /// Plain text searched without the regex (it finds the same).
    lit: Option<Literal>,
    regex_mode: bool,
    /// Bytes after a window a match that starts in it may need (see `OVERLAP`).
    overlap: u64,
    /// Whether an Anchored literal's run goes first, once tried on a text (`anchor_for`): find next asks again at
    /// each press.
    anchor: std::sync::OnceLock<bool>,
}

/// A plain-text query searched more directly than through its regex, finding exactly what the regex would.
// (one in each `Matcher`, which tabs share, and cloned seldom: boxing the regex would buy nothing)
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
enum Literal {
    /// Match case: the bytes as they are.
    Exact(memmem::Finder<'static>),
    /// Ignoring case, an ASCII query whose longest run of letters and digits isn't where it starts
    /// (`"status":"refunded"`): its regex looks for it from its start, which can be far commoner than all of it
    /// (every record's `"status"`), and checks each place. Where that's slower (`anchor_pays`), that run is looked
    /// for instead (`run`, a regex of its own: as fast as plain text goes), then the whole query around each place it
    /// is (`span`: the most bytes a match can take, a letter of other case taking up to three times its bytes).
    Anchored { run: Regex, span: usize },
}

impl Literal {
    fn new(q: &Query) -> Option<Literal> {
        if q.regex || q.whole_word {
            return None;
        }
        if q.match_case {
            return Some(Literal::Exact(memmem::Finder::new(q.text.as_bytes()).into_owned()));
        }
        if !q.text.is_ascii() {
            return None;
        }
        let b = q.text.as_bytes();
        let (mut best, mut i) = ((0, 0), 0);
        while i < b.len() {
            let s = i;
            while i < b.len() && b[i].is_ascii_alphanumeric() {
                i += 1;
            }
            if i - s > best.1 - best.0 {
                best = (s, i);
            }
            i = i.max(s + 1);
        }
        // (where the query starts, or short: the regex does as well)
        if best.0 == 0 || best.1 - best.0 < 3 {
            return None;
        }
        let run = RegexBuilder::new(&regex::escape(&q.text[best.0..best.1])).case_insensitive(true).build().ok()?;
        Some(Literal::Anchored { run, span: 3 * b.len() })
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A regex's `\n` as a line break of either kind: `\r?\n` (so in a CRLF text Find `\n+`, Replace `\n` doesn't
/// leave stray `\r`s, as a replacement's `\n` is the text's own line break; in an LF text it finds what it did), and
/// `\r` too where a class leaves out `\n` (`[^\n]`). Escapes, and classes that take `\n` in, stay as they are.
fn line_breaks_either(p: &str) -> String {
    let c: Vec<char> = p.chars().collect();
    let mut out = String::with_capacity(p.len() + 8);
    // (inside a class: how deep, and whether the outermost one leaves its characters out)
    let (mut depth, mut negated) = (0usize, false);
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '\\' if i + 1 < c.len() => {
                match (c[i + 1], depth) {
                    ('n', 0) => out.push_str(r"(?:\r?\n)"),
                    ('n', _) if negated => out.push_str(r"\n\r"),
                    (x, _) => {
                        out.push('\\');
                        out.push(x);
                    }
                }
                i += 2;
                continue;
            }
            '[' => {
                out.push('[');
                i += 1;
                if depth == 0 {
                    negated = c.get(i) == Some(&'^');
                }
                depth += 1;
                // (`[^` and a `]` first are part of the class)
                if c.get(i) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                if c.get(i) == Some(&']') {
                    out.push(']');
                    i += 1;
                }
                continue;
            }
            ']' if depth > 0 => depth -= 1,
            _ => {}
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// The regex a query is: its text (escaped unless it's a regex), whole words when asked.
fn pattern(q: &Query) -> String {
    let mut pat = if q.regex { line_breaks_either(&q.text) } else { regex::escape(&q.text) };
    if q.whole_word {
        if q.regex {
            pat = format!(r"\b(?:{pat})\b");
        } else {
            let first = q.text.chars().next().is_some_and(is_word_char);
            let last = q.text.chars().last().is_some_and(is_word_char);
            pat = format!("{}{pat}{}", if first { r"\b" } else { "" }, if last { r"\b" } else { "" });
        }
    }
    pat
}

impl Matcher {
    /// What matches any of `queries` (each with its own options): one regex of them all (Show only matching lines
    /// with highlighted searches). One query: `new`.
    pub fn any(queries: &[Query]) -> Result<Matcher, String> {
        match queries {
            [] => Err("Nothing to find".into()),
            [q] => Matcher::new(q),
            _ => {
                let pat: Vec<String> = queries.iter().map(|q| format!("(?{}:{})", if q.match_case { "-i" } else { "i" }, pattern(q))).collect();
                Matcher::new(&Query { text: pat.join("|"), match_case: true, whole_word: false, regex: true })
            }
        }
    }

    pub fn new(q: &Query) -> Result<Matcher, String> {
        if q.text.is_empty() {
            return Err("Nothing to find".into());
        }
        let pat = pattern(q);
        let re = RegexBuilder::new(&pat)
            .case_insensitive(!q.match_case)
            .multi_line(true)
            .crlf(true)
            .size_limit(64 << 20)
            .dfa_size_limit(64 << 20)
            .build()
            .map_err(|e| match e {
                // (its last line, "error: unclosed group", as "Unclosed group")
                regex::Error::Syntax(s) => {
                    let last = s.lines().last().unwrap_or("").trim();
                    let mut c = last.strip_prefix("error:").unwrap_or(last).trim_start().chars();
                    match c.next() {
                        Some(f) => f.to_uppercase().chain(c).collect::<String>(),
                        None => "Invalid pattern".into(),
                    }
                }
                regex::Error::CompiledTooBig(_) => "Pattern is too big".into(),
                _ => "Invalid pattern".into(),
            })?;
        // (plain text: what the query can match, a letter of other case taking up to three times its bytes)
        let overlap = if q.regex { OVERLAP_REGEX } else { OVERLAP.max(4 * q.text.len() as u64 + CTX) };
        Ok(Matcher { re, lit: Literal::new(q), regex_mode: q.regex, overlap, anchor: std::sync::OnceLock::new() })
    }

    /// The first match in `hay` starting at `at` or after (the text before `at` counts for `\b` and `^`); `anchor`:
    /// an Anchored literal's run is looked for first (where `anchor_pays`).
    fn find_at(&self, hay: &[u8], at: usize, anchor: bool) -> Option<(usize, usize)> {
        match &self.lit {
            Some(Literal::Exact(f)) => f.find(&hay[at..]).map(|i| (at + i, at + i + f.needle().len())),
            Some(Literal::Anchored { run, span, .. }) if anchor => {
                // At each place the run is, the whole query in a window around it: the first match there that starts
                // no later than the run is the first match of all (one that starts later is found at its own run,
                // where it fits in the window whole; see the tests).
                let mut from = at;
                while let Some(r) = run.find_at(hay, from) {
                    let (ws, we) = (r.start().saturating_sub(*span).max(at), (r.start() + 2 * span).min(hay.len()));
                    if let Some(m) = self.re.find_at(&hay[..we], ws).filter(|m| m.start() <= r.start()) {
                        return Some((m.start(), m.end()));
                    }
                    from = r.start() + 1;
                }
                None
            }
            _ => self.re.find_at(hay, at).map(|m| (m.start(), m.end())),
        }
    }

    /// Whether looking for an Anchored literal's run first pays in a text like `sample`. How fast the regex alone
    /// goes depends on how common the query's start is and on how the regex looks for it (each letter in its cases),
    /// which only trying tells: both ways are timed on the sample's first 256 KiB (each a second time, set up), and
    /// the run first is taken only when it's clearly faster. In a shop's orders, `"status":"refunded"` goes 3 to 14
    /// times faster that way, but "Wool socks" 20% slower (the run as common as the start: each place searched twice).
    fn anchor_pays(&self, sample: &[u8]) -> bool {
        if !matches!(self.lit, Some(Literal::Anchored { .. })) || sample.len() < 64 << 10 {
            return false;
        }
        let sample = &sample[..sample.len().min(256 << 10)];
        // (in slices, so a way that's slower than `limit` is given up on after the first: a query whose run is as
        // common as the text, `,` and a thousand `0`s in a file of zeros, would take seconds over all of it)
        let time = |anchor: bool, limit: std::time::Duration| {
            let t = std::time::Instant::now();
            for slice in sample.chunks(8 << 10) {
                let mut at = 0;
                while let Some(m) = self.find_at(slice, at, anchor) {
                    at = m.1.max(m.0 + 1);
                }
                if t.elapsed() > limit {
                    return None;
                }
            }
            Some(t.elapsed())
        };
        let forever = std::time::Duration::MAX;
        let _ = time(false, forever);
        let Some(regex) = time(false, forever) else { return false };
        // the run first, set up, then timed: taken only when clearly faster
        let limit = regex * 3 / 4;
        time(true, limit).is_some() && time(true, limit).is_some_and(|run| run < limit)
    }

    /// `anchor_pays`, tried once (on the first text big enough to tell).
    fn anchor_for(&self, sample: &[u8]) -> bool {
        if !matches!(self.lit, Some(Literal::Anchored { .. })) || sample.len() < 64 << 10 {
            return false;
        }
        *self.anchor.get_or_init(|| self.anchor_pays(sample))
    }

    /// How long a text can be to search it on the UI thread: plain text is searched at several GB/s (32 MB in a few
    /// ms), but some regexes go at a few dozen MB/s (`\b\w{30,}\b` over text that isn't all ASCII), which would
    /// freeze the window for seconds.
    pub fn sync_limit(&self) -> u64 {
        if self.regex_mode { 256 << 10 } else { 32 << 20 }
    }

    /// The window and overlap to search a text of `len` bytes with (see the module docs); `all`: for every match
    /// (Count all, Replace all), not only the next one.
    fn sizes(&self, len: u64, all: bool) -> (u64, u64) {
        if !self.regex_mode {
            (WINDOW, self.overlap)
        } else if len <= ONE_WINDOW {
            (ONE_WINDOW, 0)
        } else if all {
            (BIG_WINDOW, BIG_OVERLAP)
        } else {
            (WINDOW, OVERLAP_REGEX)
        }
    }

    /// First match starting in `[from, to)`.
    pub fn find_fwd(&self, h: &dyn Haystack, from: u64, to: u64, ctx: Option<&Ctx>) -> Option<(u64, u64)> {
        let mut found = None;
        self.windows(h, from, to, ctx, self.sizes(h.hay_len(), false), &mut |_, _, hit| match hit {
            Hit::Match(s, e) => {
                found = Some((s, e));
                false
            }
            Hit::Done(_) => true,
        });
        found
    }

    /// Last match that starts at or after `from` and ends at or before `to`. The text after `to` still counts for
    /// whether something is a match (`\b`, `$`): the whole word "foo" isn't in "foobar", wherever the caret is.
    pub fn find_back(&self, h: &dyn Haystack, from: u64, to: u64, ctx: Option<&Ctx>) -> Option<(u64, u64)> {
        let len = h.hay_len();
        let to = to.min(len);
        if self.regex_mode && len <= ONE_WINDOW {
            // A regex's matches depend on where the one before ended: from the start, in one window (exact).
            let mut best = None;
            self.windows(h, 0, to, ctx, self.sizes(len, true), &mut |_, _, hit| {
                if let Hit::Match(s, e) = hit {
                    if s >= from && e <= to {
                        best = Some((s, e));
                    }
                }
                true
            });
            return best;
        }
        let mut win = 1u64 << 20;
        let mut end = to;
        let mut scratch = Vec::new();
        while end > from {
            if ctx.is_some_and(|c| c.cancelled()) {
                return None;
            }
            let start = end.saturating_sub(win).max(from);
            let hs = start.saturating_sub(CTX);
            let he = (end + self.overlap).min(len);
            let hay = h.hay(hs, he, &mut scratch);
            let anchor = self.anchor_for(hay);
            let mut best = None;
            let mut at = (start - hs) as usize;
            while at <= hay.len() {
                let Some(m) = self.find_at(hay, at, anchor) else { break };
                let ms = hs + m.0 as u64;
                if ms >= end {
                    break;
                }
                let me = hs + m.1 as u64;
                if me <= to && !inside_crlf(hay, m) {
                    best = Some((ms, me));
                }
                at = next_at(hay, m);
            }
            if best.is_some() {
                return best;
            }
            end = start;
            win = (win * 2).min(64 << 20);
        }
        None
    }

    /// Calls `f(hay, hay_start, match_start, match_end)` for every match starting in `[from, to)`, in order; stop by
    /// returning false. `hay` holds the match (for captures).
    pub fn each(
        &self,
        h: &dyn Haystack,
        from: u64,
        to: u64,
        ctx: Option<&Ctx>,
        window: u64,
        f: &mut dyn FnMut(&[u8], u64, u64, u64) -> bool,
    ) {
        self.windows(h, from, to, ctx, (window, self.overlap), &mut |hay, hs, hit| match hit {
            Hit::Match(s, e) => f(hay, hs, s, e),
            Hit::Done(_) => true,
        });
    }

    /// `each` with windows of `(window, overlap)` bytes, also telling `f` when a window is done: no match starts
    /// before `Hit::Done`'s offset that wasn't reported (so the text up to there can be taken from that window's
    /// `hay` while it's there).
    fn windows(
        &self,
        h: &dyn Haystack,
        from: u64,
        to: u64,
        ctx: Option<&Ctx>,
        (window, overlap): (u64, u64),
        f: &mut dyn FnMut(&[u8], u64, Hit) -> bool,
    ) {
        let len = h.hay_len();
        let to = to.min(len);
        let mut pos = from;
        let mut win = window;
        let mut scratch = Vec::new();
        let mut last_end: Option<u64> = None;
        while pos < to {
            if let Some(c) = ctx {
                if c.cancelled() {
                    return;
                }
                c.set(pos);
            }
            let hs = pos.saturating_sub(CTX);
            let he = (pos + win + overlap).min(len);
            let limit = if he == len { u64::MAX } else { pos + win };
            let hay = h.hay(hs, he, &mut scratch);
            let mut at = (pos - hs) as usize;
            let anchor = self.anchor_for(&hay[at..]);
            let mut next = limit.min(to);
            let mut grow = false;
            while at <= hay.len() {
                let Some(m) = self.find_at(hay, at, anchor) else { break };
                let ms = hs + m.0 as u64;
                let me = hs + m.1 as u64;
                // An empty match at the very end of the text counts (e.g. `^` after a final line break).
                if ms > to || (ms == to && (to < len || me > ms)) {
                    return;
                }
                if ms >= limit {
                    // The next window's, which searches again from where this one's part ends: a match that starts
                    // in the overlap may run past its end (and then this is one inside it).
                    break;
                }
                if m.1 == hay.len() && he < len {
                    // The match may continue past this window: search again from it with a bigger window.
                    next = ms;
                    grow = win < MAX_WINDOW;
                    if !grow {
                        // Give up on extending; report what we have.
                        if !f(hay, hs, Hit::Match(ms, me)) {
                            return;
                        }
                        next = me.max(ms + 1);
                    }
                    break;
                }
                // Skip an empty match right where the previous match ended, or inside a line break.
                if !(m.0 == m.1 && last_end == Some(ms)) && !inside_crlf(hay, m) && !f(hay, hs, Hit::Match(ms, me)) {
                    return;
                }
                last_end = Some(me);
                at = next_at(hay, m);
                // (not inside a character: after an empty match `at` is past it)
                next = (hs + at as u64).max(limit.min(to));
            }
            if grow {
                win = (win * 4).min(MAX_WINDOW);
            } else {
                win = window;
            }
            if next <= pos && !grow {
                next = pos + 1;
            }
            if !f(hay, hs, Hit::Done(next)) {
                return;
            }
            pos = next;
        }
    }

    /// All matches within `hay` (a small piece of text such as the visible lines), as offsets from `base`.
    pub fn matches_in(&self, hay: &[u8], base: u64, limit: usize) -> Vec<(u64, u64)> {
        if self.lit.is_none() {
            return self
                .re
                .find_iter(hay)
                .filter(|m| m.start() != m.end())
                .take(limit)
                .map(|m| (base + m.start() as u64, base + m.end() as u64))
                .collect();
        }
        // (plain text: never empty)
        let mut v = Vec::new();
        let mut at = 0;
        while v.len() < limit {
            let Some((s, e)) = self.find_at(hay, at, false) else { break };
            v.push((base + s as u64, base + e as u64));
            at = e;
        }
        v
    }

    /// Whether `[s, e)` of `h` is a match where it is, with the text around it (to decide if the selection is the
    /// current match): with `\b`, `^`, `$` or a run that goes on, a piece of text alone can match where it doesn't.
    pub fn is_match_at(&self, h: &dyn Haystack, s: u64, e: u64) -> bool {
        let hs = s.saturating_sub(CTX);
        let he = (e + CTX).min(h.hay_len());
        let mut scratch = Vec::new();
        let hay = h.hay(hs, he, &mut scratch);
        self.find_at(hay, (s - hs) as usize, false).is_some_and(|m| hs + m.0 as u64 == s && hs + m.1 as u64 == e)
    }

    /// The replacement for the match at `[s, e)` of `hay` (expands `$1`, `${name}` in regex mode).
    pub fn expand(&self, hay: &[u8], s: usize, replacement: &[u8], out: &mut Vec<u8>) {
        // (without a `$` there's nothing to expand: no need to find the groups)
        if !self.regex_mode || !replacement.contains(&b'$') {
            out.extend_from_slice(replacement);
            return;
        }
        match self.re.captures_at(hay, s) {
            Some(caps) => caps.expand(replacement, out),
            None => out.extend_from_slice(replacement),
        }
    }

    /// Writes the text of `snap` with every match replaced (`range`: only those inside it, Find in selection).
    /// Returns the number of replacements.
    pub fn replace_all_to(
        &self,
        snap: &Snapshot,
        replacement: &[u8],
        w: &mut dyn Write,
        idx: &mut IndexBuilder,
        range: Option<(u64, u64)>,
        ctx: &Ctx,
    ) -> io::Result<u64> {
        let (from, to) = range.map_or((0, snap.len()), |(a, b)| (a.min(snap.len()), b.min(snap.len())));
        let mut count = 0u64;
        let mut copied = 0u64;
        let mut err: Option<io::Error> = None;
        let mut buf = Vec::new();
        let put = |c: &[u8], w: &mut dyn Write, idx: &mut IndexBuilder| {
            idx.push(c);
            w.write_all(c)
        };
        // The text between matches, from the window it was searched in (read again only where it isn't in it).
        let copy = |hay: &[u8], hs: u64, a: u64, b: u64, w: &mut dyn Write, idx: &mut IndexBuilder| {
            if a >= b {
                return Ok(());
            }
            let he = hs + hay.len() as u64;
            if a >= hs && b <= he {
                return put(&hay[(a - hs) as usize..(b - hs) as usize], w, idx);
            }
            let mut e = None;
            snap.chunks(a, b, &mut |c| {
                e = put(c, w, idx).err();
                e.is_none()
            });
            e.map_or(Ok(()), Err)
        };
        self.windows(snap, from, to, Some(ctx), self.sizes(snap.len(), true), &mut |hay, hs, hit| {
            let r = match hit {
                Hit::Done(upto) => copy(hay, hs, copied, upto, w, idx).map(|_| copied = copied.max(upto)),
                // (one running out of the range isn't in it)
                Hit::Match(_, e) if e > to => Ok(()),
                Hit::Match(s, e) => copy(hay, hs, copied, s, w, idx).and_then(|_| {
                    buf.clear();
                    self.expand(hay, (s - hs) as usize, replacement, &mut buf);
                    copied = e;
                    count += 1;
                    put(&buf, w, idx)
                }),
            };
            if let Err(x) = r {
                err = Some(x);
                return false;
            }
            true
        });
        if let Some(e) = err {
            return Err(e);
        }
        if ctx.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        copy(&[], 0, copied, snap.len(), w, idx)?;
        Ok(count)
    }

    /// Writes the lines of `snap` that a match starts in (all the lines a match spans), or with `invert` the other
    /// lines, as they are (line breaks included). Returns which line of `snap` each written line is. Stops after
    /// `RUNS_MAX` stretches of lines that follow each other (`Filtered::cut`).
    pub fn filter_lines_to(
        &self,
        snap: &Snapshot,
        invert: bool,
        w: &mut dyn Write,
        idx: &mut IndexBuilder,
        ctx: &Ctx,
    ) -> io::Result<Filtered> {
        if let Some(r) = self.filter_in_parts(snap, invert, w, idx, ctx, self.parts_for(snap.len(), snap.len())) {
            return r;
        }
        let len = snap.len();
        let ends_with_nl = len > 0 && snap.slice(len - 1, len, &mut Vec::new()) == b"\n";
        let mut lines = Lines::default();
        // The text before `done` is dealt with (written, or left out); `done_line` is the line it starts.
        let (mut done, mut done_line) = (0u64, 0u64);
        let mut out = Filtered::default();
        let mut err: Option<io::Error> = None;
        // Writes the whole lines `[a, b)`, the first of them line `line`.
        let mut write = |hay: &[u8], hs: u64, a: u64, b: u64, line: u64, out: &mut Filtered| -> io::Result<u64> {
            let nl = put_lines(snap, hay, hs, a, b, &mut *w, &mut *idx)?;
            // (only the very last line can end without a line break)
            out.map.push(line, nl + u64::from(b == len && !ends_with_nl));
            Ok(nl)
        };
        self.windows(snap, 0, len, Some(ctx), self.sizes(len, true), &mut |hay, hs, hit| {
            let r = match hit {
                Hit::Done(upto) => {
                    lines.advance(snap, hay, hs, upto);
                    // (with `invert`, the lines before the one `upto` is in have no match: written while they're in
                    // this window)
                    if invert && lines.start > done {
                        write(hay, hs, done, lines.start, done_line, &mut out).map(|nl| {
                            done_line += nl;
                            done = lines.start;
                        })
                    } else {
                        Ok(())
                    }
                }
                Hit::Match(s, e) => {
                    out.matches += 1;
                    // the lines from the one the match starts in to the one its last byte is in
                    let (ls, ls_line) = if s >= done {
                        lines.advance(snap, hay, hs, s);
                        (lines.start, lines.line)
                    } else {
                        (done, done_line)
                    };
                    let last = if e > s { e - 1 } else { s };
                    let le = next_nl(snap, hay, hs, last).map_or(len, |p| p + 1);
                    let mut r = Ok(());
                    if le > done {
                        if invert && ls > done {
                            r = write(hay, hs, done, ls, done_line, &mut out).map(|_| ());
                        } else if !invert && le > ls {
                            r = write(hay, hs, ls, le, ls_line, &mut out).map(|_| ());
                        }
                        if r.is_ok() {
                            // the line `le` starts: the matched lines counted (on to `le`)
                            lines.advance(snap, hay, hs, le);
                            done = le;
                            done_line = lines.line;
                        }
                    }
                    r
                }
            };
            if let Err(x) = r {
                err = Some(x);
                return false;
            }
            if out.map.runs.len() >= RUNS_MAX {
                out.cut = true;
                return false;
            }
            true
        });
        if let Some(e) = err {
            return Err(e);
        }
        if ctx.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        if invert && !out.cut && done < len {
            write(&[], 0, done, len, done_line, &mut out)?;
        }
        Ok(out)
    }

    /// `filter_lines_to` on several threads, for a long text (None: not this way, and nothing written). The text is
    /// cut at line starts and each part's matched lines are noted side by side, then written in order. That's exact
    /// while no match has a line break in it (none runs into the next part then, so each part finds the matches one
    /// search would): a part that finds one gives up, and so does one with more stretches of lines than its share of
    /// `RUNS_MAX`; one search does it then.
    fn filter_in_parts(
        &self,
        snap: &Snapshot,
        invert: bool,
        w: &mut dyn Write,
        idx: &mut IndexBuilder,
        ctx: &Ctx,
        n: usize,
    ) -> Option<io::Result<Filtered>> {
        let len = snap.len();
        if n < 2 {
            return None;
        }
        let bounds = cut_into(0, len, n, |p| next_nl(snap, &[], 0, p).map_or(len, |q| q + 1));
        if bounds.len() < 2 {
            return None;
        }
        let sizes = self.part_sizes(len, n);
        let share = RUNS_MAX / (2 * bounds.len());
        // (one part that can't be done this way — a match across lines, too many runs — stops the others: it's all
        // done again on one thread)
        let stop = std::sync::atomic::AtomicBool::new(false);
        let parts = side_by_side(&bounds, ctx, |a, b, c| {
            use std::sync::atomic::Ordering::Relaxed;
            let mut kept = Kept { whole: true, ..Default::default() };
            let mut lines = Lines { at: a, line: 0, start: a };
            self.windows(snap, a, b, Some(c), sizes, &mut |hay, hs, hit| {
                if stop.load(Relaxed) {
                    kept.whole = false;
                    return false;
                }
                let (s, e) = match hit {
                    Hit::Done(upto) => {
                        lines.advance(snap, hay, hs, upto.min(b));
                        return true;
                    }
                    Hit::Match(s, e) => (s, e),
                };
                kept.matches += 1;
                if memchr::memchr(b'\n', &hay[(s - hs) as usize..(e - hs) as usize]).is_some() {
                    kept.whole = false;
                    stop.store(true, Relaxed);
                    return false;
                }
                lines.advance(snap, hay, hs, s);
                let le = next_nl(snap, hay, hs, s).map_or(len, |p| p + 1);
                match kept.ranges.last_mut() {
                    // (a line kept already, or none: an empty match after the last line break)
                    _ if le == lines.start => {}
                    Some(r) if lines.start < r.1 => {}
                    Some(r) if lines.start == r.1 => (r.1, r.3) = (le, r.3 + 1),
                    _ => kept.ranges.push((lines.start, le, lines.line, 1)),
                }
                if kept.ranges.len() > share {
                    kept.whole = false;
                    stop.store(true, Relaxed);
                    return false;
                }
                true
            });
            if !kept.whole {
                return kept;
            }
            lines.advance(snap, &[], 0, b);
            kept.lines = lines.line;
            kept
        });
        if ctx.cancelled() {
            return Some(Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled")));
        }
        if parts.iter().any(|k| !k.whole) {
            return None;
        }
        let ends_with_nl = snap.slice(len - 1, len, &mut Vec::new()) == b"\n";
        let mut out = Filtered::default();
        let mut text = Reader::default();
        // the lines before the part, and (with `invert`) where the text not written yet starts and its line
        let (mut base, mut done, mut done_line) = (0u64, 0u64, 0u64);
        let mut write = || -> io::Result<()> {
            for k in &parts {
                out.matches += k.matches;
                for &(rs, re, line, count) in &k.ranges {
                    let line = base + line;
                    if !invert {
                        text.put(snap, rs, re, &mut *w, &mut *idx)?;
                        out.map.push(line, count);
                    } else {
                        if rs > done {
                            text.put(snap, done, rs, &mut *w, &mut *idx)?;
                            out.map.push(done_line, line - done_line);
                        }
                        (done, done_line) = (re, line + count);
                    }
                }
                base += k.lines;
            }
            if invert && done < len {
                text.put(snap, done, len, &mut *w, &mut *idx)?;
                // (only the very last line can end without a line break)
                out.map.push(done_line, base - done_line + u64::from(!ends_with_nl));
            }
            Ok(())
        };
        Some(write().map(|_| out))
    }
}

/// The lines one part of a text has a match in (`Matcher::filter_in_parts`).
#[derive(Default)]
struct Kept {
    /// Stretches of whole lines (start, end, their first line counted from the part's start, how many lines).
    ranges: Vec<(u64, u64, u64, u64)>,
    matches: u64,
    /// The line breaks in the part.
    lines: u64,
    /// False: the part gave up (see `filter_in_parts`).
    whole: bool,
}

/// Writes stretches of a text in order, from windows of it read a few MB at a time.
#[derive(Default)]
struct Reader {
    buf: Vec<u8>,
    start: u64,
}

impl Reader {
    fn put(&mut self, snap: &Snapshot, a: u64, b: u64, w: &mut dyn Write, idx: &mut IndexBuilder) -> io::Result<()> {
        let mut a = a;
        while a < b {
            let end = self.start + self.buf.len() as u64;
            if a < self.start || a >= end {
                self.start = a;
                snap.read_over(a, (a + WINDOW).min(snap.len()), &mut self.buf);
                continue;
            }
            let e = b.min(end);
            let c = &self.buf[(a - self.start) as usize..(e - self.start) as usize];
            idx.push(c);
            w.write_all(c)?;
            a = e;
        }
        Ok(())
    }
}

/// How far line breaks are counted: those before `at` (`line` of them), and where the line `at` is in starts.
#[derive(Default)]
struct Lines {
    at: u64,
    line: u64,
    start: u64,
}

impl Lines {
    /// Counts on to `to`, from `hay` (the text from `hs`) where it holds the bytes.
    fn advance(&mut self, snap: &Snapshot, hay: &[u8], hs: u64, to: u64) {
        if to <= self.at {
            return;
        }
        let he = hs + hay.len() as u64;
        let (mut line, mut start) = (self.line, self.start);
        let mut eat = |c: &[u8], base: u64| {
            let n = bytecount::count(c, b'\n') as u64;
            if n > 0 {
                line += n;
                start = base + memchr::memrchr(b'\n', c).map_or(0, |i| i as u64 + 1);
            }
        };
        if self.at >= hs && to <= he {
            eat(&hay[(self.at - hs) as usize..(to - hs) as usize], self.at);
        } else {
            let mut base = self.at;
            snap.chunks(self.at, to, &mut |c| {
                eat(c, base);
                base += c.len() as u64;
                true
            });
        }
        (self.at, self.line, self.start) = (to, line, start);
    }
}

/// The first line break at or after `p` (looked for in `hay`, the text from `hs`, first).
fn next_nl(snap: &Snapshot, hay: &[u8], hs: u64, p: u64) -> Option<u64> {
    let he = hs + hay.len() as u64;
    let mut from = p;
    if p >= hs && p < he {
        if let Some(i) = memchr::memchr(b'\n', &hay[(p - hs) as usize..]) {
            return Some(p + i as u64);
        }
        from = he;
    }
    let mut at = from;
    let mut found = None;
    snap.chunks(from, snap.len(), &mut |c| match memchr::memchr(b'\n', c) {
        Some(i) => {
            found = Some(at + i as u64);
            false
        }
        None => {
            at += c.len() as u64;
            true
        }
    });
    found
}

/// Writes `[a, b)` of the text (from `hay`, the text from `hs`, where it holds it). Returns its line breaks.
fn put_lines(snap: &Snapshot, hay: &[u8], hs: u64, a: u64, b: u64, w: &mut dyn Write, idx: &mut IndexBuilder) -> io::Result<u64> {
    let he = hs + hay.len() as u64;
    if a >= hs && b <= he {
        let c = &hay[(a - hs) as usize..(b - hs) as usize];
        idx.push(c);
        w.write_all(c)?;
        return Ok(bytecount::count(c, b'\n') as u64);
    }
    let (mut nl, mut e) = (0u64, None);
    snap.chunks(a, b, &mut |c| {
        nl += bytecount::count(c, b'\n') as u64;
        idx.push(c);
        e = w.write_all(c).err();
        e.is_none()
    });
    e.map_or(Ok(nl), Err)
}

/// Stretches of lines that follow each other a filter keeps at most (each costs a `LineMap` entry: 64 MB in all).
pub const RUNS_MAX: usize = 4_000_000;

/// What `Matcher::filter_lines_to` found.
#[derive(Clone, Debug, Default)]
pub struct Filtered {
    pub map: LineMap,
    pub matches: u64,
    /// Stopped at `RUNS_MAX`: the rest isn't there.
    pub cut: bool,
}

/// Which line of another text each line of a text filtered out of it is: stretches of lines that follow each other in
/// both (`Matcher::filter_lines_to`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineMap {
    /// (first line here, its line there), in order.
    runs: Vec<(u64, u64)>,
    /// How many lines there are here.
    pub lines: u64,
}

impl LineMap {
    /// The line there (0-based) that line `line` here is; None past the last.
    pub fn source(&self, line: u64) -> Option<u64> {
        if line >= self.lines {
            return None;
        }
        let k = self.runs.partition_point(|r| r.0 <= line);
        let (o, s) = self.runs[k - 1];
        Some(s + (line - o))
    }

    /// The last line there (for the width of line numbers).
    pub fn last_source(&self) -> u64 {
        self.lines.checked_sub(1).and_then(|l| self.source(l)).unwrap_or(0)
    }

    /// This map's lines as lines of the text `outer` maps to: the lines of a tab of lines filtered again.
    pub fn through(&self, outer: &LineMap) -> LineMap {
        let mut out = LineMap::default();
        for (k, &(o, s)) in self.runs.iter().enumerate() {
            let end = s + (self.runs.get(k + 1).map_or(self.lines, |r| r.0) - o);
            let mut line = s;
            while line < end {
                // the stretch of `outer` this line is in, and how much of this one it holds
                let j = outer.runs.partition_point(|r| r.0 <= line);
                let run_end = outer.runs.get(j).map_or(outer.lines, |r| r.0);
                if j == 0 || line >= run_end {
                    break;
                }
                let (oo, os) = outer.runs[j - 1];
                let take = end.min(run_end) - line;
                out.push(os + (line - oo), take);
                line += take;
            }
        }
        out
    }

    /// Adds `count` lines from line `line` there.
    fn push(&mut self, line: u64, count: u64) {
        if count == 0 {
            return;
        }
        match self.runs.last() {
            Some(&(o, s)) if s + (self.lines - o) == line => {}
            _ => self.runs.push((self.lines, line)),
        }
        self.lines += count;
    }
}

/// What `Matcher::windows` reports: a match, or that the window it searched is done up to an offset.
enum Hit {
    Match(u64, u64),
    Done(u64),
}

/// Whether match `m` of `hay` is an empty one between the CR and the LF of a line break: that isn't a place in the text
/// (`x*` finds one there, and Replace all would put its text inside the line break). `^` and `$` never match there.
fn inside_crlf(hay: &[u8], m: (usize, usize)) -> bool {
    m.0 == m.1 && m.0 > 0 && hay[m.0 - 1] == b'\r' && hay.get(m.0) == Some(&b'\n')
}

/// Where to continue after match `m` (start, end; one character further after an empty match).
fn next_at(hay: &[u8], m: (usize, usize)) -> usize {
    if m.1 > m.0 { m.1 } else { m.1 + super::text::char_len_at(&hay[m.1..]).max(1) }
}

/// Matches counted (and their positions, up to a limit) by a background search.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub count: u64,
    pub positions: Vec<(u64, u64)>,
    pub complete: bool,
}

pub const MAX_POSITIONS: usize = 1_000_000;

pub fn count_all(m: &Matcher, snap: &Snapshot, ctx: &Ctx) -> Found {
    count_in(m, snap, 0, snap.len(), ctx)
}

/// Texts at least this long are counted on several threads (`count_in`).
const PAR_MIN: u64 = if cfg!(test) { 3000 } else { 16 << 20 };

/// `count_all` of the matches inside `[from, to)` (Find in selection). A long text is cut into one part per core (up
/// to 8), searched side by side: 850 MB in about half the time.
pub fn count_in(m: &Matcher, snap: &Snapshot, from: u64, to: u64, ctx: &Ctx) -> Found {
    let to = to.min(snap.len());
    let from = from.min(to);
    count_parts(m, snap, from, to, ctx, m.parts_for(snap.len(), to - from))
}

impl Matcher {
    /// How many parts to search `n` bytes of a text of `len` in, side by side (`count_in`, `filter_lines_to`).
    fn parts_for(&self, len: u64, n: u64) -> usize {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        // (a regex: in a text up to `ONE_WINDOW` exact as one window, and its windows are big)
        match (n < PAR_MIN, self.regex_mode) {
            (true, _) => 1,
            (false, true) if len <= ONE_WINDOW => 1,
            (false, true) => threads.min(4),
            (false, false) => threads,
        }
    }

    /// The window and overlap to search a part of a text of `len` with, in `n` parts: smaller, as each part's is read
    /// beside the others'.
    fn part_sizes(&self, len: u64, n: usize) -> (u64, u64) {
        match self.sizes(len, true) {
            // (a regex in a text up to `ONE_WINDOW`: one window, as that's exact)
            (w, 0) => (w, 0),
            (w, o) if n > 1 && w > ONE_WINDOW / 2 => (w / 2, o),
            (w, o) if n > 1 => (w / 4, o),
            s => s,
        }
    }
}

/// Runs `f(start, end, ctx)` for each part of the text in `bounds`, side by side, its progress the bytes done in
/// all of them together. A panic in one is passed on.
fn side_by_side<R: Send>(bounds: &[(u64, u64)], ctx: &Ctx, f: impl Fn(u64, u64, &Ctx) -> R + Sync) -> Vec<R> {
    let start = bounds.first().map_or(0, |b| b.0);
    let done: Vec<Arc<AtomicU64>> = bounds.iter().map(|&(a, _)| Arc::new(AtomicU64::new(a))).collect();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut out: Vec<Option<R>> = bounds.iter().map(|_| None).collect();
    let f = &f;
    std::thread::scope(|s| {
        for (i, (&(a, b), p)) in bounds.iter().zip(&done).enumerate() {
            let c = Ctx { cancel: ctx.cancel.clone(), progress: p.clone() };
            let tx = tx.clone();
            s.spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(a, b, &c)));
                let _ = tx.send((i, r));
            });
        }
        let mut left = bounds.len();
        while left > 0 {
            match rx.recv_timeout(std::time::Duration::from_millis(15)) {
                Ok((i, Ok(r))) => {
                    out[i] = Some(r);
                    left -= 1;
                }
                Ok((_, Err(e))) => std::panic::resume_unwind(e),
                Err(_) => {}
            }
            ctx.set(start + bounds.iter().zip(&done).map(|(&(a, _), p)| p.load(Ordering::Relaxed).saturating_sub(a)).sum::<u64>());
        }
    });
    out.into_iter().flatten().collect()
}

/// `[from, to)` cut into `n` parts of about the same size, each moved on to where `cut` says (never back).
fn cut_into(from: u64, to: u64, n: usize, mut cut: impl FnMut(u64) -> u64) -> Vec<(u64, u64)> {
    let step = (to - from).div_ceil(n.max(1) as u64).max(1);
    let mut cuts: Vec<u64> = (1..n as u64).map(|i| cut((from + i * step).min(to)).min(to)).collect();
    cuts.insert(0, from);
    cuts.push(to);
    let mut at = from;
    cuts.iter()
        .skip(1)
        .filter_map(|&c| {
            let part = (at < c).then_some((at, c));
            at = at.max(c);
            part
        })
        .collect()
}

/// The matches starting in one part of the text, as one search from the part's start finds them.
struct Part {
    count: u64,
    /// The first `cap` of them.
    positions: Vec<(u64, u64)>,
    cap: usize,
    last: Option<(u64, u64)>,
}

impl Part {
    fn new(cap: usize) -> Part {
        Part { count: 0, positions: Vec::new(), cap, last: None }
    }

    /// Whether every match counted is among the positions (none was left out).
    fn whole(&self) -> bool {
        self.positions.len() as u64 == self.count
    }

    fn add(&mut self, s: u64, e: u64) {
        // (only while none was left out: the positions kept are the first ones, without a gap)
        if self.positions.len() < self.cap && self.whole() {
            self.positions.push((s, e));
        }
        self.count += 1;
        self.last = Some((s, e));
    }
}

/// `count_in` in `n` parts. Each part is searched from its start; joined in order, a part's matches are the ones one
/// search of the whole text finds unless the match before it ran into the part (a query that can match within its
/// own match: "aa" in "aaa"): then the part is searched again from that match's end until it finds one of the part's
/// own matches, from which on the two agree.
fn count_parts(m: &Matcher, snap: &Snapshot, from: u64, to: u64, ctx: &Ctx, n: usize) -> Found {
    let sizes = m.part_sizes(snap.len(), n);
    // (cut between characters: a search starting inside one could find an empty match there)
    let mut scratch = Vec::new();
    let bounds = cut_into(from, to, n, |p| p + snap.slice(p, (p + 4).min(to), &mut scratch).iter().take_while(|&&c| c & 0xC0 == 0x80).count() as u64);
    // A part keeps the positions it finds while they can be among the first million of the whole text: while it and
    // the parts before it (their counts so far, which only grow: `counts`) have found fewer. The first ones of the
    // whole text, as many as they come to without a gap (`Part::add`; "N found" past them, as past the million),
    // wherever the matches are. (A million kept in each part was 128 MB at once for a common word in eight parts; a
    // part's share, twice over, left a gap where matches cluster.) A few are always kept: the join looks for where
    // a part's own matches start.
    let counts: Vec<AtomicU64> = bounds.iter().map(|_| AtomicU64::new(0)).collect();
    let search = |a: u64, b: u64, c: &Ctx| {
        let k = bounds.iter().position(|x| x.0 == a).unwrap_or(0);
        let mut part = Part::new(MAX_POSITIONS);
        m.windows(snap, a, b, Some(c), sizes, &mut |_, _, hit| {
            if let Hit::Match(s, e) = hit {
                part.add(s, e);
                if part.count.is_multiple_of(1 << 12) {
                    counts[k].store(part.count, Ordering::Relaxed);
                    if k > 0 && part.positions.len() < part.cap {
                        let before: u64 = counts[..k].iter().map(|n| n.load(Ordering::Relaxed)).sum();
                        part.cap = part.cap.min((MAX_POSITIONS as u64).saturating_sub(before).max(1 << 10) as usize);
                    }
                }
            }
            true
        });
        if let Some(n) = counts.get(k) {
            n.store(part.count, Ordering::Relaxed);
        }
        part
    };
    let parts: Vec<Part> = if bounds.len() < 2 { vec![search(from, to, ctx)] } else { side_by_side(&bounds, ctx, search) };
    let mut all = Part::new(MAX_POSITIONS);
    for (p, &(_, b)) in parts.into_iter().zip(&bounds) {
        let Some((_, end)) = all.last else {
            all = Part { cap: MAX_POSITIONS, ..p };
            continue;
        };
        let j = p.positions.partition_point(|x| x.0 < end);
        // (past the matches kept, it can't tell)
        let known = j < p.positions.len() || p.positions.len() as u64 == p.count;
        if known && (j == 0 || p.positions[j - 1].1 <= end) {
            // (as after any match, an empty one where it ended isn't one)
            let j = j + usize::from(p.positions.get(j).is_some_and(|&(s, e)| s == e && s == end));
            // (positions only after a whole list: else there'd be a gap)
            let room = if all.whole() { MAX_POSITIONS.saturating_sub(all.positions.len()) } else { 0 };
            all.positions.extend(p.positions.iter().skip(j).take(room));
            all.count += p.count.saturating_sub(j as u64);
            if p.count > j as u64 {
                all.last = p.last;
            }
            continue;
        }
        let mut agreed = None;
        m.windows(snap, end, b, Some(ctx), sizes, &mut |_, _, hit| {
            let Hit::Match(s, e) = hit else { return true };
            if s == e && s == end {
                return true;
            }
            let k = p.positions.partition_point(|x| x.0 < s);
            if p.positions.get(k) == Some(&(s, e)) {
                agreed = Some(k);
                return false;
            }
            all.add(s, e);
            true
        });
        if let Some(k) = agreed {
            let room = if all.whole() { MAX_POSITIONS.saturating_sub(all.positions.len()) } else { 0 };
            all.positions.extend(p.positions.iter().skip(k).take(room));
            all.count += p.count - k as u64;
            all.last = p.last;
        }
    }
    // (one running out of the range isn't in it: only ever the last)
    if let Some((s, e)) = all.last
        && e > to
    {
        all.count -= 1;
        if all.positions.last() == Some(&(s, e)) {
            all.positions.pop();
        }
    }
    Found { count: all.count, positions: all.positions, complete: !ctx.cancelled() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::Buffer;
    use crate::core::source::Source;
    use std::sync::atomic::AtomicBool;

    fn q(text: &str) -> Query {
        Query { text: text.into(), ..Default::default() }
    }

    fn ctx() -> Ctx {
        Ctx { cancel: Arc::new(AtomicBool::new(false)), progress: Arc::new(AtomicU64::new(0)) }
    }

    /// A snapshot made of many small pieces, so matches cross piece boundaries.
    fn fragmented(text: &[u8]) -> Snapshot {
        let mut b = Buffer::new();
        for chunk in text.chunks(7).rev() {
            b.insert(0, chunk);
        }
        b.snapshot()
    }

    /// The lines with a match (or without), and their line numbers, worked out the simple way from the matches.
    fn filtered_simply(text: &[u8], matches: &[(u64, u64)], invert: bool) -> (Vec<u8>, Vec<u64>) {
        let mut starts = vec![0u64];
        starts.extend(text.iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(i, _)| i as u64 + 1));
        if starts.last() == Some(&(text.len() as u64)) {
            starts.pop();
        }
        let line_of = |p: u64| (starts.partition_point(|&s| s <= p) - 1) as u64;
        let mut hit = vec![false; starts.len()];
        for &(s, e) in matches {
            // (one at the very end is in the last line, unless a line break ends the text)
            if starts.is_empty() || (s >= text.len() as u64 && text.ends_with(b"\n")) {
                continue;
            }
            let last = if e > s { e - 1 } else { s };
            for l in line_of(s)..=line_of(last) {
                hit[l as usize] = true;
            }
        }
        let (mut out, mut lines) = (Vec::new(), Vec::new());
        for (l, &s) in starts.iter().enumerate() {
            if hit[l] != invert {
                let e = starts.get(l + 1).map_or(text.len(), |&e| e as usize);
                out.extend_from_slice(&text[s as usize..e]);
                lines.push(l as u64);
            }
        }
        (out, lines)
    }

    #[test]
    fn lines_of_lines_map_to_the_first_text() {
        // lines 2-4, 10, 20-21 of a text; then lines 1-3 and 5 of those
        let mut outer = LineMap::default();
        outer.push(2, 3);
        outer.push(10, 1);
        outer.push(20, 2);
        let mut inner = LineMap::default();
        inner.push(1, 3);
        inner.push(5, 1);
        let both = inner.through(&outer);
        let got: Vec<u64> = (0..both.lines).map(|l| both.source(l).unwrap()).collect();
        assert_eq!(got, [3, 4, 10, 21]);
        assert_eq!(both.last_source(), 21);
    }

    #[test]
    fn filtering_keeps_the_lines_with_a_match_or_the_others() {
        let mut r = 0x2545_F491_4F6C_DD1Du64;
        let words = ["ab", "x", "AB", "a", "b", " ", "\n", "\r\n", "\n\n", "abab", "é", "line"];
        for round in 0..40 {
            let mut text = String::new();
            for _ in 0..(200 + round * 37) {
                r ^= r << 13;
                r ^= r >> 7;
                r ^= r << 17;
                text.push_str(words[(r % words.len() as u64) as usize]);
            }
            // a last line without a line break, or with one
            if round % 2 == 0 {
                text.push('\n');
            }
            let snap = fragmented(text.as_bytes());
            for (query, regex, case) in [("ab", false, false), ("ab", false, true), ("b\na", true, false), ("^x", true, true), ("$", true, true), ("é", false, false)] {
                let m = Matcher::new(&Query { text: query.into(), regex, match_case: case, ..Default::default() }).unwrap();
                let found = count_all(&m, &snap, &ctx());
                for invert in [false, true] {
                    let mut out = Vec::new();
                    let mut idx = IndexBuilder::new();
                    let f = m.filter_lines_to(&snap, invert, &mut out, &mut idx, &ctx()).unwrap();
                    let (want, want_lines) = filtered_simply(text.as_bytes(), &found.positions, invert);
                    assert_eq!(out, want, "{query:?} invert {invert} round {round}");
                    let got: Vec<u64> = (0..f.map.lines).map(|l| f.map.source(l).unwrap()).collect();
                    assert_eq!(got, want_lines, "{query:?} invert {invert} round {round}");
                    assert_eq!(f.map.source(f.map.lines), None);
                    assert_eq!(f.matches, found.count);
                }
            }
        }
    }

    #[test]
    fn filtering_in_parts_keeps_what_one_search_does() {
        // parts cut at line starts, on 2 to 8 threads; a match with a line break in it gives up (one search does it)
        let words = ["ab", "x", "AB", "a", " ", "\n", "\r\n", "\n\n", "abab", "é", "line", "xx"];
        let mut r = 0x7F4A_7C15_9E37_79B9u64;
        let mut text = String::new();
        for _ in 0..4000 {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            text.push_str(words[(r % words.len() as u64) as usize]);
        }
        let mut gave_up = 0;
        for end in ["", "\n"] {
            let text = format!("{text}{end}");
            let snap = fragmented(text.as_bytes());
            for (query, regex) in [("ab", false), ("x", false), ("^x", true), ("$", true), ("b\na", false), ("é|line", true), (r"a\s+x", true)] {
                let m = Matcher::new(&Query { text: query.into(), regex, ..Default::default() }).unwrap();
                let found = count_all(&m, &snap, &ctx());
                for invert in [false, true] {
                    let (want, want_lines) = filtered_simply(text.as_bytes(), &found.positions, invert);
                    for n in 2..=8 {
                        let mut out = Vec::new();
                        let mut idx = IndexBuilder::new();
                        let Some(f) = m.filter_in_parts(&snap, invert, &mut out, &mut idx, &ctx(), n) else {
                            assert!(out.is_empty());
                            gave_up += 1;
                            continue;
                        };
                        let f = f.unwrap();
                        assert!(out == want, "{query:?} invert {invert}, {n} parts");
                        let got: Vec<u64> = (0..f.map.lines).map(|l| f.map.source(l).unwrap()).collect();
                        assert_eq!(got, want_lines, "{query:?} invert {invert}, {n} parts");
                        assert_eq!(f.matches, found.count, "{query:?}");
                    }
                }
            }
        }
        // ("b\na" and "a\s+x" can span lines: only those)
        assert!(gave_up > 0 && gave_up <= 2 * 2 * 2 * 7, "{gave_up}");
    }

    #[test]
    fn plain_text_finds_what_the_regex_finds() {
        // every case of the letters, `ſ` and the Kelvin sign (the regex's case folding), keys and values as in JSON
        // (runs found first, then the query around them), across small windows and pieces
        let parts = [
            "status", "STATUS", "Status", "ſtatus", "ſtatuſ", "\u{212A}ey", "key", "KEY", "\"s\":", "é", "ß", " ", "\n", "x",
            "\"status\":\"", "\"ſtatus\":\"", "\"\u{212A}EY\":\"", "refunded\"", "REFUNDED\"", "\"", ":", "\"\"",
        ];
        let mut r = 0x5DEE_CE66_D1CE_4E5Bu64;
        let mut text = String::new();
        for _ in 0..20_000 {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            text.push_str(parts[(r % parts.len() as u64) as usize]);
        }
        let snap = fragmented(text.as_bytes());
        let mut anchored = 0;
        for query in [
            "status", "Status", "key", "\"s\":", "s", "k", "ss", "x x", "tus\nk", "é", "\"status\":\"refunded\"",
            "\"key\":\"REFUNDED", "\":\"refunded", "\"\"status", " key", "x\"status\":\"",
        ] {
            for match_case in [false, true] {
                let qq = Query { text: query.into(), match_case, ..Default::default() };
                let lit = Matcher::new(&qq).unwrap();
                assert!(lit.lit.is_some() || !match_case, "{query:?}");
                anchored += matches!(lit.lit, Some(Literal::Anchored { .. })) as u32;
                let mut re = lit.clone();
                re.lit = None;
                let (a, b) = (count_all(&lit, &snap, &ctx()), count_all(&re, &snap, &ctx()));
                assert!(a.count > 0 || match_case || query == "x x", "{query:?}");
                assert_eq!(a.positions, b.positions, "{query:?}, match case {match_case}");
                for at in (0..snap.len()).step_by(997) {
                    assert_eq!(lit.find_fwd(&snap, at, snap.len(), None), re.find_fwd(&snap, at, snap.len(), None), "{query:?} at {at}");
                    assert_eq!(lit.find_back(&snap, 0, at, None), re.find_back(&snap, 0, at, None), "{query:?} at {at}");
                }
                let hay = &text.as_bytes()[..5000];
                assert_eq!(lit.matches_in(hay, 7, 100), re.matches_in(hay, 7, 100));
                // (the run looked for first, whichever way the counts above went on this text)
                let all = |anchor: bool| {
                    let (mut v, mut at) = (Vec::new(), 0);
                    while let Some(m) = lit.find_at(text.as_bytes(), at, anchor) {
                        v.push(m);
                        at = m.1.max(m.0 + 1);
                    }
                    v
                };
                assert_eq!(all(true), all(false), "{query:?}, match case {match_case}");
            }
        }
        assert!(anchored >= 5, "{anchored}");
        // Whole word and regexes stay with the regex
        assert!(Matcher::new(&Query { text: "status".into(), whole_word: true, ..Default::default() }).unwrap().lit.is_none());
        assert!(Matcher::new(&Query { text: "s+".into(), regex: true, ..Default::default() }).unwrap().lit.is_none());
    }

    #[test]
    fn finds_across_windows_and_pieces() {
        let mut text = Vec::new();
        for i in 0..50_000 {
            text.extend_from_slice(format!("row {i} needle{} ", i % 3).as_bytes());
            if i % 10 == 0 {
                text.push(b'\n');
            }
        }
        let snap = fragmented(&text);
        let m = Matcher::new(&q("needle1")).unwrap();
        let naive = memchr::memmem::find_iter(&text, b"needle1").count() as u64;
        // tiny windows to exercise the window logic
        let mut n = 0;
        m.each(&snap, 0, snap.len(), None, 1000, &mut |_, _, s, e| {
            assert_eq!(&text[s as usize..e as usize], b"needle1");
            n += 1;
            true
        });
        assert_eq!(n, naive);
        let f = count_all(&m, &snap, &ctx());
        assert_eq!(f.count, naive);
        let first = memchr::memmem::find(&text, b"needle1").unwrap() as u64;
        assert_eq!(m.find_fwd(&snap, 0, snap.len(), None), Some((first, first + 7)));
        let last = memchr::memmem::rfind(&text, b"needle1").unwrap() as u64;
        assert_eq!(m.find_back(&snap, 0, snap.len(), None), Some((last, last + 7)));
        assert_eq!(m.find_back(&snap, 0, first + 6, None), None);
    }

    #[test]
    fn a_regex_line_break_is_either_kind() {
        let snap = fragmented(b"a\r\n\r\nb\r\nc\nd");
        // `\n` takes the `\r` before it with it
        let m = Matcher::new(&Query { regex: true, ..q(r"\n+") }).unwrap();
        assert_eq!(m.find_fwd(&snap, 0, snap.len(), None), Some((1, 5)));
        let m = Matcher::new(&Query { regex: true, ..q(r"b\nc\nd") }).unwrap();
        assert_eq!(m.find_fwd(&snap, 0, snap.len(), None), Some((5, 11)));
        // a class without `\n` is without `\r` too; escapes and classes with `\n` in them stay
        let m = Matcher::new(&Query { regex: true, ..q(r"[^\n]+") }).unwrap();
        assert_eq!(m.find_fwd(&snap, 0, snap.len(), None), Some((0, 1)));
        assert_eq!(line_breaks_either(r"\\n[\n]x[^a\n]\t"), r"\\n[\n]x[^a\n\r]\t");
        assert_eq!(line_breaks_either(r"[]\n][^]\n]"), r"[]\n][^]\n\r]");
    }

    #[test]
    fn a_bad_regular_expression_says_what_is_wrong_in_a_few_words() {
        let err = |s: &str| Matcher::new(&Query { regex: true, ..q(s) }).err().unwrap();
        assert_eq!(err("(unclosed"), "Unclosed group");
        assert_eq!(err("a{2,1}"), "Invalid repetition count range, the start must be <= the end");
    }

    #[test]
    fn find_previous_and_the_current_match_see_the_text_around_them() {
        let snap = fragmented(b"foobar foo\nabc def\nabc\n");
        let word = Matcher::new(&Query { whole_word: true, ..q("foo") }).unwrap();
        // the caret between "foo" and "bar": "foo" isn't a whole word there
        assert_eq!(word.find_back(&snap, 0, 3, None), None);
        assert_eq!(word.find_back(&snap, 0, snap.len(), None), Some((7, 10)));
        let end = Matcher::new(&Query { regex: true, ..q("abc$") }).unwrap();
        // the caret after the first "abc", which isn't at a line end
        assert_eq!(end.find_back(&snap, 0, 14, None), None);
        assert_eq!(end.find_back(&snap, 0, snap.len(), None), Some((19, 22)));
        // is the selection a match where it is?
        assert!(!word.is_match_at(&snap, 0, 3));
        assert!(word.is_match_at(&snap, 7, 10));
        let run = Matcher::new(&Query { regex: true, ..q("o+") }).unwrap();
        assert!(!run.is_match_at(&snap, 1, 2)); // part of "oo"
        assert!(run.is_match_at(&snap, 1, 3));
        let empty = Matcher::new(&Query { regex: true, ..q("^") }).unwrap();
        assert!(empty.is_match_at(&snap, 11, 11));
        assert!(!empty.is_match_at(&snap, 12, 12));
    }

    #[test]
    fn options() {
        let snap = fragmented(b"Foo foo food FOO_bar foo.");
        let n = |query: Query| {
            let m = Matcher::new(&query).unwrap();
            count_all(&m, &snap, &ctx()).count
        };
        assert_eq!(n(q("foo")), 5);
        assert_eq!(n(Query { match_case: true, ..q("foo") }), 3);
        assert_eq!(n(Query { whole_word: true, ..q("foo") }), 3);
        assert_eq!(n(Query { regex: true, ..q(r"f\w+") }), 5);
        assert_eq!(n(Query { regex: true, whole_word: true, ..q("fo+") }), 3);
        assert!(Matcher::new(&Query { regex: true, ..q("(") }).is_err());
    }

    /// The matches of a search of the whole text in one piece, with `each`'s rules for empty matches.
    fn whole(m: &Matcher, text: &[u8]) -> Vec<(u64, u64)> {
        let (mut v, mut at, mut last_end) = (Vec::new(), 0, None);
        while at <= text.len() {
            let Some(x) = m.re.find_at(text, at) else { break };
            if !(x.start() == x.end() && last_end == Some(x.start())) && !inside_crlf(text, (x.start(), x.end())) {
                v.push((x.start() as u64, x.end() as u64));
            }
            last_end = Some(x.end());
            at = next_at(text, (x.start(), x.end()));
        }
        v
    }

    #[test]
    fn no_empty_match_inside_a_line_break() {
        let m = Matcher::new(&Query { regex: true, ..q("x*") }).unwrap();
        let snap = Document::from_text(b"a\r\nb").snapshot();
        let mut found = Vec::new();
        m.each(&snap, 0, snap.len(), None, 1000, &mut |_, _, s, e| {
            found.push((s, e));
            true
        });
        assert_eq!(found, vec![(0, 0), (1, 1), (3, 3), (4, 4)]);
        assert_eq!(m.find_back(&snap, 0, 3, None), Some((1, 1)));
    }

    #[test]
    fn several_searches_at_once() {
        // each with its own options: "error" ignoring case, "Warn" matching case, "a.b" as a regex, "ok" as a word
        let qs = [
            q("error"),
            Query { match_case: true, ..q("Warn") },
            Query { regex: true, match_case: true, ..q("a.b") },
            Query { whole_word: true, ..q("ok") },
        ];
        let m = Matcher::any(&qs).unwrap();
        let text = b"ERROR warn Warn axb a.b okay ok";
        let got: Vec<&[u8]> = m.matches_in(text, 0, 10).iter().map(|&(s, e)| &text[s as usize..e as usize]).collect();
        assert_eq!(got, [&b"ERROR"[..], b"Warn", b"axb", b"a.b", b"ok"]);
        assert!(Matcher::any(&[]).is_err());
        assert!(Matcher::any(&[Query { regex: true, ..q("(") }, q("x")]).is_err());
    }

    #[test]
    fn counting_and_replacing_inside_a_range() {
        let text = b"foo bar foo bar foo";
        let snap = fragmented(text);
        let m = Matcher::new(&q("foo")).unwrap();
        let c = |a, b| count_in(&m, &snap, a, b, &ctx()).positions;
        assert_eq!(c(0, 19), [(0, 3), (8, 11), (16, 19)]);
        // a match running out of the range isn't in it
        assert_eq!(c(1, 18), [(8, 11)]);
        let mut out = Vec::new();
        let n = m.replace_all_to(&snap, b"X", &mut out, &mut IndexBuilder::new(), Some((4, 19)), &ctx()).unwrap();
        assert_eq!((n, out.as_slice()), (2, &b"foo bar X bar X"[..]));
    }

    #[test]
    fn windows_find_what_the_whole_text_has() {
        // seams everywhere (tiny windows, and a tiny overlap in tests): the same matches as one search of it all
        let words = ["foo", "bar", "Foo", "é", "É", "\r\n", "\n", " ", "x", "aaaa", "\t", "foobar", "1.5", "日本", "\r"];
        let mut r = 0x2545_F491_4F6C_DD1Du64;
        let mut text = Vec::new();
        for _ in 0..4000 {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            text.extend_from_slice(words[(r % words.len() as u64) as usize].as_bytes());
        }
        let snap = fragmented(&text);
        let pats = [
            "foo", r"\bfoo\b", "^", "$", r"^\s*$", "x*", r"\b", "a+", "é", "o$", r"\w+$", r"^\w", "é|É", r"\s+", "(?s).",
            r"foo\s+bar", "[^a]{20,}", "foob|o", r"(?-u:\B)", r"(?-u:\b)", "ab+a|b",
        ];
        for pat in pats {
            for case in [true, false] {
                let m = Matcher::new(&Query { regex: true, match_case: case, ..q(pat) }).unwrap();
                let want = whole(&m, &text);
                for window in [1, 5, 64, 1000] {
                    let mut got = Vec::new();
                    m.each(&snap, 0, snap.len(), None, window, &mut |_, _, s, e| {
                        got.push((s, e));
                        true
                    });
                    assert_eq!(got.len(), want.len(), "{pat} (case {case}), window {window}");
                    assert_eq!(got, want, "{pat} (case {case}), window {window}");
                }
            }
        }
    }

    #[test]
    fn counting_in_parts_finds_what_one_search_does() {
        // parts searched side by side and joined: matches running from one part into the next ("aa" in a run of
        // a's), empty ones, whole words, ranges (Find in selection)
        let words = ["aa", "a", "aaaaaaa", "foo", "Foo", "é", "
", " ", "x", "ab", "
", "foofoo"];
        let mut r = 0x9E37_79B9_7F4A_7C15u64;
        let mut text = Vec::new();
        for _ in 0..3000 {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            text.extend_from_slice(words[(r % words.len() as u64) as usize].as_bytes());
        }
        let snap = fragmented(&text);
        let len = snap.len();
        let pats = [
            ("aa", false),
            ("aaa", false),
            ("a
a", false),
            ("é", false),
            ("foo", false),
            ("a+", true),
            ("x*", true),
            ("^", true),
            ("$", true),
            (r"foo", true),
            ("(?s).", true),
            ("(foo)+", true),
        ];
        for (pat, regex) in pats {
            for match_case in [false, true] {
                let m = Matcher::new(&Query { regex, match_case, ..q(pat) }).unwrap();
                let want = whole(&m, &text);
                for (a, b) in [(0, len), (1, len - 1), (len / 3, 2 * len / 3), (7, 3100)] {
                    let one = count_parts(&m, &snap, a, b, &ctx(), 1);
                    if (a, b) == (0, len) {
                        assert_eq!(one.positions, want, "{pat:?}");
                    }
                    for n in 2..=8 {
                        let f = count_parts(&m, &snap, a, b, &ctx(), n);
                        assert_eq!(f.positions, one.positions, "{pat:?} (case {match_case}) in {a}..{b}, {n} parts");
                        assert_eq!(f.count, one.count, "{pat:?} (case {match_case}) in {a}..{b}, {n} parts");
                    }
                }
            }
        }
    }

    #[test]
    fn counting_a_common_match_in_parts_keeps_the_first_ones() {
        // more matches than a part keeps: the count whole, the positions the first ones, in order, without a gap
        let text = b"x".repeat(2_500_000);
        let snap = Document::from_text(&text).snapshot();
        let m = Matcher::new(&q("x")).unwrap();
        for n in [1, 8] {
            let f = count_parts(&m, &snap, 0, text.len() as u64, &ctx(), n);
            assert_eq!(f.count, 2_500_000, "{n} parts");
            assert_eq!(f.positions.len(), MAX_POSITIONS, "{n} parts");
            assert!(f.positions.iter().enumerate().all(|(i, &p)| p == (i as u64, i as u64 + 1)), "{n} parts");
        }
    }

    #[test]
    fn counting_matches_that_cluster_keeps_all_their_positions() {
        // all of them in the first part, more than a part's share of the million: still every one (round-2 review)
        let mut text = b"x".repeat(400_000);
        text.extend(b".".repeat(7_600_000));
        let snap = Document::from_text(&text).snapshot();
        let m = Matcher::new(&q("x")).unwrap();
        let f = count_parts(&m, &snap, 0, text.len() as u64, &ctx(), 8);
        assert_eq!(f.count, 400_000);
        assert_eq!(f.positions.len(), 400_000);
        // ... and in a later part, after a few in the first
        let mut text = b"x.".repeat(10);
        text.extend(b".".repeat(1_500_000));
        text.extend(b"x".repeat(300_000));
        text.extend(b".".repeat(6_000_000));
        let snap = Document::from_text(&text).snapshot();
        let f = count_parts(&m, &snap, 0, text.len() as u64, &ctx(), 8);
        assert_eq!((f.count, f.positions.len()), (300_010, 300_010));
        assert!(f.positions.windows(2).all(|w| w[0].1 <= w[1].0));
    }

    /// The text with every match in `found` replaced, as Replace all would write it.
    fn replaced(m: &Matcher, text: &[u8], found: &[(u64, u64)], repl: &[u8]) -> Vec<u8> {
        let (mut out, mut at) = (Vec::new(), 0);
        for &(s, e) in found {
            out.extend_from_slice(&text[at..s as usize]);
            m.expand(text, s as usize, repl, &mut out);
            at = e as usize;
        }
        out.extend_from_slice(&text[at..]);
        out
    }

    #[test]
    fn long_matches_at_seams_and_the_ones_after_them() {
        // Strings longer than Find next's overlap (256 in tests): a match cut off by a window's end isn't a match at
        // all there, and a search going on from inside it finds the wrong ones after it (`", "`).
        let mut text = Vec::new();
        for i in 0..60 {
            text.extend_from_slice(format!("{{\"k\": \"{}\", \"n\": {i}}},\n", "x".repeat(i % 5 * 300)).as_bytes());
        }
        assert!(text.len() as u64 > ONE_WINDOW);
        let snap = fragmented(&text);
        for pat in [r#""[^"]*""#, r#"\{[^}]*\}"#, r#"(?s)"k".*?\}"#] {
            let m = Matcher::new(&Query { regex: true, ..q(pat) }).unwrap();
            let want = whole(&m, &text);
            // Count all and Replace all: exact while no match is longer than their overlap (1500 in tests)
            assert_eq!(count_all(&m, &snap, &ctx()).positions, want, "{pat}");
            let mut out = Vec::new();
            let n = m.replace_all_to(&snap, b"\"\"", &mut out, &mut IndexBuilder::new(), None, &ctx()).unwrap();
            assert_eq!(n, want.len() as u64);
            assert!(out == replaced(&m, &text, &want, b"\"\""), "{pat}");
        }
        // A document up to `ONE_WINDOW` is searched in one piece: a match of any length, and Find previous too.
        let mut small = b"{\"a\": \"".to_vec();
        small.extend(std::iter::repeat_n(b'x', 3000));
        small.extend_from_slice(b"\", \"b\": \"y\", \"c\": \"z\"}");
        assert!(small.len() as u64 <= ONE_WINDOW);
        let snap = fragmented(&small);
        let m = Matcher::new(&Query { regex: true, ..q(r#""[^"]*""#) }).unwrap();
        let want = whole(&m, &small);
        assert_eq!(count_all(&m, &snap, &ctx()).positions, want);
        assert_eq!(m.find_fwd(&snap, 0, snap.len(), None), want.first().copied());
        for caret in (0..=small.len() as u64).step_by(97).chain([small.len() as u64]) {
            let before = want.iter().copied().rfind(|&(_, e)| e <= caret);
            assert_eq!(m.find_back(&snap, 0, caret, None), before, "previous before {caret}");
        }
    }

    #[test]
    fn a_short_match_that_runs_past_the_overlap_is_found_from_its_start() {
        // "ab…a" starting in a window's overlap and ending past it: the window can't see it whole, but a "b" inside
        // it matches; the next window must search from where this window's part ends, not from that "b".
        let m = Matcher::new(&Query { regex: true, ..q("ab+a|b") }).unwrap();
        for at in 990..1020 {
            let mut text = vec![b'.'; at];
            text.extend_from_slice(b"abbbbba");
            text.extend(std::iter::repeat_n(b'.', 600));
            let snap = fragmented(&text);
            let mut got = Vec::new();
            // a window of 1000 with an overlap of 16 (the match is 7 long): in the overlap at 1000..1016
            m.windows(&snap, 0, snap.len(), None, (1000, 16), &mut |_, _, hit| {
                if let Hit::Match(s, e) = hit {
                    got.push((s, e));
                }
                true
            });
            assert_eq!(got, whole(&m, &text), "starting at {at}");
        }
    }

    #[test]
    fn replace_all_across_windows_is_one_replace_of_the_whole_text() {
        // (the text between matches is written from the window it was searched in)
        let mut text = Vec::new();
        for i in 0..2000 {
            text.extend_from_slice(format!("id={i} name=\"n{}\" {}\r\n", i % 13, "pad ".repeat(i % 5)).as_bytes());
        }
        let snap = fragmented(&text);
        for (pat, regex, repl) in [
            ("id=", false, "ID:"),
            ("pad", false, ""),
            (r"(\w+)=(\d+)", true, "$2<-$1"),
            (r#""[^"]*""#, true, "'q'"),
            ("^", true, "> "),
            (r"\s+$", true, ""),
            ("x*", true, "-"),
        ] {
            let m = Matcher::new(&Query { regex, match_case: true, ..q(pat) }).unwrap();
            let mut want = Vec::new();
            let mut at = 0;
            let found = whole(&m, &text);
            for &(s, e) in &found {
                want.extend_from_slice(&text[at..s as usize]);
                m.expand(&text, s as usize, repl.as_bytes(), &mut want);
                at = e as usize;
            }
            want.extend_from_slice(&text[at..]);
            let mut out = Vec::new();
            let mut idx = IndexBuilder::new();
            let n = m.replace_all_to(&snap, repl.as_bytes(), &mut out, &mut idx, None, &ctx()).unwrap();
            assert_eq!(n, found.len() as u64, "{pat}");
            assert!(out == want, "{pat}");
            assert_eq!(idx.newlines(), bytecount::count(&want, b'\n') as u64);
        }
    }

    #[test]
    fn long_matches_grow_the_window() {
        let mut text = b"begin ".to_vec();
        text.extend(std::iter::repeat_n(b'a', 300_000));
        text.extend_from_slice(b" end");
        let snap = fragmented(&text);
        let m = Matcher::new(&Query { regex: true, ..q("a+") }).unwrap();
        let mut got = Vec::new();
        m.each(&snap, 0, snap.len(), None, 1000, &mut |_, _, s, e| {
            got.push((s, e));
            true
        });
        assert_eq!(got, vec![(6, 300_006)]);
    }

    #[test]
    fn replace_all_with_groups() {
        let text = b"a=1, b=22\nc=333";
        let snap = fragmented(text);
        let m = Matcher::new(&Query { regex: true, ..q(r"(\w)=(\d+)") }).unwrap();
        let mut out = Vec::new();
        let mut idx = IndexBuilder::new();
        let n = m.replace_all_to(&snap, b"$2:$1", &mut out, &mut idx, None, &ctx()).unwrap();
        assert_eq!(n, 3);
        assert_eq!(out, b"1:a, 22:b\n333:c");
        assert_eq!(idx.newlines(), 1);
        // Empty matches: insert at every line start.
        let m = Matcher::new(&Query { regex: true, ..q("^") }).unwrap();
        let snap = Arc::new(Source::from_vec(b"x\ny\n".to_vec()));
        let mut b = Buffer::from_source(snap, 2);
        let snap = b.snapshot();
        let mut out = Vec::new();
        m.replace_all_to(&snap, b"> ", &mut out, &mut IndexBuilder::new(), None, &ctx()).unwrap();
        assert_eq!(out, b"> x\n> y\n> ");
    }

    /// Times ways of searching plain text ignoring case over a file (`SLATE_SEARCH_FILE`):
    /// `SLATE_SEARCH_FILE=<file> cargo test --release --lib search_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn search_speed() {
        let Some(p) = std::env::var_os("SLATE_SEARCH_FILE") else { return };
        let text = std::fs::read(p).unwrap();
        let time = |name: &str, f: &dyn Fn() -> usize| {
            let t = std::time::Instant::now();
            let n = f();
            println!("{name:40} {n:>9} in {:7.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        };
        for query in ["\"status\":\"refunded\"", "Wool socks", "Leave at the door", "refunded", "Atlanta"] {
            println!("-- {query}");
            let re = RegexBuilder::new(&regex::escape(query)).case_insensitive(true).build().unwrap();
            time("regex", &|| re.find_iter(&text).count());
            let m = Matcher::new(&Query { text: query.into(), ..Default::default() }).unwrap();
            let anchor = m.anchor_pays(&text);
            time(if anchor { "Matcher (run first)" } else { "Matcher (regex)" }, &|| {
                let (mut n, mut at) = (0, 0);
                while let Some((_, e)) = m.find_at(&text, at, anchor) {
                    n += 1;
                    at = e;
                }
                n
            });
            let src = Arc::new(Source::from_vec(text.clone()));
            let mut b = Buffer::from_source(src, 0);
            let snap = b.snapshot();
            // (a test build searches in small windows, `WINDOW`, too small to try the run first in: not the app's speed)
            time("count_all (test-sized windows)", &|| count_all(&m, &snap, &ctx()).count as usize);
        }
    }
}
