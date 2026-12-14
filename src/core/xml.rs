//! Streaming XML tools: pretty-print, minify and check documents of any size in one pass, like `json.rs` (output
//! goes to a writer, e.g. a temp file). Memory holds only the names of the open elements and at most 1 MiB of
//! whitespace waiting to be written or dropped.
//!
//! Formatting never changes text: markup that only whitespace separates from the markup before it goes on its own
//! line (that whitespace is dropped), while text with content and CDATA are written exactly as they are with
//! nothing added next to them, so `<p>Hello <b>world</b>!</p>` stays as it is. Whitespace is kept where it may
//! mean something: an element holding only whitespace (`<w:t> </w:t>`), a space between elements on one line
//! (`<b>big</b> <i>world</i>`), and everything inside `xml:space="preserve"`. Tags are tidied up
//! (`<a  x = "1" />` becomes `<a x="1"/>`); comments, CDATA, processing instructions and the DOCTYPE are copied
//! as they are. Several top-level elements are accepted when formatting, not when checking. Besides the tags
//! matching, the check catches `]]>` in text, `--` in comments and entities nothing defines (without a DOCTYPE
//! only the five predefined ones exist), that every character is one XML allows (UTF-8, no control characters but
//! tab, line feed and carriage return, not U+FFFE or U+FFFF: `run` looks on another thread meanwhile,
//! `json::beside_chars`; character references here) and the `<?xml ...?>` declaration only at the very start.
//! Formatting only lays out what's there and lets those pass.

use std::io::{self, Write};

use super::buffer::Snapshot;
use super::job::Ctx;
use super::json::Mode;
use super::source::IndexBuilder;
use super::text::{BadChar, xml_char};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XmlError {
    pub offset: u64,
    pub msg: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XmlStats {
    pub elements: u64,
    pub max_depth: usize,
    /// Number of top-level elements (more than one is only accepted when formatting).
    pub roots: u64,
}

/// Where we are in a reference: `&name;`, `&#123;` or `&#x1F;`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ref {
    Start,
    Name,
    Hash,
    Dec,
    X,
    Hex,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    /// Between markup.
    Text,
    /// In a reference, in text (`quote` 0) or in an attribute value.
    Ref { quote: u8, r: Ref },
    /// After `<`.
    Lt,
    /// After `<!`.
    Bang,
    /// Matching the rest of `<!--`, `<![CDATA[` or `<!DOCTYPE`.
    Word { word: &'static [u8], i: u8 },
    /// In a comment, CDATA section or processing instruction, until `end` (`-->`, `]]>`, `?>`); `run` = how many
    /// of the `-`, `]` or `?` before its `>` were just seen. `dtd`: inside the DOCTYPE.
    Body { end: &'static [u8], run: u8, dtd: bool },
    /// The name a processing instruction starts with (`<?xml`, `<?xml-stylesheet`), `n` bytes of it so far.
    PiName { n: u8 },
    /// In the DOCTYPE: `subset` = inside `[...]`, `quote` = the open quote (0 if none), `lt` = how much of `<!--`
    /// or `<?` was just seen in the subset.
    Doctype { subset: bool, quote: u8, lt: u8 },
    StartName,
    /// In a start tag after the name or an attribute; `space` = whitespace seen since.
    InTag { space: bool },
    /// After `/` in a start tag.
    Slash,
    AttrName,
    /// After an attribute name, before `=`.
    Eq,
    /// After `=`, before the quote.
    Quote,
    Value { quote: u8 },
    EndName,
    /// After the name in an end tag, before `>`.
    EndGt,
}

pub struct Formatter<'w> {
    mode: Mode,
    st: St,
    /// The names of the open elements, one after another.
    names: Vec<u8>,
    /// For each open element: where its name starts in `names` and the offset of its start tag.
    stack: Vec<(usize, u64)>,
    /// The attribute names of the current start tag, each after a 0 byte (to find duplicates).
    attrs: Vec<u8>,
    /// Where the current attribute name starts in `attrs`.
    attr: usize,
    /// How many attribute names the tag has had so far, and past `ATTRS_COMPARED` their hashes: a name is compared
    /// with the earlier ones only when its hash is one of theirs (comparing each with all before it took ~10^11 steps
    /// for a tag of 200,000, Cancel unheard). A tag with a few is compared directly (hashing every attribute made
    /// Check of a 197 MB file 7% slower).
    attr_count: usize,
    attr_hashes: std::collections::HashSet<u64>,
    /// The name in the current end tag.
    end: Vec<u8>,
    /// Whitespace since the last markup, held back until we know whether it belongs to text (dropped if markup
    /// follows; a run longer than `MAX_WS` is kept as text).
    ws: Vec<u8>,
    /// Text (other than whitespace) or CDATA was written since the last markup.
    text: bool,
    /// The last markup was a start tag (so an end tag right after it stays next to it: `<a></a>`).
    open: bool,
    /// The last markup was an end tag or an empty-element tag (`</b> <i>`: the space between belongs to the text).
    closed: bool,
    /// Something was written (the first markup needs no line break before it).
    any: bool,
    /// The depth of the outermost open element that has text in it: no line breaks are added inside it, so mixed
    /// content like `<p>Hello <b>x</b></p>` stays as it is (usize::MAX: none). Elements with
    /// `xml:space="preserve"` count as having text.
    mixed: usize,
    /// The current start tag has `xml:space="preserve"`; `space`: the current attribute is `xml:space` and `value`
    /// collects its value.
    preserve: bool,
    space: bool,
    value: Vec<u8>,
    /// The name in the current entity reference (it must be one of the five predefined ones without a DOCTYPE).
    ref_name: Vec<u8>,
    /// The value of the current character reference (`&#169;`), stopping past the last Unicode character.
    ref_val: u32,
    /// The start of the current processing instruction's name.
    pi_name: [u8; 4],
    /// A DOCTYPE came first (it may declare other entities).
    doctype: bool,
    /// How many `]` the text seen last ended with (`]]>` is not allowed in text).
    brackets: u8,
    /// Offsets of the `<` of the current markup, of the current attribute name, of the current `&` and of the `--`
    /// that must end the current comment.
    mark: u64,
    name_at: u64,
    ref_at: u64,
    dash_at: u64,
    /// The line ending, then the indentation unit `MAX_INDENT` times: a line break and its indentation are a slice of
    /// it (`newline`), one copy, not one for each level.
    nl: Vec<u8>,
    unit: usize,
    eol: Vec<u8>,
    out: Vec<u8>,
    w: Option<&'w mut dyn Write>,
    idx: Option<&'w mut IndexBuilder>,
    stats: XmlStats,
    pos: u64,
    io_err: Option<io::Error>,
}

const BAD_BANG: &str = "Expected <!--, <![CDATA[ or <!DOCTYPE";
/// Check: bytes that aren't UTF-8.
pub const NOT_UTF8: &str =
    "Bytes that aren't UTF-8 text (if the file is in another encoding, reopen it in that one: Format \u{2192} Encoding)";
/// Check: an XML declaration that isn't at the very start.
const LATE_DECLARATION: &str = "The XML declaration (<?xml ...?>) can only be at the very start of the file";
const MAX_WS: usize = 1 << 20;
/// A tag's or attribute's name longer than this stops Check and Format: they keep the names of the open elements and
/// the tag's attributes, and a "name" of hundreds of MB (in a file made for it) would be copied into memory.
const NAME_MAX: usize = 64 << 10;
const NAME_TOO_LONG: &str = "A tag or attribute name longer than 64 KB (Slate stops here)";
/// A tag's attribute names compared with each other directly up to this many; past it, by their hashes first.
const ATTRS_COMPARED: usize = 16;
/// Deeper elements aren't indented any further, so absurdly deep input can't turn into gigabytes of spaces.
const MAX_INDENT: usize = 100;

/// What Check says about a character it stopped at.
fn bad_char(bad: BadChar) -> String {
    match bad {
        BadChar::NotUtf8 => NOT_UTF8.into(),
        BadChar::NotXml(c) => format!("A character XML doesn't allow (U+{:04X})", c as u32),
    }
}

fn err(offset: u64, msg: impl Into<String>) -> XmlError {
    XmlError { offset, msg: msg.into() }
}

fn describe(b: u8) -> String {
    match b {
        b'"' => "'\"'".into(),
        _ if b.is_ascii_graphic() => format!("\"{}\"", b as char),
        _ => format!("byte 0x{b:02X}"),
    }
}

/// A name for a message, shortened if it is very long.
fn show(name: &[u8]) -> String {
    let mut n = name.len().min(60);
    while n > 0 && n < name.len() && name[n] & 0xC0 == 0x80 {
        n -= 1;
    }
    let dots = if n < name.len() { "..." } else { "" };
    format!("{}{dots}", String::from_utf8_lossy(&name[..n]))
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// Where `]]>` ends in the text `s` (the position of its `>`); `carry` is how many `]` ended the text before it.
fn cdata_end_in(s: &[u8], carry: u8) -> Option<usize> {
    let mut from = 0;
    while let Some(p) = memchr::memchr(b'>', &s[from..]) {
        let q = from + p;
        let run = s[..q].iter().rev().take_while(|&&c| c == b']').count();
        if run >= 2 || (run == q && run + carry as usize >= 2) {
            return Some(q);
        }
        from = q + 1;
    }
    None
}

/// How many `]` (up to 2) the text ends with after `s`, which follows text that ended with `carry` of them.
fn trailing_brackets(s: &[u8], carry: u8) -> u8 {
    let run = s.iter().rev().take_while(|&&c| c == b']').count();
    (if run == s.len() { carry as usize + run } else { run }).min(2) as u8
}

/// Non-ASCII bytes count as name characters (letters of other scripts).
fn is_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b':' || b >= 0x80
}

fn is_name(b: u8) -> bool {
    is_name_start(b) || b.is_ascii_digit() || b == b'-' || b == b'.'
}

impl<'w> Formatter<'w> {
    /// `indent` is the indentation unit (e.g. two spaces or a tab), `eol` the line ending to use.
    pub fn new(
        mode: Mode,
        indent: &[u8],
        eol: &[u8],
        w: Option<&'w mut dyn Write>,
        idx: Option<&'w mut IndexBuilder>,
    ) -> Self {
        Formatter {
            mode,
            st: St::Text,
            names: Vec::new(),
            stack: Vec::new(),
            attrs: Vec::new(),
            attr: 0,
            attr_count: 0,
            attr_hashes: std::collections::HashSet::new(),
            end: Vec::new(),
            ws: Vec::new(),
            text: false,
            open: false,
            closed: false,
            any: false,
            mixed: usize::MAX,
            preserve: false,
            space: false,
            value: Vec::new(),
            ref_name: Vec::new(),
            ref_val: 0,
            pi_name: [0; 4],
            doctype: false,
            brackets: 0,
            mark: 0,
            name_at: 0,
            ref_at: 0,
            dash_at: 0,
            nl: [eol, &indent.repeat(MAX_INDENT)].concat(),
            unit: indent.len(),
            eol: eol.to_vec(),
            // (Check makes no text: no room for it)
            out: Vec::with_capacity(if mode == Mode::Validate { 0 } else { 1 << 20 }),
            w,
            idx,
            stats: XmlStats::default(),
            pos: 0,
            io_err: None,
        }
    }

    fn emit(&mut self, b: &[u8]) {
        if self.mode != Mode::Validate {
            self.out.extend_from_slice(b);
            if self.out.len() >= 1 << 20 {
                self.flush();
            }
        }
    }

    fn flush(&mut self) {
        if self.out.is_empty() {
            return;
        }
        if let Some(i) = self.idx.as_mut() {
            i.push(&self.out);
        }
        if let Some(w) = self.w.as_mut() {
            if let Err(e) = w.write_all(&self.out) {
                self.io_err.get_or_insert(e);
            }
        }
        self.out.clear();
    }

    fn newline(&mut self, depth: usize) {
        if self.mode == Mode::Pretty {
            let n = self.eol.len() + depth.min(MAX_INDENT) * self.unit;
            let nl = std::mem::take(&mut self.nl);
            self.emit(&nl[..n]);
            self.nl = nl;
        }
    }

    /// The name of the innermost open element.
    fn top(&self) -> &[u8] {
        self.stack.last().map_or(&[], |&(s, _)| &self.names[s..])
    }

    /// Before a tag, comment, processing instruction or DOCTYPE at `depth`: drops the whitespace before it and
    /// (in Pretty mode) starts a new line, unless text comes right before it or `glue` is set (an end tag right
    /// after its start tag, which keeps the whitespace between them).
    fn markup(&mut self, depth: usize, glue: bool) {
        if !self.text {
            // A space on one line after an end or empty tag belongs to the text around it, before an end tag, a
            // comment or a PI too (`<span><b>big</b> </span>world`): the element it's in has text from here on.
            if self.closed && !self.stack.is_empty() && !self.ws.is_empty() && !self.ws.iter().any(|&c| c == b'\n' || c == b'\r') {
                self.mixed = self.mixed.min(self.stack.len());
            }
            if self.stack.len() >= self.mixed || glue {
                // Inside text, the whitespace between tags belongs to it (`<b>big</b> <i>world</i>`), and an element
                // that holds only whitespace keeps it (`<w:t xml:space="preserve"> </w:t>`).
                let ws = std::mem::take(&mut self.ws);
                self.emit(&ws);
                self.ws = ws;
            } else if self.any {
                self.newline(depth);
            }
            self.ws.clear();
        }
        self.text = false;
        self.open = false;
        self.closed = false;
        self.any = true;
    }

    /// Text that isn't only whitespace, CDATA or a run of whitespace too long to hold back: writes the whitespace
    /// held back before it.
    fn content(&mut self, at: u64) -> Result<(), XmlError> {
        if self.stack.is_empty() {
            return Err(err(at, "Text outside the root element"));
        }
        self.mixed = self.mixed.min(self.stack.len());
        if !self.text {
            self.text = true;
            let ws = std::mem::take(&mut self.ws);
            self.emit(&ws);
            self.ws = ws;
            self.ws.clear();
        }
        Ok(())
    }

    /// `<` and the first letter of a start tag.
    fn start_tag(&mut self, b: u8) -> Result<(), XmlError> {
        if self.stack.is_empty() {
            self.stats.roots += 1;
            if self.stats.roots > 1 && self.mode == Mode::Validate {
                return Err(err(self.mark, "Only one top-level element is allowed"));
            }
        } else if self.closed && !self.text && !self.ws.is_empty() && !self.ws.iter().any(|&c| c == b'\n' || c == b'\r') {
            // A space between elements on one line (`<b>big</b> <i>world</i>`) is part of the text around them.
            self.content(self.mark)?;
        }
        self.preserve = false;
        self.space = false;
        if self.stack.len() >= crate::core::jsonnav::DEPTH_MAX {
            return Err(err(self.mark, crate::core::json::TOO_DEEP));
        }
        self.markup(self.stack.len(), false);
        self.emit(&[b'<', b]);
        self.stack.push((self.names.len(), self.mark));
        self.names.push(b);
        self.attrs.clear();
        self.attr_count = 0;
        self.attr_hashes.clear();
        self.stats.elements += 1;
        self.stats.max_depth = self.stats.max_depth.max(self.stack.len());
        self.st = St::StartName;
        Ok(())
    }

    /// The name of an attribute is complete: it must not repeat an earlier one in the tag.
    fn attr_name(&mut self) -> Result<(), XmlError> {
        let (seen, name) = self.attrs.split_at(self.attr);
        // (FNV-1a)
        let hash = |n: &[u8]| n.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &c| (h ^ c as u64).wrapping_mul(0x100_0000_01b3));
        self.attr_count += 1;
        if self.attr_count == ATTRS_COMPARED + 1 {
            // (the earlier names' hashes: from here on those are compared)
            self.attr_hashes.extend(seen.split(|&c| c == 0).filter(|n| !n.is_empty()).map(hash));
        }
        let twice = if self.attr_count <= ATTRS_COMPARED {
            seen.split(|&c| c == 0).any(|n| n == name)
        } else {
            !self.attr_hashes.insert(hash(name)) && seen.split(|&c| c == 0).any(|n| n == name)
        };
        if twice {
            let msg = format!("Attribute {} appears twice in <{}>", show(name), show(self.top()));
            return Err(err(self.name_at, msg));
        }
        self.space = name == b"xml:space";
        self.value.clear();
        Ok(())
    }

    /// The name of an end tag is complete: it must be the innermost open element's.
    fn end_name(&self) -> Result<(), XmlError> {
        if !self.end.is_empty() && self.top() == &self.end[..] {
            return Ok(());
        }
        let found = show(&self.end);
        let msg = if self.end.is_empty() {
            "Expected a tag name after \"</\"".to_string()
        } else if self.stack.is_empty() {
            format!("</{found}> has no matching start tag")
        } else {
            format!("Expected </{}> but found </{found}>", show(self.top()))
        };
        Err(err(self.mark, msg))
    }

    fn pop(&mut self) {
        let (start, _) = self.stack.pop().unwrap();
        self.names.truncate(start);
        if self.stack.len() < self.mixed {
            self.mixed = usize::MAX;
        }
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<(), XmlError> {
        let base = self.pos;
        let mut i = 0usize;
        while i < data.len() {
            let at = base + i as u64;
            let b = data[i];
            match self.st {
                St::Text => {
                    let rest = &data[i..];
                    let j = memchr::memchr2(b'<', b'&', rest).unwrap_or(rest.len());
                    let mut s = &rest[..j];
                    if let Some(p) = cdata_end_in(s, self.brackets) {
                        return Err(err((at + p as u64).saturating_sub(2), "\"]]>\" isn't allowed in text (write ]]&gt;)"));
                    }
                    self.brackets = trailing_brackets(s, self.brackets);
                    if !self.text {
                        // Whitespace is held back until we know what follows it (outside the root element it is
                        // always dropped).
                        let k = s.iter().position(|&c| !is_space(c)).unwrap_or(s.len());
                        let hold = self.mode != Mode::Validate && !self.stack.is_empty();
                        if k < s.len() || (hold && self.ws.len() + k > MAX_WS) {
                            self.content(at + k as u64)?;
                        } else {
                            if hold {
                                self.ws.extend_from_slice(s);
                            }
                            s = &[];
                        }
                    }
                    self.emit(s);
                    i += j;
                    if i < data.len() {
                        let at = base + i as u64;
                        self.brackets = 0;
                        if data[i] == b'&' {
                            self.content(at)?;
                            self.ref_at = at;
                            self.ref_name.clear();
                            self.ref_val = 0;
                            self.emit(b"&");
                            self.st = St::Ref { quote: 0, r: Ref::Start };
                        } else {
                            self.mark = at;
                            self.st = St::Lt;
                        }
                        i += 1;
                    }
                    continue;
                }
                St::Value { quote } => {
                    let rest = &data[i..];
                    let j = memchr::memchr3(quote, b'<', b'&', rest).unwrap_or(rest.len());
                    if self.space && self.value.len() < 16 {
                        self.value.extend_from_slice(&rest[..j.min(16)]);
                    }
                    self.emit(&rest[..j]);
                    i += j;
                    if i < data.len() {
                        let at = base + i as u64;
                        match data[i] {
                            b'<' => return Err(err(at, "Unexpected \"<\" inside an attribute value")),
                            b'&' => {
                                self.ref_at = at;
                                self.ref_name.clear();
                                self.ref_val = 0;
                                self.emit(b"&");
                                self.st = St::Ref { quote, r: Ref::Start };
                            }
                            _ => {
                                self.emit(&[quote]);
                                if self.space {
                                    self.preserve = self.value == b"preserve";
                                    self.space = false;
                                }
                                self.st = St::InTag { space: false };
                            }
                        }
                        i += 1;
                    }
                    continue;
                }
                St::Body { end: b"-->", run, dtd } => {
                    // A comment: `--` may only end it (`-->`); `run` = how many `-` were just seen.
                    let rest = &data[i..];
                    let mut run = run;
                    let mut k = 0;
                    let mut close = None;
                    while k < rest.len() {
                        if run >= 2 {
                            if rest[k] != b'>' {
                                return Err(err(self.dash_at, "\"--\" can only end a comment (as \"-->\")"));
                            }
                            close = Some(k);
                            break;
                        }
                        match memchr::memchr(b'-', &rest[k..]) {
                            None => {
                                run = 0;
                                k = rest.len();
                            }
                            Some(p) => {
                                if p > 0 {
                                    run = 0;
                                }
                                if run == 0 {
                                    self.dash_at = base + (i + k + p) as u64;
                                }
                                run += 1;
                                k += p + 1;
                            }
                        }
                    }
                    match close {
                        Some(k) => {
                            self.emit(&rest[..=k]);
                            i += k + 1;
                            self.st = if dtd { St::Doctype { subset: true, quote: 0, lt: 0 } } else { St::Text };
                        }
                        None => {
                            self.emit(rest);
                            i = data.len();
                            self.st = St::Body { end: b"-->", run, dtd };
                        }
                    }
                    continue;
                }
                St::Body { end, run, dtd } => {
                    // CDATA or a processing instruction: ends at a `>` right after `]]` or `?` (`end` without its
                    // `>`); `run` carries how many of those ended the previous chunk.
                    let rest = &data[i..];
                    let (c, need) = (end[0], end.len() - 1);
                    let j = memchr::memchr(b'>', rest).unwrap_or(rest.len());
                    let tail = rest[..j].iter().rev().take_while(|&&x| x == c).count();
                    let run = (if tail == j { run as usize + tail } else { tail }).min(need);
                    if j == rest.len() {
                        self.emit(rest);
                        self.st = St::Body { end, run: run as u8, dtd };
                        i = data.len();
                        continue;
                    }
                    self.emit(&rest[..=j]);
                    i += j + 1;
                    self.st = if run < need {
                        St::Body { end, run: 0, dtd }
                    } else if dtd {
                        St::Doctype { subset: true, quote: 0, lt: 0 }
                    } else {
                        St::Text
                    };
                    continue;
                }
                St::StartName | St::AttrName | St::EndName => {
                    let rest = &data[i..];
                    let n = rest.iter().position(|&c| !is_name(c)).unwrap_or(rest.len());
                    let name = &rest[..n];
                    match self.st {
                        St::StartName => self.names.extend_from_slice(name),
                        St::AttrName => self.attrs.extend_from_slice(name),
                        _ => self.end.extend_from_slice(name),
                    }
                    let long = match self.st {
                        St::StartName => self.names.len() - self.stack.last().map_or(0, |&(s, _)| s),
                        St::AttrName => self.attrs.len() - self.attr,
                        _ => self.end.len(),
                    };
                    if long > NAME_MAX {
                        return Err(err(self.mark, NAME_TOO_LONG));
                    }
                    if self.st != St::EndName {
                        self.emit(name);
                    }
                    i += n;
                    if i < data.len() {
                        // the name ends here: look at this byte again in the next state
                        self.st = match self.st {
                            St::StartName => St::InTag { space: false },
                            St::AttrName => {
                                self.attr_name()?;
                                St::Eq
                            }
                            _ => {
                                self.end_name()?;
                                St::EndGt
                            }
                        };
                    }
                    continue;
                }
                St::Ref { quote, r } => {
                    let next = match (r, b) {
                        (Ref::Start, b'#') => Some(Ref::Hash),
                        (Ref::Start, _) if is_name_start(b) => Some(Ref::Name),
                        (Ref::Name, _) if is_name(b) => Some(Ref::Name),
                        (Ref::Hash, b'x') => Some(Ref::X),
                        (Ref::Hash | Ref::Dec, b'0'..=b'9') => Some(Ref::Dec),
                        (Ref::X | Ref::Hex, _) if b.is_ascii_hexdigit() => Some(Ref::Hex),
                        (Ref::Name | Ref::Dec | Ref::Hex, b';') => None,
                        (Ref::Start | Ref::Name, _) => return Err(err(self.ref_at, "\"&\" must be written as &amp;")),
                        _ => return Err(err(self.ref_at, "Invalid character code (use &#169; or &#xA9;)")),
                    };
                    if next == Some(Ref::Name) && self.ref_name.len() < 64 {
                        self.ref_name.push(b);
                    }
                    // a character reference's value (Check: one of the characters XML allows)
                    match next {
                        Some(Ref::Dec) => self.ref_val = (self.ref_val * 10 + (b - b'0') as u32).min(0x11_0000),
                        Some(Ref::Hex) => {
                            let d = (b as char).to_digit(16).unwrap_or(0);
                            self.ref_val = (self.ref_val * 16 + d).min(0x11_0000);
                        }
                        None if matches!(r, Ref::Dec | Ref::Hex)
                            && self.mode == Mode::Validate
                            && !char::from_u32(self.ref_val).is_some_and(xml_char) =>
                        {
                            let msg = format!("A reference to a character XML doesn't allow (U+{:04X})", self.ref_val);
                            return Err(err(self.ref_at, msg));
                        }
                        _ => {}
                    }
                    if next.is_none()
                        && r == Ref::Name
                        && !self.doctype
                        && !matches!(self.ref_name.as_slice(), b"lt" | b"gt" | b"amp" | b"quot" | b"apos")
                    {
                        let msg = format!(
                            "&{}; isn't defined (without a DOCTYPE only &lt; &gt; &amp; &quot; &apos; are)",
                            show(&self.ref_name)
                        );
                        return Err(err(self.ref_at, msg));
                    }
                    self.emit(&[b]);
                    self.st = match next {
                        Some(r) => St::Ref { quote, r },
                        None if quote == 0 => St::Text,
                        None => St::Value { quote },
                    };
                }
                St::Lt => match b {
                    b'/' => {
                        self.end.clear();
                        self.st = St::EndName;
                    }
                    b'?' => {
                        self.markup(self.stack.len(), false);
                        self.emit(b"<?");
                        self.st = St::PiName { n: 0 };
                    }
                    b'!' => self.st = St::Bang,
                    _ if is_name_start(b) => self.start_tag(b)?,
                    _ => return Err(err(self.mark, "\"<\" must be written as &lt;")),
                },
                St::Bang => {
                    let word: &'static [u8] = match b {
                        b'-' => b"<!--",
                        b'[' => b"<![CDATA[",
                        b'D' => b"<!DOCTYPE",
                        _ => return Err(err(self.mark, BAD_BANG)),
                    };
                    self.st = St::Word { word, i: 3 };
                }
                St::Word { word, i: k } => {
                    if b != word[k as usize] {
                        return Err(err(self.mark, BAD_BANG));
                    }
                    if (k as usize) + 1 < word.len() {
                        self.st = St::Word { word, i: k + 1 };
                    } else if word == b"<![CDATA[" {
                        self.content(self.mark)?;
                        self.emit(word);
                        self.st = St::Body { end: b"]]>", run: 0, dtd: false };
                    } else if word == b"<!--" {
                        self.markup(self.stack.len(), false);
                        self.emit(word);
                        self.st = St::Body { end: b"-->", run: 0, dtd: false };
                    } else {
                        if self.stats.roots > 0 {
                            return Err(err(self.mark, "The DOCTYPE must come before the root element"));
                        }
                        self.doctype = true;
                        self.markup(0, false);
                        self.emit(word);
                        self.st = St::Doctype { subset: false, quote: 0, lt: 0 };
                    }
                }
                St::PiName { n } => {
                    if is_name(b) && (n > 0 || is_name_start(b)) {
                        if (n as usize) < self.pi_name.len() {
                            self.pi_name[n as usize] = b;
                        }
                        self.emit(&[b]);
                        self.st = St::PiName { n: n.saturating_add(1) };
                    } else {
                        // the name is over: Check wants one, and `<?xml` (any case) only at the very start
                        if self.mode == Mode::Validate {
                            let name = &self.pi_name[..(n as usize).min(4)];
                            if n == 0 {
                                return Err(err(self.mark, "Expected a name after \"<?\""));
                            }
                            if n == 3 && name.eq_ignore_ascii_case(b"xml") && (self.mark != 0 || name != b"xml") {
                                return Err(err(self.mark, LATE_DECLARATION));
                            }
                        }
                        self.st = St::Body { end: b"?>", run: 0, dtd: false };
                        continue; // this byte again, in the instruction's body
                    }
                }
                St::Doctype { subset, quote, lt } => {
                    // Copied as it is; quotes, `[...]` and the comments and PIs in it only matter to find its end.
                    self.emit(&[b]);
                    let dt = |subset, quote, lt| St::Doctype { subset, quote, lt };
                    self.st = match (b, lt) {
                        _ if quote != 0 => dt(subset, if b == quote { 0 } else { quote }, 0),
                        (b'"' | b'\'', _) => dt(subset, b, 0),
                        (b'[', _) => dt(true, 0, 0),
                        (b']', _) => dt(false, 0, 0),
                        (b'>', _) if !subset => St::Text,
                        (b'<', _) if subset => dt(true, 0, 1),
                        (b'!', 1) => dt(true, 0, 2),
                        (b'-', 2) => dt(true, 0, 3),
                        (b'-', 3) => St::Body { end: b"-->", run: 0, dtd: true },
                        (b'?', 1) => St::Body { end: b"?>", run: 0, dtd: true },
                        _ => dt(subset, 0, 0),
                    };
                }
                St::InTag { space } => match b {
                    _ if is_space(b) => self.st = St::InTag { space: true },
                    b'>' => {
                        self.emit(b">");
                        self.open = true;
                        if self.preserve {
                            // xml:space="preserve": its whitespace is kept like text's
                            self.mixed = self.mixed.min(self.stack.len());
                            self.preserve = false;
                        }
                        self.st = St::Text;
                    }
                    b'/' => self.st = St::Slash,
                    _ if is_name_start(b) && space => {
                        self.emit(&[b' ', b]);
                        self.attrs.push(0);
                        self.attr = self.attrs.len();
                        self.attrs.push(b);
                        self.name_at = at;
                        self.st = St::AttrName;
                    }
                    _ if is_name_start(b) => return Err(err(at, "Expected a space between attributes")),
                    _ => return Err(err(at, format!("Unexpected {} in <{}>", describe(b), show(self.top())))),
                },
                St::Slash => {
                    if b != b'>' {
                        return Err(err(at, "Expected \">\" after \"/\""));
                    }
                    self.emit(b"/>");
                    self.pop();
                    self.preserve = false;
                    self.closed = true;
                    self.st = St::Text;
                }
                St::Eq => match b {
                    _ if is_space(b) => {}
                    b'=' => self.st = St::Quote,
                    _ => return Err(err(at, format!("Expected \"=\" after {}", show(&self.attrs[self.attr..])))),
                },
                St::Quote => match b {
                    _ if is_space(b) => {}
                    b'"' | b'\'' => {
                        self.emit(&[b'=', b]);
                        self.st = St::Value { quote: b };
                    }
                    _ => {
                        let msg = format!("The value of {} must be in quotes", show(&self.attrs[self.attr..]));
                        return Err(err(at, msg));
                    }
                },
                St::EndGt => match b {
                    _ if is_space(b) => {}
                    b'>' => {
                        let glue = self.open;
                        self.markup(self.stack.len() - 1, glue);
                        let name = std::mem::take(&mut self.end);
                        self.emit(b"</");
                        self.emit(&name);
                        self.emit(b">");
                        self.end = name;
                        self.pop();
                        self.closed = true;
                        self.st = St::Text;
                    }
                    _ => return Err(err(at, format!("Unexpected {} in </{}>", describe(b), show(&self.end)))),
                },
            }
            i += 1;
        }
        self.pos += data.len() as u64;
        if let Some(e) = self.io_err.take() {
            return Err(err(self.pos, format!("{}: {e}", super::json::WRITE_FAILED)));
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<XmlStats, XmlError> {
        let msg = match self.st {
            St::Text | St::Ref { quote: 0, .. } => None,
            St::Doctype { .. } | St::Body { dtd: true, .. } => Some("The DOCTYPE is never closed"),
            St::Body { end: b"-->", .. } => Some("The comment is never closed"),
            St::Body { end: b"]]>", .. } => Some("The CDATA section is never closed"),
            St::Body { .. } | St::PiName { .. } => Some("The <?...?> tag is never closed"),
            _ => Some("The file ends inside a tag"),
        };
        if let Some(msg) = msg {
            return Err(err(self.mark, msg));
        }
        if let Some(&(_, at)) = self.stack.last() {
            return Err(err(at, format!("<{}> is never closed", show(self.top()))));
        }
        if self.stats.roots == 0 {
            return Err(err(self.pos, "There is no XML element here"));
        }
        if self.mode == Mode::Pretty {
            let eol = self.eol.clone();
            self.emit(&eol);
        }
        self.flush();
        if let Some(e) = self.io_err.take() {
            return Err(err(self.pos, format!("{}: {e}", super::json::WRITE_FAILED)));
        }
        Ok(self.stats)
    }
}

/// Runs `mode` over the whole snapshot (Check: also every character, on another thread meanwhile).
pub fn run<'w>(
    snap: &Snapshot,
    mode: Mode,
    indent: &[u8],
    eol: &[u8],
    w: Option<&'w mut dyn Write>,
    idx: Option<&'w mut IndexBuilder>,
    ctx: &Ctx,
) -> Result<XmlStats, XmlError> {
    let f = Formatter::new(mode, indent, eol, w, idx);
    if mode != Mode::Validate {
        return feed_all(snap, f, ctx);
    }
    let markup = || feed_all(snap, f, ctx);
    let (r, bad) = super::json::beside_chars(snap, true, ctx, markup, |r| r.as_ref().err().map(|e| e.offset));
    match (r, bad) {
        (Err(e), Some((at, b))) if at < e.offset => Err(err(at, bad_char(b))),
        (Ok(_), Some((at, b))) => Err(err(at, bad_char(b))),
        (r, _) => r,
    }
}

fn feed_all(snap: &Snapshot, mut f: Formatter, ctx: &Ctx) -> Result<XmlStats, XmlError> {
    let mut pos = 0u64;
    let mut res = Ok(());
    while pos < snap.len() && res.is_ok() {
        if ctx.cancelled() {
            return Err(err(pos, "Cancelled"));
        }
        let end = (pos + (8 << 20)).min(snap.len());
        snap.chunks(pos, end, &mut |c| {
            res = f.feed(c);
            res.is_ok()
        });
        pos = end;
        ctx.set(pos);
    }
    res?;
    f.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `SLATE_XML_FILE=<file> cargo test --release --lib xml_format_speed -- --ignored --nocapture`: how long Check,
    /// Format and Minify take on a big XML file in memory (the output thrown away), the best of five.
    #[test]
    #[ignore]
    fn xml_format_speed() {
        let Some(p) = std::env::var_os("SLATE_XML_FILE") else { return };
        let mut d = crate::core::document::Document::from_text(&std::fs::read(p).unwrap());
        let snap = d.snapshot();
        let ctx = crate::core::job::Ctx { cancel: Default::default(), progress: Default::default() };
        for mode in [Mode::Validate, Mode::Pretty, Mode::Minify] {
            let best = (0..5)
                .map(|_| {
                    let t = std::time::Instant::now();
                    let mut sink = std::io::sink();
                    run(&snap, mode, b"  ", b"\n", Some(&mut sink), None, &ctx).unwrap();
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .fold(f64::MAX, f64::min);
            println!("xml {mode:?}: {best:.1} ms");
        }
    }

    /// Runs `mode` over `input` fed in pieces of `step` bytes.
    fn feed(mode: Mode, input: &str, step: usize) -> Result<(String, XmlStats), XmlError> {
        let mut out = Vec::new();
        let stats = {
            let mut f = Formatter::new(mode, b"  ", b"\n", Some(&mut out), None);
            for c in input.as_bytes().chunks(step) {
                f.feed(c)?;
            }
            f.finish()?
        };
        Ok((String::from_utf8(out).unwrap(), stats))
    }

    #[test]
    fn a_huge_name_stops_check_and_format() {
        let name = "a".repeat(70_000);
        for input in [format!("<{name}/>"), format!("<r {name}=\"1\"/>"), format!("<r></{name}>")] {
            for mode in [Mode::Validate, Mode::Pretty] {
                let e = feed(mode, &input, 4096).unwrap_err();
                assert_eq!(e.msg, NAME_TOO_LONG);
            }
        }
        assert!(feed(Mode::Validate, &format!("<{}/>", "a".repeat(60_000)), 4096).is_ok());
    }

    /// Runs `mode` over `input` in one piece and byte by byte, which must give the same result.
    fn fmt(mode: Mode, input: &str) -> Result<String, XmlError> {
        let whole = feed(mode, input, input.len().max(1));
        assert_eq!(whole, feed(mode, input, 1), "{input}");
        whole.map(|(s, _)| s)
    }

    const DOC: &str = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<!DOCTYPE config [\n  <!ENTITY co \"Acme ]> Inc\">\n  <!-- it's [ok] > -->\n]>\n",
        "<!-- settings -->\n",
        "<config  version = \"2\"\n        mode='a > b \"c\" /'\n  note=\"two\n lines\" >\n",
        "\t<item id=\"1\"/><item id=\"2\" />\n",
        "  <name>Slate &amp; co &#169; &#x1F600;</name>\n",
        "  <empty>  \n  </empty>\n",
        "  <script><![CDATA[if (a < b && c) x = \"]]\";]]></script>\n",
        "  <ns:list xmlns:ns=\"urn:x\"><ns:i-1.x_y/><élément/>\n<!-- a <b> c --></ns:list>\n",
        "</config>\n",
    );

    #[test]
    fn pretty_and_minify() {
        let pretty = fmt(Mode::Pretty, DOC).unwrap();
        assert_eq!(
            pretty,
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
                "<!DOCTYPE config [\n  <!ENTITY co \"Acme ]> Inc\">\n  <!-- it's [ok] > -->\n]>\n",
                "<!-- settings -->\n",
                "<config version=\"2\" mode='a > b \"c\" /' note=\"two\n lines\">\n",
                "  <item id=\"1\"/>\n  <item id=\"2\"/>\n",
                "  <name>Slate &amp; co &#169; &#x1F600;</name>\n",
                "  <empty>  \n  </empty>\n",
                "  <script><![CDATA[if (a < b && c) x = \"]]\";]]></script>\n",
                "  <ns:list xmlns:ns=\"urn:x\">\n    <ns:i-1.x_y/>\n    <élément/>\n",
                "    <!-- a <b> c -->\n  </ns:list>\n",
                "</config>\n",
            )
        );
        let min = fmt(Mode::Minify, DOC).unwrap();
        assert_eq!(
            min,
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
                "<!DOCTYPE config [\n  <!ENTITY co \"Acme ]> Inc\">\n  <!-- it's [ok] > -->\n]>",
                "<!-- settings --><config version=\"2\" mode='a > b \"c\" /' note=\"two\n lines\">",
                "<item id=\"1\"/><item id=\"2\"/><name>Slate &amp; co &#169; &#x1F600;</name><empty>  \n  </empty>",
                "<script><![CDATA[if (a < b && c) x = \"]]\";]]></script>",
                "<ns:list xmlns:ns=\"urn:x\"><ns:i-1.x_y/><élément/><!-- a <b> c --></ns:list></config>",
            )
        );
        assert_eq!(fmt(Mode::Pretty, &pretty).unwrap(), pretty);
        assert_eq!(fmt(Mode::Pretty, &min).unwrap(), pretty);
        assert_eq!(fmt(Mode::Minify, &pretty).unwrap(), min);
        assert_eq!(fmt(Mode::Validate, DOC).unwrap(), "");
        let stats = feed(Mode::Validate, DOC, 1).unwrap().1;
        assert_eq!(stats, XmlStats { elements: 9, max_depth: 3, roots: 1 });
    }

    #[test]
    fn text_is_kept_as_it_is() {
        let pretty = |s: &str| {
            let p = fmt(Mode::Pretty, s).unwrap();
            assert_eq!(fmt(Mode::Pretty, &p).unwrap(), p, "{s}");
            assert_eq!(fmt(Mode::Pretty, &fmt(Mode::Minify, s).unwrap()).unwrap(), p, "{s}");
            p
        };
        assert_eq!(pretty("<p>Hello <b>world</b>!</p>"), "<p>Hello <b>world</b>!</p>\n");
        // once an element has text, nothing is added inside it
        assert_eq!(pretty("<p>Hello <b>x</b></p>"), "<p>Hello <b>x</b></p>\n");
        assert_eq!(pretty("<doc><p>Hello <b>big</b> <i>world</i></p></doc>"), "<doc>\n  <p>Hello <b>big</b> <i>world</i></p>\n</doc>\n");
        assert_eq!(fmt(Mode::Minify, "<p>Some <b>bold</b>\n  <i>italic</i> text</p>").unwrap(), "<p>Some <b>bold</b>\n  <i>italic</i> text</p>");
        assert_eq!(pretty("<d><p>Hi <b>a</b><i>b</i></p><q/></d>"), "<d>\n  <p>Hi <b>a</b><i>b</i></p>\n  <q/>\n</d>\n");
        // spaces without a line break between elements may matter, so they stay (and nothing is added next to them)
        assert_eq!(
            pretty("<doc><p>Hello <b>world</b>!</p>  <p> x </p></doc>"),
            "<doc>\n  <p>Hello <b>world</b>!</p>  <p> x </p></doc>\n"
        );
        assert_eq!(
            pretty("<doc><p>Hello <b>world</b>!</p>\n  <p> x </p></doc>"),
            "<doc>\n  <p>Hello <b>world</b>!</p>\n  <p> x </p>\n</doc>\n"
        );
        assert_eq!(pretty("<a>\n  text\n</a>"), "<a>\n  text\n</a>\n");
        assert_eq!(pretty("<a>x <!--c--> y<?pi?>&lt;</a>"), "<a>x <!--c--> y<?pi?>&lt;</a>\n");
        assert_eq!(pretty("<a>\n <![CDATA[ ]]>\n</a>"), "<a>\n <![CDATA[ ]]>\n</a>\n");
        assert_eq!(pretty("<a  x = '1'\n/>"), "<a x='1'/>\n");
        assert_eq!(fmt(Mode::Minify, "<a> <b> x </b> </a>\n").unwrap(), "<a><b> x </b> </a>");
        // a space on one line after an inline element, before an end tag, comment or PI, is text
        assert_eq!(fmt(Mode::Minify, "<p><span><b>big</b> </span>world</p>").unwrap(), "<p><span><b>big</b> </span>world</p>");
        assert_eq!(fmt(Mode::Minify, "<p><b>x</b> <!--c--> <i>y</i></p>").unwrap(), "<p><b>x</b> <!--c--> <i>y</i></p>");
        assert_eq!(fmt(Mode::Minify, "<p><a><img/> </a>Next</p>").unwrap(), "<p><a><img/> </a>Next</p>");
        assert_eq!(fmt(Mode::Minify, "<r>\n  <a/>\n  <b/>\n</r>").unwrap(), "<r><a/><b/></r>");
        // whitespace too long to hold back is kept as text (outside the root element it is still dropped)
        let ws = " ".repeat(MAX_WS + 1);
        assert_eq!(fmt(Mode::Pretty, &format!("{ws}<a>{ws}</a>{ws}")).unwrap(), format!("<a>{ws}</a>\n"));
    }

    #[test]
    fn whitespace_that_may_mean_something_is_kept() {
        let both = |s: &str| (fmt(Mode::Pretty, s).unwrap(), fmt(Mode::Minify, s).unwrap());
        // an element holding only whitespace (a space in a Word document, XSLT's <xsl:text>)
        let w = "<w:r><w:t xml:space=\"preserve\"> </w:t></w:r>";
        assert_eq!(both(w), ("<w:r>\n  <w:t xml:space=\"preserve\"> </w:t>\n</w:r>\n".into(), w.into()));
        let x = "<t><xsl:value-of select=\"a\"/><xsl:text> </xsl:text><b>\n</b ></t>";
        assert_eq!(
            both(x),
            (
                "<t>\n  <xsl:value-of select=\"a\"/>\n  <xsl:text> </xsl:text>\n  <b>\n</b>\n</t>\n".into(),
                "<t><xsl:value-of select=\"a\"/><xsl:text> </xsl:text><b>\n</b></t>".into()
            )
        );
        // a space between elements on one line is text, and nothing more is added in that element
        assert_eq!(
            both("<doc><p><b>big</b> <i>world</i></p><p><img/> <b>x</b></p></doc>"),
            (
                "<doc>\n  <p>\n    <b>big</b> <i>world</i></p>\n  <p>\n    <img/> <b>x</b></p>\n</doc>\n".into(),
                "<doc><p><b>big</b> <i>world</i></p><p><img/> <b>x</b></p></doc>".into()
            )
        );
        // ...but layout whitespace (with a line break) between elements still goes
        assert_eq!(both("<a>\n  <b>1</b>\n  <c>2</c>\n</a>").1, "<a><b>1</b><c>2</c></a>");
        // xml:space="preserve" keeps everything inside as it is
        let svg = "<svg><text xml:space=\"preserve\"><tspan>a</tspan> <tspan>b</tspan>\n  </text><g/></svg>";
        assert_eq!(
            both(svg),
            (
                "<svg>\n  <text xml:space=\"preserve\"><tspan>a</tspan> <tspan>b</tspan>\n  </text>\n  <g/>\n</svg>\n".into(),
                "<svg><text xml:space=\"preserve\"><tspan>a</tspan> <tspan>b</tspan>\n  </text><g/></svg>".into()
            )
        );
        let pre = "<pre xml:space='preserve'>\n  <b>x</b>\n</pre>";
        assert_eq!(both(pre), (format!("{pre}\n"), pre.into()));
        for s in [w, x, svg, pre, "<doc><p><b>big</b> <i>world</i></p></doc>"] {
            let (p, m) = both(s);
            assert_eq!(fmt(Mode::Pretty, &p).unwrap(), p, "{s}");
            assert_eq!(fmt(Mode::Pretty, &m).unwrap(), p, "{s}");
            assert_eq!(fmt(Mode::Minify, &p).unwrap(), m, "{s}");
        }
    }

    #[test]
    fn deep_nesting_stops_indenting() {
        let s = format!("{}{}", "<a>".repeat(150), "</a>".repeat(150));
        let p = fmt(Mode::Pretty, &s).unwrap();
        let widest = p.lines().map(|l| l.len() - l.trim_start().len()).max().unwrap();
        assert_eq!(widest, MAX_INDENT * 2);
        assert_eq!(fmt(Mode::Minify, &p).unwrap(), s);
    }

    #[test]
    fn quotes_in_the_doctypes_comments_and_pis() {
        // an apostrophe in a comment or a PI of the internal subset starts no string
        for subset in ["<!-- the catalog's elements -->", "<?pi don't?>"] {
            let s = format!("<!DOCTYPE catalog [ {subset} <!ELEMENT catalog ANY> ]><catalog><book/></catalog>");
            let (_, stats) = feed(Mode::Validate, &s, 1).unwrap();
            assert_eq!(stats, XmlStats { elements: 2, max_depth: 2, roots: 1 }, "{s}");
            let pretty = fmt(Mode::Pretty, &s).unwrap();
            assert!(pretty.starts_with(&format!("<!DOCTYPE catalog [ {subset} <!ELEMENT catalog ANY> ]>\n<catalog>\n")), "{pretty}");
        }
    }

    #[test]
    fn several_top_level_elements() {
        assert_eq!(fmt(Mode::Pretty, "<a/> <b>x</b>\n<!-- c --><c/>").unwrap(), "<a/>\n<b>x</b>\n<!-- c -->\n<c/>\n");
        let (min, stats) = feed(Mode::Minify, "<a/> <b><c/></b>", 1).unwrap();
        assert_eq!((min.as_str(), stats), ("<a/><b><c/></b>", XmlStats { elements: 3, max_depth: 2, roots: 2 }));
        let e = fmt(Mode::Validate, "<a/> <b/>").unwrap_err();
        assert_eq!((e.offset, e.msg.as_str()), (5, "Only one top-level element is allowed"));
    }

    #[test]
    fn errors_point_at_the_problem() {
        for (src, at, msg) in [
            ("<items><item></items>", 13, "Expected </item> but found </items>"),
            ("<a/></a>", 4, "</a> has no matching start tag"),
            ("<config><item/>", 0, "<config> is never closed"),
            ("<a>\n  <b>x &amp", 6, "<b> is never closed"),
            ("<a x=\"1<2\"/>", 7, "Unexpected \"<\" inside an attribute value"),
            ("<a>AT&T</a>", 5, "\"&\" must be written as &amp;"),
            ("<a>&amp</a>", 3, "\"&\" must be written as &amp;"),
            ("<a>& b</a>", 3, "\"&\" must be written as &amp;"),
            ("<a href=\"?a=1&b=2\"/>", 13, "\"&\" must be written as &amp;"),
            ("<a>&#12a;</a>", 3, "Invalid character code (use &#169; or &#xA9;)"),
            ("<a x='&#x;'/>", 6, "Invalid character code (use &#169; or &#xA9;)"),
            ("<a>&#X1;</a>", 3, "Invalid character code (use &#169; or &#xA9;)"),
            ("<a x/>", 4, "Expected \"=\" after x"),
            ("<a x=1/>", 5, "The value of x must be in quotes"),
            ("<a x='1' y=\"2\" x=\"3\"/>", 15, "Attribute x appears twice in <a>"),
            ("<a x=\"1\"y=\"2\"/>", 8, "Expected a space between attributes"),
            ("<a b=\"1\" =2>", 9, "Unexpected \"=\" in <a>"),
            ("<a/ >", 3, "Expected \">\" after \"/\""),
            ("<a></a b>", 7, "Unexpected \"b\" in </a>"),
            ("<a></>", 3, "Expected a tag name after \"</\""),
            ("<a>1 < 2</a>", 5, "\"<\" must be written as &lt;"),
            ("<a><!foo></a>", 3, "Expected <!--, <![CDATA[ or <!DOCTYPE"),
            ("<a/>x", 4, "Text outside the root element"),
            ("  hi <a/>", 2, "Text outside the root element"),
            ("<a/>&amp;", 4, "Text outside the root element"),
            ("<![CDATA[x]]><a/>", 0, "Text outside the root element"),
            ("<a/><!DOCTYPE a>", 4, "The DOCTYPE must come before the root element"),
            ("<a><!-- x --</a>", 10, "\"--\" can only end a comment (as \"-->\")"),
            ("<a><!-- a -- b --></a>", 10, "\"--\" can only end a comment (as \"-->\")"),
            ("<a><!-- a ---></a>", 10, "\"--\" can only end a comment (as \"-->\")"),
            ("<a><!-- x -</a>", 3, "The comment is never closed"),
            ("<a>x ]]> y</a>", 5, "\"]]>\" isn't allowed in text (write ]]&gt;)"),
            ("<a>&nbsp;</a>", 3, "&nbsp; isn't defined (without a DOCTYPE only &lt; &gt; &amp; &quot; &apos; are)"),
            ("<a x='&copy;'/>", 6, "&copy; isn't defined (without a DOCTYPE only &lt; &gt; &amp; &quot; &apos; are)"),
            ("<a><![CDATA[x]]</a>", 3, "The CDATA section is never closed"),
            ("<?xml version=\"1.0\"", 0, "The <?...?> tag is never closed"),
            ("<!DOCTYPE a [ <!-- ]> -->", 0, "The DOCTYPE is never closed"),
            ("<a><b x=\"1>\"", 3, "The file ends inside a tag"),
            ("", 0, "There is no XML element here"),
            ("<!-- only -->", 13, "There is no XML element here"),
        ] {
            let e = fmt(Mode::Validate, src).unwrap_err();
            assert_eq!((e.offset, e.msg.as_str()), (at, msg), "{src}");
            for mode in [Mode::Pretty, Mode::Minify] {
                assert_eq!(fmt(mode, src).unwrap_err(), e, "{src}");
            }
        }
        // a tag of many attributes: each one's name is still checked against all before it
        let many: String = (0..20_000).map(|k| format!(" a{k}=\"\"")).collect();
        assert!(fmt(Mode::Validate, &format!("<a{many}/>")).is_ok());
        let e = fmt(Mode::Validate, &format!("<a{many} a7=\"\"/>")).unwrap_err();
        assert_eq!(e.msg, "Attribute a7 appears twice in <a>");
        // with a DOCTYPE, other entities may be declared (here or in an external DTD)
        assert!(fmt(Mode::Validate, "<!DOCTYPE a><a b=\"&amp;&#60;&#x3C;&ns:x-1;\">&lt;&#0123;&#xaF;</a>").is_ok());
        assert!(fmt(Mode::Validate, "<a>&lt;&gt;&amp;&quot;&apos; ]] > ]>]</a>").is_ok());
        assert!(fmt(Mode::Validate, "<a><!----><!-- a - b --></a>").is_ok());
    }

    /// `input` (any bytes, in pieces of `step` bytes) run through `mode` as the app does it (`run`).
    fn run_bytes(mode: Mode, input: &[u8], step: usize) -> Result<XmlStats, XmlError> {
        let mut b = crate::core::buffer::Buffer::new();
        for c in input.chunks(step.max(1)).rev() {
            b.insert(0, c);
        }
        let ctx = Ctx { cancel: Default::default(), progress: Default::default() };
        run(&b.snapshot(), mode, b"  ", b"\n", None, None, &ctx)
    }

    #[test]
    fn check_wants_the_characters_xml_allows() {
        let char_err = |at, c: u32| err(at, format!("A character XML doesn't allow (U+{c:04X})"));
        let ref_err = |at, c: u32| err(at, format!("A reference to a character XML doesn't allow (U+{c:04X})"));
        for (src, want) in [
            (&b"<a>\x01</a>"[..], char_err(3, 1)),
            (b"<a b=\"x\x1f\"/>", char_err(7, 0x1F)),
            (b"<a><!-- \x0b --></a>", char_err(8, 0xB)),
            (b"<a>\xef\xbf\xbe</a>", char_err(3, 0xFFFE)),
            (b"<a>caf\xc3\xa9 \xef\xbf\xbf</a>", char_err(9, 0xFFFF)),
            (b"<a>\xff</a>", err(3, NOT_UTF8)),
            (b"<a>\xed\xa0\x80</a>", err(3, NOT_UTF8)),
            (b"<a>x\xe6\x97</a>", err(4, NOT_UTF8)),
            (b"<a>&#0;</a>", ref_err(3, 0)),
            (b"<a x='&#8;'/>", ref_err(6, 8)),
            (b"<a>&#xD800;</a>", ref_err(3, 0xD800)),
            (b"<a>&#xFFFE;</a>", ref_err(3, 0xFFFE)),
            (b"<a>&#x110000;</a>", ref_err(3, 0x11_0000)),
            (b"<a>&#99999999999999999999;</a>", ref_err(3, 0x11_0000)),
            (b" <?xml version=\"1.0\"?><a/>", err(1, LATE_DECLARATION)),
            (b"<a/><?xml version=\"1.0\"?>", err(4, LATE_DECLARATION)),
            (b"<!-- c --><?xml version=\"1.0\"?><a/>", err(10, LATE_DECLARATION)),
            (b"<?XML version=\"1.0\"?><a/>", err(0, LATE_DECLARATION)),
            (b"<a><? x?></a>", err(3, "Expected a name after \"<?\"")),
            // a mistake in the markup before it comes first
            (b"<a></b>\x01", err(3, "Expected </a> but found </b>")),
        ] {
            for step in [1, 2, 3, src.len()] {
                assert_eq!(run_bytes(Mode::Validate, src, step).unwrap_err(), want, "{src:?} in pieces of {step}");
            }
            // formatting lays out what's there: never stopped by a character
            if let Err(e) = run_bytes(Mode::Pretty, src, 4) {
                assert!(e.msg != NOT_UTF8 && !e.msg.contains("XML doesn't allow"), "{src:?} formatted: {}", e.msg);
            }
        }
        let fine = "<?xml version=\"1.0\"?><?xml-stylesheet href=\"s.css\"?>\n<a b=\"\t\">\r\n é 日本 😀 \u{7f}\u{85}&#x9;&#xA;&#xD;\
                    &#x20;&#xD7FF;&#xE000;&#xFFFD;&#x10000;&#x10FFFF;&#1114111;<?pi?></a>";
        for step in 1..=fine.len() {
            assert!(run_bytes(Mode::Validate, fine.as_bytes(), step).is_ok(), "in pieces of {step}");
        }
    }

    #[test]
    fn big_document() {
        let mut src = String::from("<?xml version=\"1.0\"?>\n<root>\n");
        for i in 0..25_000 {
            src += &format!("  <item id=\"{i}\" kind='a &amp; \"b\"'>\n    <name>Item {i} &lt; x</name>\n");
            src += "    <flag/>\n  </item>\n";
        }
        src += "</root>\n";
        let t = std::time::Instant::now();
        let (pretty, stats) = feed(Mode::Pretty, &src, 1 << 16).unwrap();
        assert_eq!(pretty, src);
        assert_eq!(stats, XmlStats { elements: 75_001, max_depth: 3, roots: 1 });
        let (min, _) = feed(Mode::Minify, &src, 7).unwrap();
        assert_eq!(feed(Mode::Pretty, &min, 1 << 20).unwrap().0, src);
        assert!(t.elapsed().as_secs_f64() < 1.0, "{:?}", t.elapsed());
    }
}
