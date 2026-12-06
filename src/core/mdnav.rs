//! Markdown's outline for the structure panel (`crate::structure`, issue #20): its headings, `# Title` (up to six
//! `#`) and the underlined kind (a paragraph over `===`, level 1, or `---`, level 2), each with the section it heads.
//! Not headings: lines in fenced code (```` ``` ```` or `~~~`), indented code (four spaces), a YAML front matter
//! at the very start (`---` … `---`) and HTML comments. A `---` under a list item or a quote is a line, not an
//! underline. Read in one pass over the text's chunks, at most `LINE_HEAD` bytes of a line kept.

use crate::core::job::Ctx;
use crate::core::jsonnav::Chunked;

/// Headings kept at most: a text with more ends its outline there (`Outline::more`).
pub const HEADINGS_MAX: usize = 100_000;
/// A heading's text is cut to this many characters ("…").
pub(crate) const TEXT_MAX: usize = 200;
/// How much of a line is looked at: a heading's markers and its text are at its start.
const LINE_HEAD: usize = 1024;
/// How much of a paragraph's text is kept while it's read (enough for `TEXT_MAX` characters), in case an underline
/// makes it a heading.
const PARA_HEAD: usize = TEXT_MAX * 4;

#[derive(Clone, Debug, PartialEq)]
pub struct Heading {
    /// 1 to 6 (`#` to `######`; underlined with `===` 1, with `---` 2).
    pub level: u8,
    /// Where it starts: its line's start (an underlined one's paragraph's).
    pub start: u64,
    /// Where its section ends: at the next heading of its level or a higher one, else the text's end.
    pub end: u64,
    /// What it says (an underlined one's lines joined), without its `#`s.
    pub text: String,
    /// The heading it comes under (its index in `Outline::headings`), and which of that one's sub-headings it is (of
    /// the top level's, without one).
    pub parent: Option<usize>,
    pub index: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Outline {
    /// In the text's order.
    pub headings: Vec<Heading>,
    /// There were more than `HEADINGS_MAX`: the outline stops at the last one kept.
    pub more: bool,
}

impl Outline {
    /// The headings whose sections hold `pos`, outermost first (indexes): the last heading starting at or before it
    /// and the ones it comes under. Empty before the first heading.
    pub fn path_at(&self, pos: u64) -> Vec<usize> {
        let mut v = Vec::new();
        let mut at = self.headings.partition_point(|h| h.start <= pos).checked_sub(1);
        while let Some(i) = at {
            v.push(i);
            at = self.headings[i].parent;
        }
        v.reverse();
        v
    }
}

/// A read that panicked in a background job (the panic hook logged it) shows no headings.
impl crate::core::job::Failure for Outline {
    fn failure(_: &str) -> Self {
        Outline::default()
    }
}

/// Reads the outline of `src` (`ctx`: a background job's progress and cancel).
pub fn scan(src: &dyn Chunked, ctx: Option<&Ctx>) -> Outline {
    let total = src.total();
    let mut s = Scan::default();
    let mut head: Vec<u8> = Vec::with_capacity(LINE_HEAD);
    let (mut start, mut pos, mut cut, mut going) = (0u64, 0u64, false, true);
    src.chunked(0, total, &mut |c| {
        let mut rest = c;
        while !rest.is_empty() {
            let nl = memchr::memchr(b'\n', rest);
            let part = &rest[..nl.unwrap_or(rest.len())];
            if nl.is_some() && head.is_empty() {
                // (a whole line in this piece: read where it is)
                going = s.line(start, &part[..part.len().min(LINE_HEAD)], part.len() > LINE_HEAD);
            } else {
                let room = LINE_HEAD - head.len();
                cut |= part.len() > room;
                head.extend_from_slice(&part[..part.len().min(room)]);
                if nl.is_some() {
                    going = s.line(start, &head, cut);
                    head.clear();
                    cut = false;
                }
            }
            pos += part.len() as u64;
            rest = &rest[part.len()..];
            if nl.is_some() {
                pos += 1;
                start = pos;
                rest = &rest[1..];
                if !going {
                    return false;
                }
            }
        }
        if let Some(ctx) = ctx {
            ctx.set(pos);
            if ctx.cancelled() {
                going = false;
                return false;
            }
        }
        true
    });
    // (a last line without a line break)
    if going && start < total {
        s.line(start, &head, cut);
    }
    s.tree.finish(total)
}

/// The outline as it's read (`heading` each in the text's order, then `finish`): shared with HTML's (`htmlnav`).
#[derive(Default)]
pub(crate) struct Tree {
    out: Outline,
    /// The headings a new one may come under (index, level), outermost first.
    open: Vec<(usize, u8)>,
    /// How many sub-headings each heading has so far, and the top level.
    kids: Vec<u64>,
    top: u64,
}

impl Tree {
    /// A heading: it ends the sections of the open ones of its level or a lower one. False: there are enough.
    pub(crate) fn heading(&mut self, level: u8, start: u64, text: String) -> bool {
        if self.out.headings.len() >= HEADINGS_MAX {
            self.out.more = true;
            return false;
        }
        while let Some(&(j, l)) = self.open.last() {
            if l < level {
                break;
            }
            self.out.headings[j].end = start;
            self.open.pop();
        }
        let parent = self.open.last().map(|&(j, _)| j);
        let count = match parent {
            Some(p) => &mut self.kids[p],
            None => &mut self.top,
        };
        let index = *count;
        *count += 1;
        let i = self.out.headings.len();
        self.out.headings.push(Heading { level, start, end: start, text, parent, index });
        self.kids.push(0);
        self.open.push((i, level));
        true
    }

    /// The outline, the sections still open ending at `total`.
    pub(crate) fn finish(mut self, total: u64) -> Outline {
        for (i, _) in self.open {
            self.out.headings[i].end = total;
        }
        self.out
    }
}

#[derive(Default)]
struct Scan {
    tree: Tree,
    /// A line was read (the first may open a front matter).
    seen: bool,
    /// In a YAML front matter, an HTML comment, fenced code (its fence's character and length).
    front: bool,
    comment: bool,
    fence: Option<(u8, usize)>,
    /// The paragraph being read (an underline under it makes it a heading): where it starts, its first `PARA_HEAD`
    /// bytes (its lines joined by spaces) and whether there was more.
    para: Option<u64>,
    para_text: Vec<u8>,
    para_more: bool,
}

impl Scan {
    /// One line: where it starts, its first `LINE_HEAD` bytes without the line break, whether it was longer.
    fn line(&mut self, start: u64, raw: &[u8], cut: bool) -> bool {
        let s = if cut { raw } else { raw.strip_suffix(b"\r").unwrap_or(raw) };
        let words = trim(s);
        if !std::mem::replace(&mut self.seen, true) && words == b"---" {
            self.front = true;
            return true;
        }
        if self.front {
            self.front = !(words == b"---" || words == b"...");
            return true;
        }
        if self.comment {
            self.comment = !contains(s, b"-->");
            return true;
        }
        let (indent, at) = indent_of(s);
        let t = &s[at..];
        if let Some((c, n)) = self.fence {
            if indent < 4 && closes(t, c, n) {
                self.fence = None;
            }
            return true;
        }
        if indent < 4 {
            if let Some(f) = fence_opens(t) {
                (self.fence, self.para) = (Some(f), None);
                return true;
            }
            if let Some((level, text)) = atx(t) {
                self.para = None;
                let text = text_of(text, cut);
                return self.tree.heading(level, start, text);
            }
            if let Some(level) = underline(t)
                && let Some(from) = self.para.take()
            {
                let text = text_of(&self.para_text, self.para_more);
                return self.tree.heading(level, from, text);
            }
            if t.starts_with(b"<!--") {
                self.comment = !contains(&t[4..], b"-->");
                self.para = None;
                return true;
            }
            if starts_block(t) {
                self.para = None;
                return true;
            }
        }
        if words.is_empty() {
            self.para = None;
            return true;
        }
        match self.para {
            Some(_) if self.para_text.len() < PARA_HEAD => {
                self.para_text.push(b' ');
                self.para_add(words, cut);
            }
            Some(_) => self.para_more = true,
            // (indented code)
            None if indent >= 4 => {}
            None => {
                (self.para, self.para_more) = (Some(start), false);
                self.para_text.clear();
                self.para_add(words, cut);
            }
        }
        true
    }

    /// A paragraph line's words (`cut`: the line was longer) added to its text, as much as `PARA_HEAD` leaves room
    /// for, on a character's start.
    fn para_add(&mut self, words: &[u8], cut: bool) {
        let mut k = words.len().min(PARA_HEAD.saturating_sub(self.para_text.len()));
        while k > 0 && k < words.len() && words[k] & 0xC0 == 0x80 {
            k -= 1;
        }
        self.para_text.extend_from_slice(&words[..k]);
        self.para_more |= cut || k < words.len();
    }
}

fn trim(b: &[u8]) -> &[u8] {
    let a = b.iter().position(|c| !c.is_ascii_whitespace()).unwrap_or(b.len());
    let e = b.iter().rposition(|c| !c.is_ascii_whitespace()).map_or(a, |k| k + 1);
    &b[a..e.max(a)]
}

fn contains(b: &[u8], what: &[u8]) -> bool {
    b.windows(what.len()).any(|w| w == what)
}

/// Columns of indentation (a tab goes on to the next multiple of 4) and the bytes they take.
fn indent_of(s: &[u8]) -> (usize, usize) {
    let mut col = 0;
    for (k, &b) in s.iter().enumerate() {
        match b {
            b' ' => col += 1,
            b'\t' => col += 4 - col % 4,
            _ => return (col, k),
        }
    }
    (col, s.len())
}

/// `# Title`, `## Title ##`: its level and text (a `#` sequence at the end, after a space, isn't part of it).
fn atx(t: &[u8]) -> Option<(u8, &[u8])> {
    let n = t.iter().take_while(|&&b| b == b'#').count();
    if !(1..=6).contains(&n) || t.get(n).is_some_and(|&b| b != b' ' && b != b'\t') {
        return None;
    }
    let mut text = trim(&t[n..]);
    let k = text.iter().rev().take_while(|&&b| b == b'#').count();
    if k == text.len() {
        text = &[];
    } else if k > 0 && matches!(text[text.len() - k - 1], b' ' | b'\t') {
        text = trim(&text[..text.len() - k]);
    }
    Some((n as u8, text))
}

/// `===` (level 1) or `---` (level 2) under a paragraph.
fn underline(t: &[u8]) -> Option<u8> {
    let t = trim(t);
    let c = *t.first()?;
    ((c == b'=' || c == b'-') && t.iter().all(|&b| b == c)).then_some(if c == b'=' { 1 } else { 2 })
}

/// A code fence (three or more ``` ` ``` or `~`; a backtick fence's info string has no backticks): its character
/// and length.
fn fence_opens(t: &[u8]) -> Option<(u8, usize)> {
    let c = *t.first()?;
    if c != b'`' && c != b'~' {
        return None;
    }
    let n = t.iter().take_while(|&&b| b == c).count();
    (n >= 3 && !(c == b'`' && t[n..].contains(&b'`'))).then_some((c, n))
}

/// A fence closing one opened with `n` of `c`: at least as many, and nothing after them.
fn closes(t: &[u8], c: u8, n: usize) -> bool {
    let k = t.iter().take_while(|&&b| b == c).count();
    k >= n && trim(&t[k..]).is_empty()
}

/// A line that ends a paragraph and can't be one: a quote, a list item, a thematic break (`***`, `- - -`).
fn starts_block(t: &[u8]) -> bool {
    let gap = |k: usize| t.get(k).is_none_or(|&b| b == b' ' || b == b'\t');
    match t.first() {
        Some(b'>') => true,
        Some(b'-' | b'*' | b'+') if gap(1) => true,
        Some(b'0'..=b'9') => {
            let d = t.iter().take_while(|b| b.is_ascii_digit()).count();
            d <= 9 && matches!(t.get(d), Some(b'.' | b')')) && gap(d + 1)
        }
        Some(&c @ (b'*' | b'-' | b'_')) => {
            let t = trim(t);
            t.iter().all(|&b| b == c || b == b' ' || b == b'\t') && t.iter().filter(|&&b| b == c).count() >= 3
        }
        _ => false,
    }
}

/// A heading's text from its bytes (a line cut at `LINE_HEAD`: without a character cut in two, and "…").
pub(crate) fn text_of(b: &[u8], cut: bool) -> String {
    let b = match std::str::from_utf8(b) {
        Err(e) if cut && e.error_len().is_none() => &b[..e.valid_up_to()],
        _ => b,
    };
    let mut s = String::from_utf8_lossy(b).into_owned();
    if cut {
        s.push('…');
    }
    clip(s)
}

pub(crate) fn clip(s: String) -> String {
    match s.char_indices().nth(TEXT_MAX) {
        Some((k, _)) => format!("{}…", s[..k].trim_end()),
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::document::Document;

    fn outline(text: &str) -> Outline {
        scan(&Document::from_text(text.as_bytes()), None)
    }

    /// Each heading as `level text start..end ^parent`.
    fn heads(text: &str) -> Vec<String> {
        outline(text)
            .headings
            .iter()
            .map(|h| format!("{} {} {}..{} ^{:?}", h.level, h.text, h.start, h.end, h.parent))
            .collect()
    }

    #[test]
    fn hashes_and_underlines_make_headings() {
        let t = "# Intro\ntext\n## Install ##\nmore\n\nUsage\n-----\nTitle\n=====\n";
        assert_eq!(
            heads(t),
            [
                "1 Intro 0..45 ^None",
                "2 Install 13..33 ^Some(0)",
                "2 Usage 33..45 ^Some(0)",
                "1 Title 45..57 ^None"
            ]
        );
        // (the section of the last one ends at the text's end; a paragraph of two lines underlined is one heading)
        assert_eq!(heads("one\ntwo\n==="), ["1 one two 0..11 ^None"]);
        // a `#` without a space after it, seven of them, or four spaces before them: not a heading
        assert!(heads("#tag\n####### seven\n    # code\n").is_empty());
        assert_eq!(heads("#\n## #\n### a # b ###"), ["1  0..20 ^None", "2  2..20 ^Some(0)", "3 a # b 7..20 ^Some(1)"]);
    }

    #[test]
    fn code_front_matter_lists_and_comments_are_passed_over() {
        let t = "---\ntitle: x\n---\n# A\n```sh\n# not\n```\n~~~\n## not\n~~~~\n- item\n---\n<!--\n# not\n-->\n> quote\n---\n## B";
        assert_eq!(outline(t).headings.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(), ["A", "B"]);
        // a fence closes only with as many of its own character, or more
        assert_eq!(heads("````\n```\n# no\n````\n# yes").len(), 1);
        // Windows line breaks
        assert_eq!(heads("Top\r\n===\r\n## Sub\r\n"), ["1 Top 0..18 ^None", "2 Sub 10..18 ^Some(0)"]);
    }

    #[test]
    fn the_path_is_the_headings_around_a_place() {
        let o = outline("before\n# A\n## B\n### C\ntext\n## D\n# E\n");
        let names = |p: Vec<usize>| p.into_iter().map(|i| o.headings[i].text.clone()).collect::<Vec<_>>();
        assert!(o.path_at(0).is_empty());
        assert_eq!(names(o.path_at(23)), ["A", "B", "C"]);
        assert_eq!(names(o.path_at(28)), ["A", "D"]);
        assert_eq!(names(o.path_at(1000)), ["E"]);
        assert_eq!(o.headings.iter().map(|h| h.index).collect::<Vec<_>>(), [0, 0, 0, 1, 1]);
    }

    #[test]
    fn a_long_heading_is_cut() {
        let long = "é".repeat(5000);
        let h = &outline(&format!("# {long}\n## next")).headings;
        assert_eq!(h.len(), 2);
        assert!(h[0].text.ends_with('…') && h[0].text.chars().count() <= TEXT_MAX + 1, "{}", h[0].text.len());
        assert_eq!(h[1].text, "next");
        // an underlined paragraph of many lines: its start, cut on a character
        let lines = vec!["éé ".repeat(30); 20].join("\n");
        let h = &outline(&format!("{lines}\n===\n")).headings;
        assert_eq!(h.len(), 1);
        assert!(h[0].text.starts_with("éé éé") && h[0].text.ends_with('…') && h[0].text.chars().count() == TEXT_MAX + 1);
        assert!(!h[0].text.contains('\u{FFFD}'));
    }

    /// The text in pieces of `n` bytes, as a document's chunks come.
    struct Pieces<'a>(&'a [u8], usize);

    impl Chunked for Pieces<'_> {
        fn total(&self) -> u64 {
            self.0.len() as u64
        }
        fn chunked(&self, a: u64, b: u64, f: &mut dyn FnMut(&[u8]) -> bool) -> bool {
            self.0[a as usize..b as usize].chunks(self.1).all(f)
        }
    }

    #[test]
    fn pieces_read_as_the_whole() {
        let long = "x".repeat(LINE_HEAD + 10);
        let t = format!("---\na: b\n---\n# A\r\npara\n{long}\n===\n```\n# no\n```\n## B {long}\n### C\nend");
        let whole = outline(&t);
        assert_eq!(whole.headings.len(), 4);
        for n in [1, 2, 3, 7, 64, LINE_HEAD - 1, LINE_HEAD + 1] {
            assert_eq!(scan(&Pieces(t.as_bytes(), n), None).headings, whole.headings, "pieces of {n}");
        }
    }
}
