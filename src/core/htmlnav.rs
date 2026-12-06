//! HTML's outline for the structure panel (`crate::structure`; discussion #2: a 13 MB page navigated by its headings):
//! its headings, `<h1>` to `<h6>`, each with the section it heads, in the same tree as Markdown's (`mdnav::Outline`).
//! A heading's text is what's between its tags, the tags inside it left out (a space where one was) and the common
//! entities read (`&amp;`, `&#39;`, `&nbsp;`…). Not looked at: comments, declarations (`<!DOCTYPE …>`) and what's
//! inside `<script>`, `<style>`, `<textarea>` and `<title>` (their text isn't markup). A heading that isn't closed
//! ends at the next one or at the text's end. Read in one pass over the text's chunks.

use crate::core::job::Ctx;
use crate::core::jsonnav::Chunked;
use crate::core::mdnav::{self, Outline, Tree};

/// How much of a heading's text is kept while it's read: enough for `mdnav::TEXT_MAX` characters, entities and all.
const TEXT_HEAD: usize = mdnav::TEXT_MAX * 8;
/// A tag name's bytes kept (the longest looked for is "textarea").
const NAME_MAX: usize = 8;
/// The elements whose text isn't markup: the end tag that ends each.
const RAW: [(&[u8], &[u8]); 4] =
    [(b"script", b"</script"), (b"style", b"</style"), (b"textarea", b"</textarea"), (b"title", b"</title")];

#[derive(Clone, Copy, PartialEq, Debug)]
enum St {
    Text,
    /// Just after `<`.
    Open,
    /// A tag's name (`close`: after `</`).
    Name { close: bool },
    /// The rest of a tag, to its `>` (in quotes: the quote that ends them).
    Attrs { quote: u8 },
    /// After `<!`: a comment if `--` follows (`dashes` seen), else a declaration, to its `>`.
    Bang { dashes: u8 },
    /// In a comment: how many `-` came just before (`-->` ends it).
    Comment { dashes: u8 },
    /// In a raw text element: how much of its end tag (`raw_end`) is matched.
    Raw { matched: usize },
}

struct Scan {
    tree: Tree,
    st: St,
    /// Where the tag being read starts (its `<`).
    tag_at: u64,
    name: [u8; NAME_MAX],
    name_len: usize,
    /// The tag being read opens a raw text element: its end tag, once the tag ends.
    raw_next: Option<&'static [u8]>,
    raw_end: &'static [u8],
    /// The heading being read: its level and where it starts; its text so far, and whether there was more.
    heading: Option<(u8, u64)>,
    text: Vec<u8>,
    more: bool,
    going: bool,
}

/// Reads the outline of `src` (`ctx`: a background job's progress and cancel).
pub fn scan(src: &dyn Chunked, ctx: Option<&Ctx>) -> Outline {
    let total = src.total();
    let mut s = Scan {
        tree: Tree::default(),
        st: St::Text,
        tag_at: 0,
        name: [0; NAME_MAX],
        name_len: 0,
        raw_next: None,
        raw_end: b"",
        heading: None,
        text: Vec::new(),
        more: false,
        going: true,
    };
    let mut pos = 0u64;
    src.chunked(0, total, &mut |c| {
        s.feed(pos, c);
        pos += c.len() as u64;
        if let Some(ctx) = ctx {
            ctx.set(pos);
            if ctx.cancelled() {
                s.going = false;
            }
        }
        s.going
    });
    if s.going {
        s.end_heading();
    }
    s.tree.finish(total)
}

impl Scan {
    /// The next piece of the text, `base` its first byte's offset.
    fn feed(&mut self, base: u64, c: &[u8]) {
        let mut i = 0;
        while i < c.len() && self.going {
            match self.st {
                St::Text => match memchr::memchr(b'<', &c[i..]) {
                    Some(k) => {
                        self.keep(&c[i..i + k]);
                        self.tag_at = base + (i + k) as u64;
                        self.st = St::Open;
                        i += k + 1;
                    }
                    None => {
                        self.keep(&c[i..]);
                        i = c.len();
                    }
                },
                St::Open => match c[i] {
                    b'/' => {
                        self.name_len = 0;
                        self.st = St::Name { close: true };
                        i += 1;
                    }
                    b'!' => {
                        self.st = St::Bang { dashes: 0 };
                        i += 1;
                    }
                    b if b.is_ascii_alphabetic() => {
                        self.name_len = 0;
                        self.st = St::Name { close: false };
                    }
                    // (not a tag: "a < b", read as text)
                    _ => {
                        self.keep(b"<");
                        self.st = St::Text;
                    }
                },
                St::Name { close } => {
                    let b = c[i];
                    if b.is_ascii_alphanumeric() || b == b'-' || b == b':' {
                        if self.name_len < NAME_MAX {
                            self.name[self.name_len] = b.to_ascii_lowercase();
                        }
                        self.name_len = self.name_len.saturating_add(1);
                        i += 1;
                    } else {
                        self.tag(close);
                        self.st = St::Attrs { quote: 0 };
                    }
                }
                St::Attrs { quote: 0 } => match memchr::memchr3(b'>', b'"', b'\'', &c[i..]) {
                    Some(k) => {
                        let b = c[i + k];
                        i += k + 1;
                        if b == b'>' {
                            self.st = match self.raw_next.take() {
                                Some(end) => {
                                    self.raw_end = end;
                                    St::Raw { matched: 0 }
                                }
                                None => St::Text,
                            };
                        } else {
                            self.st = St::Attrs { quote: b };
                        }
                    }
                    None => i = c.len(),
                },
                St::Attrs { quote } => match memchr::memchr(quote, &c[i..]) {
                    Some(k) => {
                        i += k + 1;
                        self.st = St::Attrs { quote: 0 };
                    }
                    None => i = c.len(),
                },
                St::Bang { dashes } => {
                    if c[i] == b'-' && dashes < 2 {
                        i += 1;
                        self.st = if dashes == 1 { St::Comment { dashes: 0 } } else { St::Bang { dashes: 1 } };
                    } else {
                        // (a declaration, `<!DOCTYPE html>`, or `<!-x`: to its `>`)
                        self.st = St::Attrs { quote: 0 };
                    }
                }
                St::Comment { dashes } => match memchr::memchr2(b'-', b'>', &c[i..]) {
                    Some(k) => {
                        let b = c[i + k];
                        let before = if k == 0 { dashes } else { 0 };
                        i += k + 1;
                        self.st = match b {
                            b'>' if before >= 2 => St::Text,
                            b'>' => St::Comment { dashes: 0 },
                            _ => St::Comment { dashes: before.saturating_add(1) },
                        };
                    }
                    None => i = c.len(),
                },
                St::Raw { matched: 0 } => match memchr::memchr(b'<', &c[i..]) {
                    Some(k) => {
                        i += k + 1;
                        self.st = St::Raw { matched: 1 };
                    }
                    None => i = c.len(),
                },
                St::Raw { matched } => {
                    let b = c[i].to_ascii_lowercase();
                    if b == self.raw_end[matched] {
                        i += 1;
                        if matched + 1 == self.raw_end.len() {
                            // (the end tag: on to its `>`)
                            self.st = St::Attrs { quote: 0 };
                        } else {
                            self.st = St::Raw { matched: matched + 1 };
                        }
                    } else {
                        // (`<` here starts another try; anything else, back to looking for one)
                        if b == b'<' {
                            i += 1;
                            self.st = St::Raw { matched: 1 };
                        } else {
                            self.st = St::Raw { matched: 0 };
                        }
                    }
                }
            }
        }
    }

    /// A tag's name was read: what it does.
    fn tag(&mut self, close: bool) {
        let (buf, len) = (self.name, self.name_len.min(NAME_MAX));
        let name = &buf[..len];
        let level = match name {
            [b'h', d @ b'1'..=b'6'] if self.name_len == 2 => Some(d - b'0'),
            _ => None,
        };
        match (level, close) {
            (Some(level), false) => {
                self.end_heading();
                self.heading = Some((level, self.tag_at));
                self.text.clear();
                self.more = false;
            }
            (Some(_), true) => self.end_heading(),
            (None, _) => {
                // (a tag inside a heading parts words: "One<br>Two")
                if self.heading.is_some() {
                    self.keep(b" ");
                }
                if !close && self.name_len <= NAME_MAX {
                    self.raw_next = RAW.iter().find(|(n, _)| *n == name).map(|(_, end)| *end);
                }
            }
        }
    }

    /// Text inside a heading is kept (up to `TEXT_HEAD` bytes).
    fn keep(&mut self, b: &[u8]) {
        if self.heading.is_none() || b.is_empty() {
            return;
        }
        let room = TEXT_HEAD.saturating_sub(self.text.len());
        if b.len() > room {
            self.more = true;
        }
        self.text.extend_from_slice(&b[..b.len().min(room)]);
    }

    /// The heading being read, if any, goes into the outline.
    fn end_heading(&mut self) {
        let Some((level, start)) = self.heading.take() else { return };
        let mut words = decode(&self.text).split_whitespace().collect::<Vec<_>>().join(" ");
        if self.more {
            words.push('…');
        }
        if words.is_empty() {
            words = format!("(<h{level}> without text)");
        }
        if !self.tree.heading(level, start, mdnav::clip(words)) {
            self.going = false;
        }
    }
}

/// A heading's bytes as text, the common entities read: `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, `&nbsp;`, a few
/// quotes and dashes, and numbered ones (`&#39;`, `&#x2014;`). Others stay as they are.
fn decode(b: &[u8]) -> String {
    // (a character cut in two at `TEXT_HEAD`: left out)
    let b = match std::str::from_utf8(b) {
        Err(e) if e.error_len().is_none() => &b[..e.valid_up_to()],
        _ => b,
    };
    let s = String::from_utf8_lossy(b);
    if !s.contains('&') {
        return s.into_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = &*s;
    while let Some(k) = rest.find('&') {
        out.push_str(&rest[..k]);
        rest = &rest[k..];
        let end = rest[1..].find(|c: char| c == ';' || c == '&' || c.is_whitespace()).map(|e| e + 1);
        let named = match end {
            Some(e) if rest.as_bytes()[e] == b';' => Some((&rest[1..e], e + 1)),
            _ => None,
        };
        let ch = named.and_then(|(name, len)| entity(name).map(|c| (c, len)));
        match ch {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    if let Some(num) = name.strip_prefix('#') {
        let n = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(n).filter(|c| !c.is_control() || c.is_whitespace());
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "middot" => '·',
        "bull" => '•',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outline(t: &str) -> Outline {
        scan(&crate::core::document::Document::from_text(t.as_bytes()), None)
    }

    fn heads(t: &str) -> Vec<(u8, String, Option<usize>)> {
        outline(t).headings.into_iter().map(|h| (h.level, h.text, h.parent)).collect()
    }

    #[test]
    fn headings_and_their_sections() {
        let t = "<html><head><title><h1>not this</h1></title></head><body>\n<h1 class=\"big\">Guide</h1>\n<p>x</p>\n\
                 <H2>Install <em>it</em></H2>\n<h3>On Windows</h3>\n<h2 id='use'>Use &amp; enjoy</h2>\n</body>";
        assert_eq!(
            heads(t),
            vec![
                (1, "Guide".into(), None),
                (2, "Install it".into(), Some(0)),
                (3, "On Windows".into(), Some(1)),
                (2, "Use & enjoy".into(), Some(0)),
            ]
        );
        let o = outline(t);
        assert_eq!(o.headings[0].start as usize, t.find("<h1 class").unwrap());
        assert_eq!(o.headings[1].end as usize, t.find("<h2 id").unwrap());
        assert_eq!(o.headings[0].end as usize, t.len());
    }

    #[test]
    fn not_in_comments_scripts_styles_or_attributes() {
        let t = "<!-- <h1>old</h1> --><!DOCTYPE html><script>if (a<b) document.write('<h2>x</h2>')</script>\
                 <style>h1 { color: red }</style><a title=\"<h1>tip</h1>\">link</a><textarea><h3>typed</h3></textarea>\
                 <h4>Real</h4><header>no</header><hr><h7>no</h7>";
        assert_eq!(heads(t), vec![(4, "Real".into(), None)]);
    }

    #[test]
    fn odd_headings() {
        // (not closed: ends at the next one; text over lines and tags; entities; empty)
        assert_eq!(
            heads("<h2>One<br>Two\n  three<h2>&quot;Q&quot; &#8212; &#x41;&nbsp;b &unknown; a&b</h2><h3></h3>"),
            vec![
                (2, "One Two three".into(), None),
                (2, "\"Q\" — A b &unknown; a&b".into(), None),
                (3, "(<h3> without text)".into(), Some(1)),
            ]
        );
        let long = format!("<h1>{}</h1>", "word ".repeat(400));
        let h = &heads(&long)[0].1;
        assert!(h.ends_with('…') && h.chars().count() <= mdnav::TEXT_MAX + 1, "{h}");
        assert_eq!(heads("a < b <h1>x</h1> c > d"), vec![(1, "x".into(), None)]);
    }

    /// Read in pieces of any size, the outline is the one read whole (a tag, an entity or a comment's end cut in two).
    #[test]
    fn pieces_read_as_the_whole() {
        struct Pieces<'a>(&'a [u8], usize);
        impl Chunked for Pieces<'_> {
            fn total(&self) -> u64 {
                self.0.len() as u64
            }
            fn chunked(&self, a: u64, b: u64, f: &mut dyn FnMut(&[u8]) -> bool) -> bool {
                self.0[a as usize..b as usize].chunks(self.1).all(f)
            }
        }
        let t = "<!-- a -- b --><H1 a=\"x>y\">One &amp; <b>two</b></h1><script>x='</scr'+'ipt>'</script>\
                 <h2>Three</h2><!----><style>p{}</style><h3>Four&#8230;</h3>";
        let whole = outline(t).headings;
        assert_eq!(whole.len(), 3);
        for n in 1..=9 {
            assert_eq!(scan(&Pieces(t.as_bytes(), n), None).headings, whole, "pieces of {n}");
        }
    }
}
