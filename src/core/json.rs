//! Streaming JSON tools: pretty-print, minify and validate documents of any size in one pass (output goes to a
//! writer, e.g. a temp file). Several top-level values in a row (JSON Lines / NDJSON) are accepted; each one
//! goes on its own line. Comments (JSONC, like VS Code's settings) are refused with a message saying so, as
//! formatting would have to drop or move them. Check (`Mode::Validate`) is stricter than formatting, which only
//! lays out what's there: values after the first need a line each (JSON Lines), so `{"a":1}{"b":2}`, two documents
//! run together, isn't called valid; and `run` checks that the text is UTF-8 (RFC 8259) on another thread meanwhile
//! (`beside_chars`).

use std::io::{self, Write};

use super::buffer::Snapshot;
use super::job::Ctx;
use super::source::IndexBuilder;
use super::text::{BadChar, CharCheck};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Pretty,
    Minify,
    Validate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonError {
    pub offset: u64,
    pub msg: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Number of top-level values (more than one means JSON Lines).
    pub values: u64,
    pub max_depth: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Num {
    Minus,
    Zero,
    Int,
    Dot,
    Frac,
    Exp,
    ExpSign,
    ExpInt,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    Value,
    ValueOrClose,
    KeyOrClose,
    Key,
    Colon,
    After,
    Str { key: bool },
    Esc { key: bool },
    Hex { key: bool, n: u8 },
    Num(Num),
    Lit { word: &'static [u8], i: u8 },
    /// After a `/` outside a string at the end of a chunk: a comment if `/` or `*` follows.
    Slash,
}

/// How an error writing the result (not one in the text) starts (XML's too).
pub const WRITE_FAILED: &str = "Couldn't write the result";

/// The message for nesting deeper than Slate follows (`jsonnav::DEPTH_MAX` levels; XML's too).
pub const TOO_DEEP: &str = "It's nested more than 50,000 levels deep, which is more than Slate follows";

/// The message when the text has `//` or `/* */` comments, which plain JSON doesn't allow.
pub const COMMENTS: &str = "It has comments (JSONC), which plain JSON doesn't allow";

/// Check: bytes that aren't UTF-8 (in a string: anywhere else they're a mistake in the markup anyway).
pub const NOT_UTF8: &str = "Bytes that aren't UTF-8 text (JSON is UTF-8)";

const CONTROL: &str = "Line break or control character inside a string";

/// Check: a second top-level value on the line of the first.
pub const SAME_LINE: &str = "Another value on the same line (JSON has one value; JSON Lines, one per line)";

/// Deeper levels aren't indented any further, so absurdly deep input can't turn into gigabytes of spaces.
const MAX_INDENT: usize = 100;

pub struct Formatter<'w> {
    mode: Mode,
    st: St,
    /// true = object, false = array
    stack: Vec<bool>,
    /// An opening bracket not written yet (so empty containers come out as `{}` / `[]`).
    pending_open: Option<u8>,
    /// A line break followed by `MAX_INDENT` indentation units (`unit` bytes each): what `newline` writes.
    nl: Vec<u8>,
    unit: usize,
    eol: Vec<u8>,
    out: Vec<u8>,
    w: Option<&'w mut dyn Write>,
    idx: Option<&'w mut IndexBuilder>,
    stats: Stats,
    pos: u64,
    io_err: Option<io::Error>,
    /// Whitespace seen since the last top-level value ended, and a line break among it.
    gap: bool,
    gap_nl: bool,
    /// The last top-level value was a number, true, false or null (which need a space before the next value).
    bare: bool,
    /// Where the `/` of `St::Slash` is, and the state before it.
    slash_at: u64,
    before_slash: St,
}

fn err(offset: u64, msg: impl Into<String>) -> JsonError {
    JsonError { offset, msg: msg.into() }
}

fn describe(b: u8) -> String {
    if b.is_ascii_graphic() { format!("'{}'", b as char) } else { format!("byte 0x{b:02X}") }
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
            st: St::Value,
            stack: Vec::new(),
            pending_open: None,
            nl: [eol, &indent.repeat(MAX_INDENT)].concat(),
            unit: indent.len(),
            eol: eol.to_vec(),
            // (Check makes no text: no room for it)
            out: Vec::with_capacity(if mode == Mode::Validate { 0 } else { 1 << 20 }),
            w,
            idx,
            stats: Stats::default(),
            pos: 0,
            io_err: None,
            gap: false,
            gap_nl: false,
            bare: false,
            slash_at: 0,
            before_slash: St::Value,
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
            // (the line break and the indentation in one piece)
            let n = self.eol.len() + depth.min(MAX_INDENT) * self.unit;
            let nl = std::mem::take(&mut self.nl);
            self.emit(&nl[..n]);
            self.nl = nl;
        }
    }

    /// The error for an unexpected byte `b` at `at` in state `st` (between tokens).
    fn bad(&self, st: St, b: u8, at: u64) -> JsonError {
        match st {
            St::Colon => err(at, "Expected ':' after the key"),
            St::Key | St::KeyOrClose => err(at, format!("Expected a key in quotes, found {}", describe(b))),
            // `01` or `truefalse` is a mistake, not two values
            St::After if self.stack.is_empty() && self.bare && !self.gap => {
                err(at, format!("Unexpected {} after the value", describe(b)))
            }
            St::After if !self.stack.is_empty() => {
                let close = if *self.stack.last().unwrap() { '}' } else { ']' };
                err(at, format!("Expected ',' or '{close}', found {}", describe(b)))
            }
            _ => err(at, format!("Expected a value, found {}", describe(b))),
        }
    }

    /// Before a value or key: writes a pending `{`/`[` and the line break after it.
    fn value_start(&mut self) {
        if self.stack.is_empty() && self.pending_open.is_none() {
            self.gap = false;
            self.gap_nl = false;
        }
        if let Some(c) = self.pending_open.take() {
            self.emit(&[c]);
            self.newline(self.stack.len());
        } else if self.stack.is_empty() {
            if self.stats.values > 0 && self.mode != Mode::Validate {
                let eol = std::mem::take(&mut self.eol);
                self.emit(&eol);
                self.eol = eol;
            }
            self.stats.values += 1;
        }
    }

    fn open(&mut self, c: u8, obj: bool, at: u64) -> Result<(), JsonError> {
        if self.stack.len() >= crate::core::jsonnav::DEPTH_MAX {
            return Err(err(at, TOO_DEEP));
        }
        self.value_start();
        self.pending_open = Some(c);
        self.stack.push(obj);
        self.stats.max_depth = self.stats.max_depth.max(self.stack.len());
        Ok(())
    }

    fn close(&mut self, c: u8, obj: bool, at: u64) -> Result<(), JsonError> {
        match self.stack.pop() {
            Some(o) if o == obj => {}
            Some(true) => return Err(err(at, "Expected '}' to close the object")),
            Some(false) => return Err(err(at, "Expected ']' to close the array")),
            None => return Err(err(at, format!("Unexpected {}", describe(c)))),
        }
        if let Some(open) = self.pending_open.take() {
            self.emit(&[open, c]);
        } else {
            self.newline(self.stack.len());
            self.emit(&[c]);
        }
        self.st = St::After;
        Ok(())
    }

    fn end_number(&mut self, n: Num, at: u64) -> Result<(), JsonError> {
        match n {
            Num::Zero | Num::Int | Num::Frac | Num::ExpInt => {
                self.st = St::After;
                Ok(())
            }
            _ => Err(err(at, "Invalid number")),
        }
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<(), JsonError> {
        let base = self.pos;
        let mut i = 0usize;
        while i < data.len() {
            let at = base + i as u64;
            let b = data[i];
            match self.st {
                St::Str { key } => {
                    let rest = &data[i..];
                    let j = memchr::memchr2(b'"', b'\\', rest).unwrap_or(rest.len());
                    if let Some(k) = rest[..j].iter().position(|&c| c < 0x20) {
                        return Err(err(at + k as u64, CONTROL));
                    }
                    self.emit(&rest[..j]);
                    i += j;
                    if i < data.len() {
                        if data[i] == b'"' {
                            self.emit(b"\"");
                            self.st = if key { St::Colon } else { St::After };
                        } else {
                            self.emit(b"\\");
                            self.st = St::Esc { key };
                        }
                        i += 1;
                    }
                    continue;
                }
                St::Esc { key } => {
                    match b {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.st = St::Str { key },
                        b'u' => self.st = St::Hex { key, n: 0 },
                        _ => return Err(err(at, "Invalid escape in a string")),
                    }
                    self.emit(&[b]);
                }
                St::Hex { key, n } => {
                    if !b.is_ascii_hexdigit() {
                        return Err(err(at, "Invalid \\u escape in a string"));
                    }
                    self.emit(&[b]);
                    self.st = if n == 3 { St::Str { key } } else { St::Hex { key, n: n + 1 } };
                }
                St::Num(n) => {
                    if matches!(n, Num::Int | Num::Frac | Num::ExpInt) && b.is_ascii_digit() {
                        // a run of digits at once (the state stays)
                        let k = data[i..].iter().position(|c| !c.is_ascii_digit()).unwrap_or(data.len() - i);
                        self.emit(&data[i..i + k]);
                        i += k;
                        continue;
                    }
                    let next = match (n, b) {
                        (Num::Minus, b'0') => Some(Num::Zero),
                        (Num::Minus, b'1'..=b'9') => Some(Num::Int),
                        (Num::Int, b'0'..=b'9') => Some(Num::Int),
                        (Num::Zero | Num::Int, b'.') => Some(Num::Dot),
                        (Num::Dot | Num::Frac, b'0'..=b'9') => Some(Num::Frac),
                        (Num::Zero | Num::Int | Num::Frac, b'e' | b'E') => Some(Num::Exp),
                        (Num::Exp, b'+' | b'-') => Some(Num::ExpSign),
                        (Num::Exp | Num::ExpSign | Num::ExpInt, b'0'..=b'9') => Some(Num::ExpInt),
                        _ => None,
                    };
                    match next {
                        Some(s) => {
                            self.st = St::Num(s);
                            self.emit(&[b]);
                        }
                        None => {
                            self.end_number(n, at)?;
                            continue; // look at this byte again
                        }
                    }
                }
                St::Lit { word, i: k } => {
                    if b != word[k as usize] {
                        return Err(err(at, "Unknown word (expected true, false or null)"));
                    }
                    self.emit(&[b]);
                    self.st = if k as usize + 1 == word.len() { St::After } else { St::Lit { word, i: k + 1 } };
                }
                St::Slash => {
                    return Err(if matches!(b, b'/' | b'*') {
                        err(self.slash_at, COMMENTS)
                    } else {
                        self.bad(self.before_slash, b'/', self.slash_at)
                    });
                }
                st => {
                    if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                        if self.stack.is_empty() {
                            self.gap = true;
                            self.gap_nl |= b == b'\n';
                        }
                        i += 1;
                        continue;
                    }
                    if b == b'/' {
                        // `//` or `/*` starts a comment (JSONC); any other `/` is a mistake
                        match data.get(i + 1) {
                            Some(b'/' | b'*') => return Err(err(at, COMMENTS)),
                            Some(_) => return Err(self.bad(st, b, at)),
                            None => {
                                self.before_slash = st;
                                self.slash_at = at;
                                self.st = St::Slash;
                                i += 1;
                                continue;
                            }
                        }
                    }
                    match (st, b) {
                        (St::Value | St::ValueOrClose, b'{') => {
                            if self.stack.is_empty() {
                                self.bare = false;
                            }
                            self.open(b'{', true, at)?;
                            self.st = St::KeyOrClose;
                        }
                        (St::Value | St::ValueOrClose, b'[') => {
                            if self.stack.is_empty() {
                                self.bare = false;
                            }
                            self.open(b'[', false, at)?;
                            self.st = St::ValueOrClose;
                        }
                        (St::ValueOrClose, b']') | (St::After, b']') => self.close(b']', false, at)?,
                        (St::KeyOrClose, b'}') | (St::After, b'}') => self.close(b'}', true, at)?,
                        (St::Value | St::ValueOrClose, b'"') => {
                            if self.stack.is_empty() {
                                self.bare = false;
                            }
                            self.value_start();
                            self.emit(b"\"");
                            self.st = St::Str { key: false };
                        }
                        (St::KeyOrClose | St::Key, b'"') => {
                            self.value_start();
                            self.emit(b"\"");
                            self.st = St::Str { key: true };
                        }
                        (St::Value | St::ValueOrClose, b'-' | b'0'..=b'9') => {
                            self.bare = self.stack.is_empty();
                            self.value_start();
                            self.emit(&[b]);
                            self.st = St::Num(match b {
                                b'-' => Num::Minus,
                                b'0' => Num::Zero,
                                _ => Num::Int,
                            });
                        }
                        (St::Value | St::ValueOrClose, b't' | b'f' | b'n') => {
                            self.bare = self.stack.is_empty();
                            self.value_start();
                            self.emit(&[b]);
                            let word: &'static [u8] = match b {
                                b't' => b"true",
                                b'f' => b"false",
                                _ => b"null",
                            };
                            self.st = St::Lit { word, i: 1 };
                        }
                        (St::Colon, b':') => {
                            self.emit(if self.mode == Mode::Pretty { b": " } else { b":" });
                            self.st = St::Value;
                        }
                        (St::After, b',') if !self.stack.is_empty() => {
                            self.emit(b",");
                            self.newline(self.stack.len());
                            self.st = if *self.stack.last().unwrap() { St::Key } else { St::Value };
                        }
                        (St::After, _) if self.stack.is_empty() && !(self.bare && !self.gap) => {
                            // Another top-level value (JSON Lines): Check wants each on a line of its own.
                            if self.mode == Mode::Validate && !self.gap_nl {
                                return Err(err(at, SAME_LINE));
                            }
                            self.st = St::Value;
                            continue;
                        }
                        _ => return Err(self.bad(st, b, at)),
                    }
                }
            }
            i += 1;
        }
        self.pos += data.len() as u64;
        if let Some(e) = self.io_err.take() {
            return Err(err(self.pos, format!("{WRITE_FAILED}: {e}")));
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<Stats, JsonError> {
        let at = self.pos;
        if let St::Num(n) = self.st {
            self.end_number(n, at)?;
        }
        match self.st {
            St::After if self.stack.is_empty() => {}
            St::Value if self.stack.is_empty() && self.stats.values > 0 => {}
            St::Value if self.stack.is_empty() => return Err(err(at, "There is no JSON here")),
            St::Str { .. } | St::Esc { .. } | St::Hex { .. } => {
                return Err(err(at, "The file ends inside a string"));
            }
            St::Slash => return Err(self.bad(self.before_slash, b'/', self.slash_at)),
            _ => return Err(err(at, "The file ends before the JSON is complete")),
        }
        if self.mode == Mode::Pretty && self.stats.values > 0 {
            let eol = self.eol.clone();
            self.emit(&eol);
        }
        self.flush();
        if let Some(e) = self.io_err.take() {
            return Err(err(at, format!("{WRITE_FAILED}: {e}")));
        }
        Ok(self.stats)
    }
}

/// Runs `mode` over the whole snapshot (Check: also that it's UTF-8, on another thread meanwhile).
pub fn run<'w>(
    snap: &Snapshot,
    mode: Mode,
    indent: &[u8],
    eol: &[u8],
    w: Option<&'w mut dyn Write>,
    idx: Option<&'w mut IndexBuilder>,
    ctx: &Ctx,
) -> Result<Stats, JsonError> {
    let f = Formatter::new(mode, indent, eol, w, idx);
    if mode != Mode::Validate {
        return feed_all(snap, f, ctx);
    }
    let (r, bad) = beside_chars(snap, false, ctx, || feed_all(snap, f, ctx), |r| r.as_ref().err().map(|e| e.offset));
    match (r, bad) {
        (Err(e), Some((at, _))) if at < e.offset => Err(err(at, NOT_UTF8)),
        (Ok(_), Some((at, _))) => Err(err(at, NOT_UTF8)),
        (r, _) => r,
    }
}

/// Check: runs `markup` (reading the text's markup) while another thread looks for the first character
/// `CharCheck` refuses (`xml`: one XML doesn't allow, else bytes that aren't UTF-8), so it adds nothing to the time
/// Check takes: as a pass of its own it added a tenth on JSON with many characters past ASCII. `stopped` says where
/// `markup` stopped at a mistake (the other thread needn't look past it); the caller reports the first of the two.
pub(crate) fn beside_chars<R>(
    snap: &Snapshot,
    xml: bool,
    ctx: &Ctx,
    markup: impl FnOnce() -> R,
    stopped: impl FnOnce(&R) -> Option<u64>,
) -> (R, Option<(u64, BadChar)>) {
    use std::sync::atomic::{AtomicU64, Ordering};
    let stop = AtomicU64::new(u64::MAX);
    std::thread::scope(|scope| {
        let chars = scope.spawn(|| {
            let mut check = CharCheck::new(xml);
            let (mut pos, mut bad) = (0u64, None);
            while bad.is_none() && pos < snap.len() && pos < stop.load(Ordering::Relaxed) && !ctx.cancelled() {
                let end = (pos + (8 << 20)).min(snap.len());
                let mut at = pos;
                snap.chunks(pos, end, &mut |c| {
                    bad = check.feed(c, at);
                    at += c.len() as u64;
                    bad.is_none()
                });
                pos = end;
            }
            if pos >= snap.len() { bad.or_else(|| check.finish()) } else { bad }
        });
        let r = markup();
        if let Some(at) = stopped(&r) {
            stop.store(at, Ordering::Relaxed);
        }
        let bad = chars.join().unwrap_or(None);
        (r, bad)
    })
}

fn feed_all(snap: &Snapshot, mut f: Formatter, ctx: &Ctx) -> Result<Stats, JsonError> {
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

    fn fmt(mode: Mode, input: &str) -> Result<String, JsonError> {
        let mut out = Vec::new();
        {
            let mut f = Formatter::new(mode, b"  ", b"\n", Some(&mut out), None);
            // feed byte by byte to exercise chunk boundaries
            for b in input.as_bytes() {
                f.feed(std::slice::from_ref(b))?;
            }
            f.finish()?;
        }
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn pretty_and_minify() {
        let src = concat!(r#"{"a":1,"b":[true,false,null,-1.5e+3,"x\"y"#, "\\u00e9", r#""],"c":{},"d":[],"e":[{}]}"#);
        let pretty = fmt(Mode::Pretty, src).unwrap();
        assert_eq!(
            pretty,
            "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    false,\n    null,\n    -1.5e+3,\n    \"x\\\"y\\u00e9\"\n  ],\n  \"c\": {},\n  \"d\": [],\n  \"e\": [\n    {}\n  ]\n}\n"
        );
        assert_eq!(fmt(Mode::Minify, &pretty).unwrap(), src);
        // the pretty output parses as the same value
        let a: serde_json::Value = serde_json::from_str(src).unwrap();
        let b: serde_json::Value = serde_json::from_str(&pretty).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn json_lines() {
        let out = fmt(Mode::Minify, "{\"a\": 1}\n{\"a\": 2}\n\n[3]\n").unwrap();
        assert_eq!(out, "{\"a\":1}\n{\"a\":2}\n[3]");
        let mut f = Formatter::new(Mode::Validate, b"", b"\n", None, None);
        f.feed(b"1\n2\r\n  \"three\"").unwrap();
        assert_eq!(f.finish().unwrap().values, 3);
        // values glued together are mistakes, except after a string or a closing bracket
        for bad in ["01", "-01", "1-2", "truefalse", "0.5e3-1", "null1"] {
            assert!(fmt(Mode::Validate, bad).is_err(), "{bad}");
        }
        for ok in ["{}\n{}", "[1]\r\n[2]", "\"a\"\n\"b\"", "{\"a\":1}\n2"] {
            assert!(fmt(Mode::Validate, ok).is_ok(), "{ok}");
        }
        // Check: two values on one line are two documents run together, not JSON Lines (Format lays them out)
        for (bad, at) in [("{}{}", 2), ("[1] [2]", 4), ("1 2", 2), ("\"a\"\"b\"", 3), ("{\"a\":1}\n{} {}", 11)] {
            assert_eq!(fmt(Mode::Validate, bad).unwrap_err(), err(at, SAME_LINE), "{bad}");
        }
        assert_eq!(fmt(Mode::Minify, "{}{} [1]").unwrap(), "{}\n{}\n[1]");
    }

    #[test]
    fn check_wants_utf8() {
        let not = |at| err(at, NOT_UTF8);
        for (bad, at) in [
            (&b"\"\xff\""[..], 1),
            (b"[\"ab\xc3\"]", 4),
            (b"{\"k\xe9y\": 1}", 3),
            (b"[\"\xed\xa0\x80\"]", 2),
            (b"[\"\xf0\x9f\x98\"]", 2),
            (b"\"caf\xc3", 4),
        ] {
            for step in [1, 2, 3, bad.len()] {
                assert_eq!(fmt_in(Mode::Validate, bad, step).unwrap_err(), not(at), "{bad:?} in pieces of {step}");
            }
        }
        // whole characters, wherever a piece ends
        let good = "[\"é 日本 😀 \\u00e9\"]\n{\"ключ\": \"значение\"}".as_bytes();
        for step in 1..=good.len() {
            assert!(fmt_in(Mode::Validate, good, step).is_ok(), "in pieces of {step}");
        }
        // a mistake before the first byte that isn't UTF-8 is the one reported
        assert_eq!(fmt_in(Mode::Validate, b"[1 \"\xff\"]", 64).unwrap_err().msg, "Expected ',' or ']', found '\"'");
        // Format and Minify keep the bytes as they are
        assert_eq!(fmt_in(Mode::Minify, b"[ \"\xff\" ]", 3).unwrap(), b"[\"\xff\"]");
    }

    #[test]
    fn errors_point_at_the_problem() {
        let e = fmt(Mode::Validate, "{\"a\": 1 \"b\": 2}").unwrap_err();
        assert_eq!(e.offset, 8);
        assert!(e.msg.contains("Expected ','"), "{}", e.msg);
        assert_eq!(fmt(Mode::Validate, "[1, 2").unwrap_err().msg, "The file ends before the JSON is complete");
        assert!(fmt(Mode::Validate, "[01]").is_err());
        assert!(fmt(Mode::Validate, "[1.]").is_err());
        assert!(fmt(Mode::Validate, "[tru]").is_err());
        assert!(fmt(Mode::Validate, "{\"a\" 1}").unwrap_err().msg.contains("':'"));
        assert!(fmt(Mode::Validate, "\"a\nb\"").is_err());
        assert!(fmt(Mode::Validate, "[1}").is_err());
        assert!(fmt(Mode::Validate, "").is_err());
        assert!(fmt(Mode::Validate, "{\"a\":1,}").is_err());
        assert_eq!(fmt(Mode::Validate, "  [1, {\"x\": [2]}]  ").unwrap(), "");
    }

    #[test]
    fn numbers_at_end_of_input() {
        assert_eq!(fmt(Mode::Minify, "12").unwrap(), "12");
        assert_eq!(fmt(Mode::Minify, "[0, -0.5, 1e9]").unwrap(), "[0,-0.5,1e9]");
        assert!(fmt(Mode::Minify, "-").is_err());
    }

    #[test]
    fn comments_are_refused_clearly() {
        // (fed byte by byte, so the `/` always ends a chunk)
        for (src, at) in [("{\n  // size\n  \"a\": 1\n}", 4), ("/* c */ {}", 0), ("[1, /* x */ 2]", 4), ("{\"a\": 1} // end", 9)] {
            let e = fmt(Mode::Validate, src).unwrap_err();
            assert_eq!((e.offset, e.msg.as_str()), (at, COMMENTS), "{src}");
            let mut f = Formatter::new(Mode::Pretty, b"  ", b"\n", None, None);
            assert_eq!(f.feed(src.as_bytes()).unwrap_err().msg, COMMENTS, "{src} in one piece");
        }
        // any other `/` is just a mistake
        assert_eq!(fmt(Mode::Validate, "[1/2]").unwrap_err().msg, "Expected ',' or ']', found '/'");
        assert_eq!(fmt(Mode::Validate, "{\"a\":1}/").unwrap_err(), err(7, "Expected a value, found '/'"));
        assert_eq!(fmt(Mode::Validate, "{/}").unwrap_err().msg, "Expected a key in quotes, found '/'");
        assert_eq!(fmt(Mode::Validate, "1/").unwrap_err().msg, "Unexpected '/' after the value");
        // a slash inside a string is fine
        assert_eq!(fmt(Mode::Minify, "{\"url\": \"http://x/*y*/\"}").unwrap(), "{\"url\":\"http://x/*y*/\"}");
    }

    /// `input` run through `mode` in pieces of `step` bytes, as the app does it (`run`: Check looks at the
    /// characters on another thread).
    fn fmt_in(mode: Mode, input: &[u8], step: usize) -> Result<Vec<u8>, JsonError> {
        let mut b = crate::core::buffer::Buffer::new();
        for c in input.chunks(step.max(1)).rev() {
            b.insert(0, c);
        }
        let ctx = Ctx { cancel: Default::default(), progress: Default::default() };
        let mut out = Vec::new();
        run(&b.snapshot(), mode, b"\t", b"\r\n", Some(&mut out), None, &ctx)?;
        Ok(out)
    }

    #[test]
    fn long_strings_and_numbers_in_any_pieces() {
        // (strings and digits are taken a run at a time: the same result wherever a piece ends)
        let mut s = String::from("[");
        for i in 0..300 {
            let long = "ab\\\"c é\\u00e9 ".repeat(i % 9);
            let j = i + 1;
            s.push_str(&format!("{{\"k{i}\": \"{long}\", \"n\": -{j}{i}.{i}0e+{i}, \"x\": [{j}{i}{i}, \"\", 0]}},\n"));
        }
        s.push_str("123456789012345678901234567890]");
        let want_value: serde_json::Value = serde_json::from_str(&s).unwrap();
        for mode in [Mode::Pretty, Mode::Minify] {
            let whole = fmt_in(mode, s.as_bytes(), s.len()).unwrap();
            for step in [1, 3, 31, 33, 4096] {
                assert!(fmt_in(mode, s.as_bytes(), step).unwrap() == whole, "{mode:?} in pieces of {step}");
            }
            let value: serde_json::Value = serde_json::from_slice(&whole).unwrap();
            assert_eq!(value, want_value);
        }
        // a control character in a long string, wherever it is
        for at in [0, 5, 31, 32, 33, 100] {
            let mut bad = format!("{{\"a\": \"{}", "x".repeat(at)).into_bytes();
            let offset = bad.len() as u64;
            bad.extend_from_slice(b"\x01 and more text after it\"}");
            for step in [1, 7, bad.len()] {
                let e = fmt_in(Mode::Validate, &bad, step).unwrap_err();
                assert_eq!((e.offset, e.msg.as_str()), (offset, "Line break or control character inside a string"));
            }
        }
        assert!(fmt_in(Mode::Validate, b"[0123]", 2).is_err());
        assert!(fmt_in(Mode::Validate, b"[1.23e45, -0, 1E+2]", 1).is_ok());
    }

    #[test]
    fn deep_nesting_stops_indenting() {
        let s = format!("{}{}", "[".repeat(150), "]".repeat(150));
        let p = fmt(Mode::Pretty, &s).unwrap();
        let widest = p.lines().map(|l| l.len() - l.trim_start().len()).max().unwrap();
        assert_eq!(widest, MAX_INDENT * 2);
        assert_eq!(fmt(Mode::Minify, &p).unwrap(), s);
    }
}
