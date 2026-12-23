//! Editing a document, the same on every platform: the operations (typing over a selection, Backspace, Enter with
//! the indentation, comments, indenting, moving and duplicating lines, brackets, counts) work on the document and
//! return the new selection; the caller reveals the caret. Also the display segments a view cuts the text into
//! (`segment_in`: a whole line, or pieces of a long one cut on an 8 KiB grid) and the lexer states at checkpoints
//! that color what spans lines (`HlIndex`).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;

use crate::core::buffer::Snapshot;
use crate::core::csv;
use crate::core::document::{Change, Document, EditKind, Sel};
use crate::core::io::MEM_LIMIT;
use crate::core::job::Ctx;
use crate::core::lines::LineOp;
use crate::core::source::{IndexBuilder, Source, create_temp_file};
use crate::core::text::{self, Encoding, Eol, is_continuation, utf8_len};
use crate::highlight::{self, CommentStyle, Lang, State as HlState};

pub const SEG: u64 = 8192;
pub const HALF: u64 = SEG / 2;
/// How far before a grid point a long line may be cut at a space or comma instead.
pub const CUT_BACK: u64 = 256;
/// Documents up to this size get exact coloring of what spans lines (block comments, multi-line strings, tags...).
pub const HL_EXACT_MAX: u64 = 32 << 20;
/// How often lexer states are kept along the document.
pub const HL_CHECK: u64 = 16 << 10;
/// Line-based operations (indent, move lines...) refuse selections covering more lines than this.
pub const MAX_LINE_OPS: u64 = 200_000;
/// Duplicating and moving lines copy them: they refuse more text than this (a 300 MB line would otherwise be
/// copied into memory, and running out of it ends the program).
pub const COPY_MAX: u64 = 16 << 20;
/// Indenting rewrites the lines as one replacement up to this much text (bigger: line by line, in place).
pub const INDENT_AT_ONCE_MAX: u64 = 64 << 20;
pub const TOO_MANY_LINES: &str = "Select fewer lines for that (up to 200,000).";
const _: () = assert!(MAX_LINE_OPS == 200_000);
pub const TOO_MUCH_TEXT: &str = "That's too much text for this (more than 16 MB).";

/// What Tab and the automatic indentation insert: a tab character, or this many spaces per level. (In the session, a
/// tab's own when it was picked by hand: `"tabs"` or `{"spaces": 4}`.)
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Indent {
    Tabs,
    Spaces(u32),
}

impl Indent {
    /// One read from a file (the session): 1 to 16 spaces a level, as the settings' width.
    pub fn clamped(self) -> Indent {
        match self {
            Indent::Spaces(n) => Indent::Spaces(n.clamp(1, 16)),
            Indent::Tabs => Indent::Tabs,
        }
    }

    /// The text of one level.
    pub fn unit(self) -> Vec<u8> {
        match self {
            Indent::Tabs => b"\t".to_vec(),
            Indent::Spaces(n) => vec![b' '; n.max(1) as usize],
        }
    }
}

/// How a text is indented, judged from (up to) its first 10,000 lines: by tabs, or by spaces in steps of how many
/// columns (the most common step between neighbouring lines). None when it has no indented lines, or as many of
/// each kind.
pub fn detect_indent(text: &[u8]) -> Option<Indent> {
    let (mut tabs, mut spaces) = (0u32, 0u32);
    let mut steps = [0u32; 9];
    // (The start of the text counts as a line at column 0.)
    let mut prev: Option<usize> = Some(0);
    for line in text.split(|&b| b == b'\n').take(10_000) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let ws = line.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
        if ws == line.len() {
            continue; // blank
        }
        if line[0] == b'\t' {
            tabs += 1;
            prev = None;
            continue;
        }
        if line[..ws].contains(&b'\t') {
            prev = None;
            continue;
        }
        if ws > 1 {
            spaces += 1;
        }
        if let Some(p) = prev {
            // (A step of one is alignment, like the " * " of a block comment, not a level.)
            let d = ws.abs_diff(p);
            if (2..=8).contains(&d) {
                steps[d] += 1;
            }
        }
        prev = Some(ws);
    }
    if tabs > spaces {
        return Some(Indent::Tabs);
    }
    if spaces > tabs {
        // the most common step; on a tie the smaller one
        let (w, n) = (2..=8).map(|d| (d, steps[d])).fold((0, 0), |best, x| if x.1 > best.1 { x } else { best });
        return (n > 0).then_some(Indent::Spaces(w as u32));
    }
    None
}

/// A display segment: `[start, end)` is text without the line break; `eol` is the length of the line break after
/// `end` (0 when the segment continues the line, or at the end of the document).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seg {
    pub start: u64,
    pub end: u64,
    pub line_start: bool,
    pub line_end: bool,
    pub eol: u8,
}

impl Seg {
    pub fn next_start(&self) -> u64 {
        self.end + self.eol as u64
    }
}

/// The scrollbar's thumb: the share of the text the screen shows (0 to 1), for a screen of `rows` rows. Once the
/// lines are counted (`lines`), `rows` over the text's rows as its lines and length make them (each line a row at
/// least, and a row holding at most `per_row` bytes: word wrap's width, or a long line's piece without it), so the
/// thumb keeps one size wherever the text is (a screenful of one-character lines is as many rows as one of long
/// ones). Before that, the share of its bytes on screen (`bytes_shown`): nothing to count first in a huge file; so
/// too when the rows reckoned would all fit on screen but they don't (lines that wrap just past the width), and with
/// Settings → Size the scrollbar by the text on screen (`lines` None).
pub fn thumb_share(len: u64, lines: Option<u64>, rows: usize, per_row: u64, bytes_shown: u64) -> f64 {
    let len = len.max(1);
    let by_bytes = (bytes_shown as f64 / len as f64).min(1.0);
    match lines.filter(|&n| n > 0) {
        Some(n) => {
            let share = rows as f64 / n.max(len / per_row.max(1)) as f64;
            if share < 1.0 || bytes_shown >= len { share.min(1.0) } else { by_bytes }
        }
        None => by_bytes,
    }
}

/// How many segment and line starts' states `HlIndex` remembers (a few hundred KB).
const HL_MEMO_MAX: usize = 32 << 10;

/// Lexer states at checkpoints through the document (and at recent segment starts, worked out from the checkpoint or
/// the line start remembered before them), so coloring knows what a segment starts inside. An edit drops what comes
/// after it; it is worked out again when needed.
#[derive(Clone, Default)]
pub struct HlIndex {
    lang: Option<Lang>,
    pub len: u64,
    /// How many of the document's pending changes are already applied.
    pub seen: usize,
    checkpoints: Vec<(u64, HlState)>,
    /// Segment starts' states, and whether each is a line's start.
    memo: BTreeMap<u64, (HlState, bool)>,
    buf: Vec<u8>,
}

impl HlIndex {
    pub fn reset(&mut self) {
        self.lang = None;
        self.seen = 0;
        self.checkpoints.clear();
        self.memo.clear();
    }

    /// The text changed at `at`: states after it aren't known any more.
    pub fn edited(&mut self, at: u64) {
        let k = self.checkpoints.partition_point(|c| c.0 <= at);
        self.checkpoints.truncate(k);
        let _ = self.memo.split_off(&(at + 1));
    }

    /// The lexer's state at `off`, a segment's start (`line_start`: a line's).
    pub fn state_at(&mut self, doc: &Document, lang: Lang, off: u64, line_start: bool) -> HlState {
        let pending = doc.pending_changes();
        if pending.len() > self.seen {
            for c in &pending[self.seen..] {
                self.edited(c.at);
            }
            self.seen = pending.len();
            self.len = doc.len();
        }
        if self.lang != Some(lang) || self.len != doc.len() || self.checkpoints.is_empty() {
            self.reset();
            self.lang = Some(lang);
            self.len = doc.len();
            self.checkpoints.push((0, HlState::START));
        }
        if let Some(s) = self.memo.get(&off) {
            return s.0;
        }
        // Start from the checkpoint before `off`, or a line start remembered after it, never from another segment
        // start: a long line's segments are cut wherever the grid says, and a lexer that looks ahead (to a line's end,
        // say) can be off at such a cut; starting from it would carry that into everything after it. From a line start
        // it ends the same as from anything before it (the fuzzer checks lexing split at line breaks): paging down
        // lexes a page, not up to 16 KiB before each new line.
        let k = self.checkpoints.partition_point(|c| c.0 <= off) - 1;
        let (mut pos, mut st) = self.checkpoints[k];
        if off - pos > HL_CHECK && k + 1 == self.checkpoints.len() {
            // Far from anything known: keep checkpoints on the way, at line starts where possible.
            let (mut cp, mut cs) = self.checkpoints[k];
            while off - cp > HL_CHECK {
                self.buf.clear();
                doc.read_into(cp, cp + HL_CHECK, &mut self.buf);
                // after a line break, or (in a very long line) after a space, comma, ';' or '>' near the end, where
                // no token like "*/" or "-->" can be cut in two
                let cut = match memchr::memrchr(b'\n', &self.buf) {
                    Some(p) => p + 1,
                    None => self.buf.iter().rev().take(512).position(|&b| matches!(b, b' ' | b',' | b';' | b'>')).map_or(self.buf.len(), |p| self.buf.len() - p),
                };
                cs = highlight::lex(lang, &self.buf[..cut], cs, None);
                cp += cut as u64;
                self.checkpoints.push((cp, cs));
            }
            (pos, st) = (cp, cs);
        }
        if pos < off {
            if let Some((&p, &(s, _))) = self.memo.range(pos + 1..off).rev().find(|(_, v)| v.1) {
                (pos, st) = (p, s);
            }
        }
        if off > pos {
            self.buf.clear();
            doc.read_into(pos, off, &mut self.buf);
            // (a line at a time, each line start's state remembered on the way: paging up finds them)
            let mut from = 0;
            for nl in memchr::memchr_iter(b'\n', &self.buf) {
                st = highlight::lex(lang, &self.buf[from..=nl], st, None);
                from = nl + 1;
                self.memo.insert(pos + from as u64, (st, true));
            }
            st = highlight::lex(lang, &self.buf[from..], st, None);
        }
        if self.memo.len() > HL_MEMO_MAX {
            // (the nearest half stay, before here and after: the view is about to want them; by count, as a stretch of
            // short lines holds any number)
            let half = HL_MEMO_MAX / 4;
            let lo = self.memo.range(..off).rev().nth(half).map_or(0, |(&k, _)| k);
            let hi = self.memo.range(off..).nth(half).map_or(u64::MAX, |(&k, _)| k);
            self.memo.retain(|&k, _| k >= lo && k <= hi);
        }
        self.memo.insert(off, (st, line_start));
        st
    }
}

/// Output for a background transform: memory for small results, a self-deleting temp file for big ones. A result
/// that turns out bigger than it was thought to be (Format can make much more text than it's given) moves from
/// memory to a temp file once it passes `MEM_LIMIT`; one bigger than its limit (`limited`) is refused.
pub struct Sink {
    out: SinkOut,
    written: u64,
    max: u64,
}

enum SinkOut {
    Mem(Vec<u8>),
    File(BufWriter<File>, PathBuf),
}

/// What a limited `Sink` says when the result would be bigger than its limit.
pub const TOO_BIG: &str = "the result would be far bigger than the file (absurdly deep nesting?)";

/// The most a transform of `len` bytes may make (Format makes a few times as much; 64 times is absurd nesting, and
/// the disk would fill up next).
pub fn transform_max(len: u64) -> u64 {
    len.saturating_mul(64).saturating_add(64 << 20)
}

/// What to say when Format stopped writing its result (`msg`, which starts with `json::WRITE_FAILED`): when the
/// result was only too big (`TOO_BIG`), the rest of the text is checked first, and a mistake in it is what's said
/// (2 MB of `[` is broken JSON more than it's deep JSON). Err: that mistake (offset, message).
pub fn format_stopped(xml: bool, snap: &Snapshot, msg: String, ctx: &Ctx) -> Result<String, (u64, String)> {
    use crate::core::json::{self, Mode};
    if !msg.contains(TOO_BIG) {
        return Ok(msg);
    }
    let r = if xml {
        crate::core::xml::run(snap, Mode::Validate, b"", b"\n", None, None, ctx).map(|_| ()).map_err(|e| (e.offset, e.msg))
    } else {
        json::run(snap, Mode::Validate, b"", b"\n", None, None, ctx).map(|_| ()).map_err(|e| (e.offset, e.msg))
    };
    match r {
        Err(e) if !ctx.cancelled() => Err(e),
        _ => Ok(msg),
    }
}

impl Sink {
    pub fn new(len_hint: u64) -> io::Result<Sink> {
        Sink::limited(len_hint, u64::MAX)
    }

    /// A sink that refuses more than `max` bytes (an error saying `TOO_BIG`).
    pub fn limited(len_hint: u64, max: u64) -> io::Result<Sink> {
        let out = if len_hint <= MEM_LIMIT {
            SinkOut::Mem(Vec::with_capacity(len_hint as usize))
        } else {
            let (f, p) = create_temp_file()?;
            SinkOut::File(BufWriter::with_capacity(1 << 20, f), p)
        };
        Ok(Sink { out, written: 0, max })
    }

    pub fn finish(self, idx: IndexBuilder) -> io::Result<(Arc<Source>, u64)> {
        let nl = idx.newlines();
        match self.out {
            SinkOut::Mem(v) => Ok((Arc::new(Source::from_vec(v)), nl)),
            SinkOut::File(w, p) => {
                let f = w.into_inner().map_err(|e| e.into_error())?;
                let len = f.metadata()?.len();
                Ok((Arc::new(Source::from_file(f, len, p, true, Some(idx.finish()))), nl))
            }
        }
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_all(buf)?;
        Ok(buf.len())
    }
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.written += buf.len() as u64;
        if self.written > self.max {
            return Err(io::Error::other(TOO_BIG));
        }
        if let SinkOut::Mem(v) = &mut self.out {
            if (v.len() + buf.len()) as u64 > MEM_LIMIT {
                // (bigger than thought: on to a temp file, with what's there so far)
                let (f, p) = create_temp_file()?;
                let mut w = BufWriter::with_capacity(1 << 20, f);
                w.write_all(v)?;
                self.out = SinkOut::File(w, p);
            }
        }
        match &mut self.out {
            SinkOut::Mem(v) => {
                v.extend_from_slice(buf);
                Ok(())
            }
            SinkOut::File(w, _) => w.write_all(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match &mut self.out {
            SinkOut::Mem(_) => Ok(()),
            SinkOut::File(w, _) => w.flush(),
        }
    }
}

// ---- bookmarks ----

/// Bookmarks are the starts of the lines marked, in order (each view keeps its own). They follow edits: `map_marks`
/// with each change, then `tidy_marks`.
pub fn map_marks(marks: &mut [u64], c: &Change) {
    for m in marks.iter_mut() {
        *m = c.map(*m);
    }
}

/// After edits: each bookmark at the start of its line again (deleting a line break leaves one inside the line it
/// joined), in order, once.
pub fn tidy_marks(marks: &mut Vec<u64>, doc: &Document) {
    for m in marks.iter_mut() {
        *m = (*m).min(doc.len());
        if *m > 0 && doc.byte_at(*m - 1) != Some(b'\n') {
            *m = doc.line_start_of(*m);
        }
    }
    marks.sort_unstable();
    marks.dedup();
}

/// Changes that amount to one replacement (`del` bytes at `at` by `ins`): one change, or a deletion and an insertion
/// at one place (Undo and Redo log a replacement as those two, as `replace_range` does).
pub fn one_replacement(changes: &[Change]) -> Option<Change> {
    match changes {
        [c] => Some(*c),
        [d, i] if d.ins == 0 && i.del == 0 && i.at == d.at => Some(Change { at: d.at, del: d.del, ins: i.ins }),
        _ => None,
    }
}

/// Places in the text (the views' carets and tops, the bookmarks) as they were before an edit that may replace a range
/// holding them: Replace all, Format, the line tools, the case or indentation of everything, the Undo and Redo of
/// those. A view follows an edit by sending what was inside a replaced range to its start (the top of the text, for
/// a whole-text change): `spot` and `marks` put such a place back on its line and column when the text kept as many
/// lines, else at the same share of the range. Anything outside the range follows the edit as always.
pub struct Places {
    lines: Option<u64>,
    spots: Vec<(u64, Option<(u64, u64)>)>,
    marks: Vec<(u64, Option<u64>)>,
}

impl Places {
    pub fn of(doc: &Document, spots: &[u64], marks: &[u64]) -> Places {
        Places {
            lines: doc.line_count(),
            spots: spots.iter().map(|&o| (o, doc.place_of(o))).collect(),
            marks: marks.iter().map(|&m| (m, doc.line_of(m))).collect(),
        }
    }

    /// Where `old` (at `place`) goes after `r`, if it was inside the range `r` replaced (not one it only deleted).
    fn back(&self, doc: &Document, r: Change, old: u64, place: Option<(u64, u64)>) -> Option<u64> {
        if r.del == 0 || r.ins == 0 || old <= r.at || old >= r.at + r.del {
            return None;
        }
        let same = self.lines.is_some() && self.lines == doc.line_count();
        match place.filter(|_| same).and_then(|p| doc.offset_of_place(p)) {
            Some(o) => Some(o),
            None => Some(r.at + ((old - r.at) as u128 * r.ins as u128 / r.del as u128) as u64),
        }
    }

    /// Spot `k`'s place after the edit (`r`: what it replaced), when it was inside the range; None when it follows the
    /// edit as usual. (Never inside a character or a line break: `char_start`.)
    pub fn spot(&self, doc: &Document, r: Change, k: usize) -> Option<u64> {
        let &(old, place) = self.spots.get(k)?;
        self.back(doc, r, old, place).map(|p| char_start(doc, p.min(doc.len())))
    }

    /// A selection after the edit (spots `k` and `k + 1`: its anchor and caret), when an end of it was inside the
    /// range: as its caret only, as the text it covered is another now (Replace all after Find next mustn't leave a
    /// selection over new text, which the next key typed would replace). None: as the view's following left it.
    pub fn sel(&self, doc: &Document, r: Change, k: usize, now: Sel) -> Option<Sel> {
        match (self.spot(doc, r, k), self.spot(doc, r, k + 1)) {
            (None, None) => None,
            (_, Some(c)) => Some(Sel::at(c)),
            (Some(_), None) => Some(Sel::at(now.caret)),
        }
    }

    /// The bookmarks after the edit (on line starts, in order), when it replaced a range holding some; None: as the
    /// view's own following left them.
    pub fn marks(&self, doc: &Document, r: Change) -> Option<Vec<u64>> {
        let inside = |m: u64| r.del > 0 && r.ins > 0 && m > r.at && m < r.at + r.del;
        if !self.marks.iter().any(|&(m, _)| inside(m)) {
            return None;
        }
        let mut v: Vec<u64> = self
            .marks
            .iter()
            .map(|&(m, line)| match self.back(doc, r, m, line.map(|l| (l, 0))) {
                Some(p) => p,
                None => r.map(m),
            })
            .collect();
        tidy_marks(&mut v, doc);
        Some(v)
    }
}

/// Ctrl+F2: marks the caret's line, or unmarks it. Returns whether it's marked now.
pub fn toggle_mark(marks: &mut Vec<u64>, doc: &Document, caret: u64) -> bool {
    let at = doc.line_start_of(caret);
    match marks.binary_search(&at) {
        Ok(i) => {
            marks.remove(i);
            false
        }
        Err(i) => {
            marks.insert(i, at);
            true
        }
    }
}

/// F2 / Shift+F2: the first bookmark after the caret's line (before it), else round to the first (last).
pub fn next_mark(marks: &[u64], doc: &Document, caret: u64, forward: bool) -> Option<u64> {
    let line = doc.line_start_of(caret);
    if forward {
        marks.iter().copied().find(|&m| m > line).or(marks.first().copied())
    } else {
        marks.iter().rev().copied().find(|&m| m < line).or(marks.last().copied())
    }
}

/// The lines of a text as people count them: not the empty one after a last line break. None while they're counted.
pub fn text_lines(doc: &Document) -> Option<u64> {
    let n = doc.line_count()?;
    let len = doc.len();
    Some(if len > 0 && doc.byte_at(len - 1) == Some(b'\n') { n - 1 } else { n })
}

// ---- input methods ----

/// Text an input method is composing (Chinese, Japanese, Korean…), shown in the text at the caret until it's typed
/// or dropped. It's never in the document meanwhile: no undo step, nothing for the session, searches or screen
/// readers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Composing {
    pub text: String,
    /// Its clauses: `[start, end)` in `text` (bytes), and whether it's the one being converted (a thicker line).
    pub clauses: Vec<(usize, usize, bool)>,
    /// Where the input method's cursor is in `text` (bytes).
    pub cursor: usize,
}

impl Composing {
    /// Test mode: `<text>|<cursor>|<clauses>`, the cursor and the clauses' ends in characters, the clauses as
    /// `<end>` or `<end>*` (the one being converted), comma between (`にほんご|4|2*,4`). Without clauses, one.
    pub fn parse(s: &str) -> Composing {
        let mut p = s.split('|');
        let text = p.next().unwrap_or_default().to_string();
        let byte = |chars: usize| text.char_indices().nth(chars).map_or(text.len(), |(i, _)| i);
        let cursor = byte(p.next().and_then(|c| c.parse().ok()).unwrap_or(usize::MAX));
        let mut clauses = Vec::new();
        let mut start = 0;
        for c in p.next().unwrap_or_default().split(',').filter(|c| !c.is_empty()) {
            let end = byte(c.trim_end_matches('*').parse().unwrap_or(usize::MAX));
            clauses.push((start, end, c.ends_with('*')));
            start = end;
        }
        if clauses.is_empty() && !text.is_empty() {
            clauses.push((0, text.len(), false));
        }
        Composing { text, clauses, cursor }
    }

    /// Where the input method's list of candidates goes: under the clause being converted, else at the cursor
    /// (bytes in `text`).
    pub fn anchor(&self) -> usize {
        self.clauses.iter().find(|c| c.2).map_or(self.cursor, |c| c.0)
    }
}

// ---- column selection ----

/// A column selection (Alt+drag, Shift+Alt+arrows): the lines from `anchor`'s to `caret`'s (each a line and a column),
/// between their columns. A column counts characters from the line's start, a tab going on to the next stop and a
/// wide character taking two, as a monospace font shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub anchor: (u64, u32),
    pub caret: (u64, u32),
}

/// A column selection takes no more lines than this (each is worked on at every key).
pub const BLOCK_LINES_MAX: u64 = 100_000;
/// A column selection reaches no further right than this column: each of its lines on screen is read that far in at
/// every paint (Alt+drag past it stops there).
pub const BLOCK_COLS_MAX: u32 = 100_000;
pub const BLOCK_TOO_FAR: &str = "A column selection can't start that far into a line (column 100,000 at most).";
/// How much of a line the column helpers read at a time (a line can be hundreds of MB: they read only as far as the
/// column they're after).
const WALK_CHUNK: u64 = if cfg!(test) { 7 } else { 64 << 10 };

impl Block {
    pub fn at(line: u64, col: u32) -> Block {
        Block { anchor: (line, col), caret: (line, col) }
    }

    /// The first line and the last.
    pub fn lines(&self) -> (u64, u64) {
        (self.anchor.0.min(self.caret.0), self.anchor.0.max(self.caret.0))
    }

    /// The left column and the right (the same when it's a column of carets).
    pub fn cols(&self) -> (u32, u32) {
        (self.anchor.1.min(self.caret.1), self.anchor.1.max(self.caret.1))
    }
}

/// How many columns `c` takes at column `col`.
fn col_width(c: char, col: u32, tab: u32) -> u32 {
    if c == '\t' { tab.max(1) - col % tab.max(1) } else { crate::print::width(c) as u32 }
}

/// Where line `line` starts and ends (before its line break), without reading it.
fn line_span(doc: &Document, line: u64) -> Option<(u64, u64)> {
    let start = doc.line_start(line)?;
    let mut end = doc.next_newline(start).unwrap_or(doc.len());
    if end > start && doc.read(end - 1, end) == b"\r" {
        end -= 1;
    }
    Some((start, end))
}

/// From `at` (at column `c`) on to column `col`, not past `end` (the line's end): the place reached and its column,
/// short of `col` at the line's end or before a tab or wide character that would cross it. Reads the line only as
/// far as it goes, so a column near the start of a line of hundreds of MB costs a few KB.
fn walk_cols(doc: &Document, mut at: u64, mut c: u32, end: u64, col: u32, tab: u32) -> (u64, u32) {
    while at < end && c < col {
        let stop = (at + WALK_CHUNK).min(end);
        // (a character that starts before `stop` is read whole)
        let t = doc.read(at, (stop + 3).min(end));
        let lim = (stop - at) as usize;
        let mut k = 0usize;
        while k < lim && c < col {
            // (a byte that isn't UTF-8 is a column of its own, as it shows)
            let (ch, n) = text::decode_char(&t[k..]);
            let w = col_width(ch, c, tab);
            if c + w > col {
                return (at + k as u64, c);
            }
            c += w;
            k += n.max(1);
        }
        at += k as u64;
    }
    (at, c)
}

/// Where column `col` is in the line from `start` to `end`: the place, and the columns short of it at the line's
/// end (inside a tab or a wide character: its start).
fn place_of_col(doc: &Document, (start, end): (u64, u64), col: u32, tab: u32) -> (u64, u32) {
    let (at, c) = walk_cols(doc, start, 0, end, col, tab);
    (at, if at >= end { col.saturating_sub(c) } else { 0 })
}

/// Line `line`'s part between columns `l` and `r` (`l` <= `r`), and the columns short of `l` at the line's end.
fn line_part(doc: &Document, (start, end): (u64, u64), l: u32, r: u32, tab: u32) -> (u64, u64, u32) {
    let (a, c) = walk_cols(doc, start, 0, end, l, tab);
    let short = if a >= end { l.saturating_sub(c) } else { 0 };
    // (on from where `l` was found: the line is read once)
    let (e, _) = walk_cols(doc, a, c, end, r, tab);
    (a, e, short)
}

/// The column after the text `t` (from a line's start).
fn cols_of(t: &[u8], tab: u32) -> u32 {
    let (mut at, mut col) = (0, 0);
    while at < t.len() {
        // (a byte that isn't UTF-8 is a column of its own, as it shows)
        let (c, n) = text::decode_char(&t[at..]);
        col += col_width(c, col, tab);
        at += n.max(1);
    }
    col
}

/// The column `pos` is at in its line.
pub fn col_of(doc: &Document, pos: u64, tab: u32) -> u32 {
    cols_of(&doc.read(doc.line_start_of(pos), pos), tab)
}

/// Whether `pos` is further into its line than a column selection reaches (`BLOCK_COLS_MAX`): working out its column
/// would read all of the line before it (hundreds of MB in a minified file).
fn far_in_line(doc: &Document, pos: u64) -> bool {
    pos - doc.line_start_of(pos) > BLOCK_COLS_MAX as u64 * 4
}

/// The place in line `to` under `pos` (Up and Down with multiple cursors, Add cursor above or below): at its column
/// (`col`, or worked out), or, that far into a very long line (`far_in_line`), at the same distance from the line's
/// start in bytes.
fn under_in(doc: &Document, pos: u64, to: u64, col: Option<u32>, tab: u32) -> u64 {
    if far_in_line(doc, pos) {
        let into = pos - doc.line_start_of(pos);
        // (never inside a character: the line there may have wider ones)
        return doc.line_start(to).map_or(doc.len(), |s| char_start(doc, (s + into).min(doc.line_end_of(s))));
    }
    pos_at_col(doc, to, col.unwrap_or_else(|| col_of(doc, pos, tab)), tab)
}

/// The place at column `col` of line `line` (its end if the line is shorter).
pub fn pos_at_col(doc: &Document, line: u64, col: u32, tab: u32) -> u64 {
    line_span(doc, line).map_or(doc.len(), |span| place_of_col(doc, span, col, tab).0)
}

/// A column of carets at `caret` (Shift+Alt+arrows with no column selection yet), or why not: it's further into its
/// line than a column selection reaches (`BLOCK_COLS_MAX`; working out the column would read all of the line before).
pub fn block_at(doc: &Document, caret: u64, tab: u32) -> Result<Block, &'static str> {
    // (a column is a character: four bytes at most, but for marks that sit on another)
    if caret - doc.line_start_of(caret) > BLOCK_COLS_MAX as u64 * 4 {
        return Err(BLOCK_TOO_FAR);
    }
    let col = col_of(doc, caret, tab);
    if col > BLOCK_COLS_MAX {
        return Err(BLOCK_TOO_FAR);
    }
    Ok(Block::at(doc.line_of(caret).unwrap_or(0), col))
}

/// Each line's part of the block, top to bottom (a line shorter than the left column: an empty part at its end).
pub fn block_ranges(doc: &Document, b: &Block, tab: u32) -> Vec<(u64, u64)> {
    let ((first, last), (l, r)) = (b.lines(), b.cols());
    (first..=last)
        .filter_map(|line| {
            let (a, e, _) = line_part(doc, line_span(doc, line)?, l, r, tab);
            Some((a, e))
        })
        .collect()
}

/// The block's text: its lines' parts, a line break (`eol`) after each but the last. More than `COPY_MAX` of it:
/// `TOO_MUCH_TEXT` (a block can be 100,000 lines of 100,000 columns).
pub fn block_text(doc: &Document, b: &Block, tab: u32, eol: &[u8]) -> Result<Vec<u8>, &'static str> {
    let ranges = block_ranges(doc, b, tab);
    let size: u64 = ranges.iter().map(|(s, e)| e - s + eol.len() as u64).sum();
    if size > COPY_MAX {
        return Err(TOO_MUCH_TEXT);
    }
    let mut out = Vec::with_capacity(size as usize);
    for (k, (s, e)) in ranges.into_iter().enumerate() {
        if k > 0 {
            out.extend_from_slice(eol);
        }
        out.extend_from_slice(&doc.read(s, e));
    }
    Ok(out)
}

/// What a key does to every line of a column selection.
pub enum BlockEdit<'a> {
    /// The lines' parts replaced: by one text each (when there are as many as lines: Paste of a column), else by
    /// the first on every line. A line shorter than the column is padded with spaces up to it first.
    Put(Vec<&'a [u8]>),
    /// The lines' parts deleted; where there's none (a column of carets), the character before (Backspace) or after.
    Delete { back: bool },
}

/// Does `what` to every line of `b` (bottom to top, so the places above stay put), as one step to undo. Returns the
/// block after it: a column of carets after what was put (or where the parts were).
pub fn block_edit(doc: &mut Document, b: &Block, tab: u32, what: BlockEdit) -> Block {
    let ((first, last), (l, r)) = (b.lines(), b.cols());
    let before = Sel::at(pos_at_col(doc, b.caret.0, b.caret.1, tab));
    doc.seal();
    doc.begin(EditKind::Other, before);
    // (the column the carets end up in: as on the caret's own line)
    let mut col = l;
    for (k, line) in (first..=last).rev().map(|l| ((l - first) as usize, l)) {
        let Some(span) = line_span(doc, line) else { continue };
        let (start, end) = span;
        let (a, e, short) = line_part(doc, span, l, r, tab);
        let here = line == b.caret.0;
        match &what {
            BlockEdit::Put(texts) => {
                let text = texts.get(if texts.len() as u64 == last - first + 1 { k } else { 0 }).copied().unwrap_or(b"");
                if e > a {
                    doc.delete(a, e);
                }
                let mut ins = vec![b' '; short as usize];
                ins.extend_from_slice(text);
                if !ins.is_empty() {
                    doc.insert(a, &ins);
                }
                if here {
                    col = col_of(doc, a + ins.len() as u64, tab);
                }
            }
            BlockEdit::Delete { back } => {
                let range = match (e > a, *back) {
                    (true, _) => Some((a, e)),
                    // (a column of carets: the character before or after each; past a line's end, none)
                    (false, true) => (a > start && short == 0).then(|| (doc.prev_char(a), a)),
                    (false, false) => (a < end).then(|| (a, doc.next_char(a))),
                };
                match range {
                    Some((s, e)) => {
                        doc.delete(s, e);
                        if here {
                            col = col_of(doc, s, tab);
                        }
                    }
                    None if here && *back && r == l => col = l.saturating_sub(1),
                    None => {}
                }
            }
        }
    }
    let after = Block { anchor: (first, col), caret: (last, col) };
    doc.end(Sel::at(pos_at_col(doc, last, col, tab)));
    doc.seal();
    after
}

// ---- go back and forward ----

/// A place to go back to: a tab (its id) and a byte offset in its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spot {
    pub tab: u64,
    pub pos: u64,
}

/// A jump is a move to another tab, or more than this many lines away (or 64 KB), and more than a screenful: Page Up
/// and Page Down scroll, they don't jump.
pub const NAV_LINES: usize = 15;

/// Whether moving the caret from `a` to `b` in `doc` is a jump: more lines than `NAV_LINES` and than `screen` (the
/// lines the window shows).
pub fn far(doc: &Document, a: u64, b: u64, screen: usize) -> bool {
    let (a, b) = (a.min(b).min(doc.len()), a.max(b).min(doc.len()));
    b - a > 64 << 10 || doc.read(a, b).iter().filter(|&&c| c == b'\n').count() > NAV_LINES.max(screen)
}

/// Go back and Go forward (Alt+Left, Alt+Right; issue #11): the places the caret jumped away from, in any tab. The
/// app tells it where the caret is after each change (`note`); a place in a tab that closed is skipped. A place is a
/// byte offset: an edit since (its tab's text longer or shorter, the edit taken to be at the caret, as typing,
/// deleting and pasting are) moves the places after it, so they stay on their lines. Only the caret comes back, not a
/// selection.
#[derive(Debug, Default)]
pub struct Nav {
    back: Vec<Spot>,
    fwd: Vec<Spot>,
    here: Option<Spot>,
    /// Each tab's text's length when last noted.
    lens: std::collections::HashMap<u64, u64>,
}

impl Nav {
    /// Places kept each way.
    const MAX: usize = 100;

    /// `note_in` for a window `NAV_LINES` high.
    pub fn note(&mut self, now: Spot, doc: &Document) {
        self.note_in(now, doc, 0);
    }

    /// The caret is at `now` (in `doc`, its tab's text; the window shows `screen` lines): a jump away from the place
    /// before puts that on the back list (and forward's list goes, as in a browser).
    pub fn note_in(&mut self, now: Spot, doc: &Document, screen: usize) {
        let len = doc.len();
        if let Some(old) = self.lens.insert(now.tab, len).filter(|&old| old != len) {
            // (the edit was where the caret was: the places after it move with the text)
            let at = self.here.filter(|h| h.tab == now.tab).map_or(now.pos, |h| h.pos.min(now.pos));
            let delta = len as i64 - old as i64;
            for s in self.back.iter_mut().chain(self.fwd.iter_mut()).filter(|s| s.tab == now.tab && s.pos > at) {
                s.pos = ((s.pos as i64 + delta).max(at as i64) as u64).min(len);
            }
        }
        if let Some(h) = self.here.filter(|&h| h != now) {
            if h.tab != now.tab || far(doc, h.pos, now.pos, screen) {
                if self.back.last() != Some(&h) {
                    self.back.push(h);
                    if self.back.len() > Self::MAX {
                        self.back.remove(0);
                    }
                }
                self.fwd.clear();
            }
        }
        self.here = Some(now);
    }

    /// Go back (`back`) or forward from `now`: where to go, in a tab `open` says is still there. None: nowhere.
    pub fn go(&mut self, back: bool, now: Spot, open: impl Fn(u64) -> bool) -> Option<Spot> {
        let (from, to) = if back { (&mut self.back, &mut self.fwd) } else { (&mut self.fwd, &mut self.back) };
        while let Some(s) = from.pop() {
            if open(s.tab) && s != now {
                to.push(now);
                if to.len() > Self::MAX {
                    to.remove(0);
                }
                self.here = Some(s);
                return Some(s);
            }
        }
        None
    }
}

// ---- multiple cursors ----

/// The most cursors (each a caret or a selection) there can be at once.
pub const CARETS_MAX: usize = 10_000;
pub const TOO_MANY_CARETS: &str = "That would be more than 10,000 cursors.";
/// How far one Add next match looks for the next place, and the biggest text Select all matches searches.
pub const CARET_SEARCH_MAX: u64 = 64 << 20;

/// Multiple cursors (Edit → Multiple cursors, `Settings::multi_cursor`): the selections besides the main one
/// (`View::sel`), the newest last; the main one is the newest of all. Typing, deleting, pasting and moving work at
/// each (`multi_edit`, `move_carets`); anything else leaves only the main one. With none, nothing here runs.
#[derive(Clone, Debug, Default)]
pub struct Carets {
    pub more: Vec<Sel>,
    /// The document version they're for: once the text changed otherwise (undo, a command), only the main one is
    /// left (`follow`).
    pub version: u64,
    /// The column Add cursor above / below keeps (as Up and Down keep theirs).
    pub col: Option<u32>,
}

impl Carets {
    pub fn is_empty(&self) -> bool {
        self.more.is_empty()
    }

    pub fn clear(&mut self) {
        self.more.clear();
        self.col = None;
    }

    /// How many cursors there are, the main one included.
    pub fn count(&self) -> usize {
        self.more.len() + 1
    }

    /// After the text changed (`View::sync`): the cursors go if something else changed it.
    pub fn follow(&mut self, doc: &Document) {
        if self.more.is_empty() {
            return;
        }
        if doc.version != self.version {
            self.clear();
            return;
        }
        let len = doc.len();
        for s in &mut self.more {
            s.anchor = s.anchor.min(len);
            s.caret = s.caret.min(len);
        }
    }

    /// Every selection in the text's order, each with where it's from (None: the main one).
    pub fn ordered(&self, main: Sel) -> Vec<(Sel, Option<usize>)> {
        let mut v: Vec<(Sel, Option<usize>)> = self.more.iter().enumerate().map(|(i, s)| (*s, Some(i))).collect();
        v.push((main, None));
        v.sort_by_key(|(s, _)| (s.start(), s.end()));
        v
    }

    /// Cursors that meet or overlap become one: the newer.
    pub fn tidy(&mut self, main: &mut Sel) {
        if self.more.is_empty() {
            return;
        }
        let age = |from: Option<usize>| from.unwrap_or(usize::MAX);
        let mut kept: Vec<(Sel, Option<usize>)> = Vec::with_capacity(self.count());
        for (s, from) in self.ordered(*main) {
            match kept.last_mut() {
                Some(last) if meet(last.0, s) => {
                    if age(from) > age(last.1) {
                        *last = (s, from);
                    }
                }
                _ => kept.push((s, from)),
            }
        }
        kept.sort_by_key(|(_, from)| age(*from));
        if let Some((s, None)) = kept.pop() {
            *main = s;
        }
        self.more = kept.into_iter().map(|(s, _)| s).collect();
    }
}

/// Whether two selections (`a` starting no later than `b`) meet: carets at one place, or ranges that overlap or
/// hold the other.
fn meet(a: Sel, b: Sel) -> bool {
    if a.is_empty() || b.is_empty() { b.start() <= a.end() } else { b.start() < a.end() }
}

/// What a key does at every cursor (`multi_edit`).
pub enum MultiEdit<'a> {
    /// Each selection replaced by a text: one each when there are as many as cursors (Paste of as many lines),
    /// else the first everywhere.
    Put(Vec<&'a [u8]>),
    /// The selection deleted; where there's none, the character (or word) before (Backspace) or after.
    Delete { back: bool, word: bool },
    /// Enter: a line break with the line's indentation.
    Newline,
}

/// Does `what` at every cursor (the main one and `c`'s), as one step to undo (typing on continues it, as with one
/// cursor). Afterwards they're carets after what was put; cursors that meet become one.
pub fn multi_edit(doc: &mut Document, main: &mut Sel, c: &mut Carets, what: MultiEdit, kind: EditKind) {
    let order = c.ordered(*main);
    let n = order.len();
    let eol = eol(doc).to_vec();
    doc.begin_more(kind, *main, &c.more);
    let (mut delta, mut floor) = (0i64, 0u64);
    let mut after = Vec::with_capacity(n);
    for (k, (s, from)) in order.into_iter().enumerate() {
        let at = |p: u64| ((p as i64 + delta).max(0) as u64).max(floor);
        let (a, b) = (at(s.start()), at(s.end()));
        let mut put: Vec<u8> = Vec::new();
        let (da, db) = match &what {
            MultiEdit::Put(texts) => {
                put = texts.get(if texts.len() == n { k } else { 0 }).copied().unwrap_or(b"").to_vec();
                (a, b)
            }
            MultiEdit::Delete { .. } if b > a => (a, b),
            MultiEdit::Delete { back: true, word } => (if *word { doc.word_left(a) } else { back_from(doc, a) }.max(floor), a),
            MultiEdit::Delete { back: false, word } => (a, if *word { doc.word_right(a) } else { next_cluster(doc, a) }),
            MultiEdit::Newline => {
                let ls = doc.line_start_of(a);
                put = eol.clone();
                put.extend(doc.read(ls, a.min(ls + 4096)).iter().copied().take_while(|&b| b == b' ' || b == b'\t'));
                (a, b)
            }
        };
        if db > da {
            doc.delete(da, db);
        }
        if !put.is_empty() {
            doc.insert(da, &put);
        }
        let caret = da + put.len() as u64;
        after.push((Sel::at(caret), from));
        floor = caret;
        delta += put.len() as i64 - (db - da) as i64;
    }
    for (s, from) in after {
        match from {
            None => *main = s,
            Some(i) => c.more[i] = s,
        }
    }
    c.col = None;
    c.tidy(main);
    doc.end_more(*main, &c.more);
    c.version = doc.version;
}

/// The texts selected at the cursors, in the text's order with line breaks between (Copy and Cut with several);
/// None if nothing is selected, or if it's more than `COPY_MAX`.
pub fn multi_text(doc: &Document, main: Sel, c: &Carets) -> Option<Vec<u8>> {
    let parts: Vec<Sel> = c.ordered(main).into_iter().map(|(s, _)| s).filter(|s| !s.is_empty()).collect();
    let total: u64 = parts.iter().map(|s| s.end() - s.start()).sum();
    if parts.is_empty() || total > COPY_MAX {
        return None;
    }
    let mut out = Vec::new();
    for (k, s) in parts.iter().enumerate() {
        if k > 0 {
            out.extend_from_slice(eol(doc));
        }
        out.extend_from_slice(&doc.read(s.start(), s.end()));
    }
    Some(out)
}

/// Pasted text at several cursors: one line each when it has as many lines as there are cursors, else all of it at
/// each (`MultiEdit::Put`).
pub fn paste_parts(text: &[u8], cursors: usize) -> Vec<&[u8]> {
    let text = text.strip_suffix(b"\n").map(|t| t.strip_suffix(b"\r").unwrap_or(t)).unwrap_or(text);
    let lines: Vec<&[u8]> = text.split(|&b| b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).collect();
    if lines.len() == cursors && cursors > 1 { lines } else { vec![text] }
}

/// How a key moves the cursors (`move_carets`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaretMove {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    Home,
    End,
}

/// Moves the cursors by lines and characters, or grows their selections (`extend`): the ones besides the main one
/// always, and for Up, Down, Home and End the main one too (`main`; returns true then), by the same rule, so all of them
/// go the same way (the view's own rule goes by screen rows when lines wrap, which would put the main one somewhere
/// else). Left, Right and the word moves are the same for the view: it moves the main one (false).
pub fn move_carets(doc: &Document, main: &mut Sel, c: &mut Carets, how: CaretMove, extend: bool, tab: u32) -> bool {
    let last = doc.line_of(doc.len());
    let all = matches!(how, CaretMove::Up | CaretMove::Down | CaretMove::Home | CaretMove::End);
    let at = |s: Sel| {
        let p = match how {
            CaretMove::Left if !extend && !s.is_empty() => s.start(),
            CaretMove::Right if !extend && !s.is_empty() => s.end(),
            CaretMove::Left => prev_cluster(doc, s.caret),
            CaretMove::Right => next_cluster(doc, s.caret),
            CaretMove::WordLeft => doc.word_left(s.caret),
            CaretMove::WordRight => doc.word_right(s.caret),
            CaretMove::Up | CaretMove::Down => match (doc.line_of(s.caret), last) {
                (Some(l), Some(last)) => {
                    let to = if how == CaretMove::Up { l.checked_sub(1) } else { (l < last).then_some(l + 1) };
                    match to {
                        Some(to) => under_in(doc, s.caret, to, None, tab),
                        None if how == CaretMove::Up => 0,
                        None => doc.len(),
                    }
                }
                _ => s.caret,
            },
            // (where the indentation ends, and from there the line's start, as Home does with one)
            CaretMove::Home => {
                let ls = doc.line_start_of(s.caret);
                let head = doc.read(ls, (ls + 4096).min(doc.len()));
                let first = ls + head.iter().take_while(|&&b| b == b' ' || b == b'\t').count() as u64;
                if s.caret == first { ls } else { first }
            }
            CaretMove::End => doc.line_end_of(s.caret),
        };
        if extend { Sel::new(s.anchor, p) } else { Sel::at(p) }
    };
    for s in &mut c.more {
        *s = at(*s);
    }
    if all {
        *main = at(*main);
    }
    c.col = None;
    all
}

/// Add cursor above / below: a caret on the line above (below) the main one, at the column the first one had; it's
/// the main one then.
pub fn add_caret_line(doc: &Document, main: &mut Sel, c: &mut Carets, down: bool, tab: u32) -> Result<(), &'static str> {
    if c.count() >= CARETS_MAX {
        return Err(TOO_MANY_CARETS);
    }
    let (Some(line), Some(last)) = (doc.line_of(main.caret), doc.line_of(doc.len())) else {
        return Err("Still reading the file's lines — in a moment.");
    };
    let to = match (down, line) {
        (true, l) if l < last => l + 1,
        (false, l) if l > 0 => l - 1,
        _ => return Ok(()),
    };
    let to = if far_in_line(doc, main.caret) {
        under_in(doc, main.caret, to, None, tab)
    } else {
        let col = *c.col.get_or_insert_with(|| col_of(doc, main.caret, tab));
        under_in(doc, main.caret, to, Some(col), tab)
    };
    c.more.push(*main);
    *main = Sel::at(to);
    let keep = c.col;
    c.tidy(main);
    c.col = keep;
    c.version = doc.version;
    Ok(())
}

/// The main selection's text as a search (what Add next match and Select all matches look for): with nothing
/// selected, the word at the caret is selected first, and that's all (Some(None)).
fn caret_search(doc: &Document, main: &mut Sel) -> Result<Option<crate::core::search::Matcher>, &'static str> {
    if main.is_empty() {
        let (a, b) = doc.word_at(main.caret);
        let first = String::from_utf8_lossy(&doc.read(a, b.min(a + 4))).chars().next();
        if a == b || first.is_none_or(|ch| text::char_class(ch) != text::CharClass::Word) {
            return Err("Put the caret in a word, or select what to look for.");
        }
        *main = Sel::new(a, b);
        return Ok(None);
    }
    if main.end() - main.start() > 1 << 20 {
        return Err("That's too much to look for (more than 1 MB).");
    }
    let text = String::from_utf8(doc.read(main.start(), main.end())).map_err(|_| "Slate can only look for text.")?;
    let q = crate::core::search::Query { text, match_case: true, whole_word: false, regex: false };
    crate::core::search::Matcher::new(&q).map(Some).map_err(|_| "Slate can only look for text.")
}

/// Add next match (`skip`: Skip to next match): with nothing selected the word at the caret is selected; then each
/// time the next place with the main selection's text, after it (then from the start), is selected as well (instead,
/// skipping) and is the main one.
pub fn add_next_match(doc: &Document, main: &mut Sel, c: &mut Carets, skip: bool) -> Result<(), &'static str> {
    let Some(m) = caret_search(doc, main)? else {
        c.version = doc.version;
        return Ok(());
    };
    if !skip && c.count() >= CARETS_MAX {
        return Err(TOO_MANY_CARETS);
    }
    let taken: std::collections::HashSet<(u64, u64)> = c.ordered(*main).iter().map(|(s, _)| (s.start(), s.end())).collect();
    let len = doc.len();
    let (a, b) = (main.start(), main.end());
    let mut found = None;
    for (from, to) in [(b, (b + CARET_SEARCH_MAX).min(len)), (0, a.min(CARET_SEARCH_MAX))] {
        let mut at = from;
        while let Some((s, e)) = m.find_fwd(doc, at, to, None) {
            if !taken.contains(&(s, e)) {
                found = Some((s, e));
                break;
            }
            at = e.max(s + 1);
        }
        if found.is_some() {
            break;
        }
    }
    let Some((s, e)) = found else { return Err("No other match.") };
    if !skip {
        c.more.push(*main);
    }
    *main = Sel::new(s, e);
    c.tidy(main);
    c.version = doc.version;
    Ok(())
}

/// Select all matches: every place with the main selection's text (with nothing selected, the word at the caret's)
/// is selected; the main one stays the main one. Returns how many cursors there are.
pub fn all_matches(doc: &Document, main: &mut Sel, c: &mut Carets) -> Result<usize, &'static str> {
    if main.is_empty() {
        caret_search(doc, main)?;
    }
    if doc.len() > CARET_SEARCH_MAX {
        return Err("Select all matches works in texts up to 64 MB.");
    }
    let Some(m) = caret_search(doc, main)? else { return Ok(c.count()) };
    let (a, b) = (main.start(), main.end());
    let mut v = Vec::new();
    let mut too_many = false;
    m.each(doc, 0, doc.len(), None, 1 << 20, &mut |_, _, s, e| {
        if (s, e) != (a, b) {
            v.push(Sel::new(s, e));
        }
        too_many = v.len() >= CARETS_MAX;
        !too_many
    });
    if too_many {
        return Err(TOO_MANY_CARETS);
    }
    c.more = v;
    c.col = None;
    c.tidy(main);
    c.version = doc.version;
    Ok(c.count())
}

/// Cursors at line starts / ends: a caret at the start (end) of every line the main selection covers; the last
/// line's is the main one.
pub fn carets_on_lines(doc: &Document, main: &mut Sel, c: &mut Carets, ends: bool) -> Result<(), &'static str> {
    if main.is_empty() {
        return Err("Select the lines first.");
    }
    let starts = selected_lines(doc, *main).ok_or("Select fewer lines for that (up to 200,000).")?;
    if starts.len() > CARETS_MAX {
        return Err(TOO_MANY_CARETS);
    }
    let mut v: Vec<Sel> = starts.iter().map(|&p| Sel::at(if ends { doc.line_end_of(p) } else { p })).collect();
    let Some(last) = v.pop() else { return Ok(()) };
    c.more = v;
    c.col = None;
    *main = last;
    c.tidy(main);
    c.version = doc.version;
    Ok(())
}

/// After Undo (`undo`) or Redo put `main` back: the other cursors as that step had them (none if it had one cursor),
/// so typing at several cursors is undone with all of them back where they were (issue #5).
pub fn carets_after_undo(doc: &Document, main: &mut Sel, c: &mut Carets, undo: bool) {
    c.more = if undo { doc.undone_more() } else { doc.redone_more() }.to_vec();
    c.col = None;
    c.tidy(main);
    c.version = doc.version;
}

/// Ctrl+click with multiple cursors on: a caret added at `pos` (it's the main one then), or the cursor there taken
/// away (the main one's: the newest of the others is the main one then).
pub fn toggle_caret(doc: &Document, main: &mut Sel, c: &mut Carets, pos: u64) -> Result<(), &'static str> {
    let at = |s: &Sel| s.start() <= pos && pos <= s.end();
    if let Some(i) = c.more.iter().position(at) {
        c.more.remove(i);
    } else if at(main) {
        if let Some(s) = c.more.pop() {
            *main = s;
        }
    } else {
        if c.count() >= CARETS_MAX {
            return Err(TOO_MANY_CARETS);
        }
        c.more.push(*main);
        *main = Sel::at(pos);
    }
    c.col = None;
    c.tidy(main);
    c.version = doc.version;
    Ok(())
}

/// Ctrl+double-click with multiple cursors on: the word at `pos` (Ctrl+triple-click, `line`: its line) is one more
/// selection, the others kept. The click before it added a caret there (the main one, which becomes the word) or took
/// one away (the word is a new one then).
pub fn add_caret_word(doc: &Document, main: &mut Sel, c: &mut Carets, pos: u64, line: bool) -> Result<(), &'static str> {
    let (a, b) = if line {
        (doc.line_start_of(pos), doc.next_newline(pos).map_or(doc.len(), |p| p + 1))
    } else {
        doc.word_at(pos)
    };
    if !(main.start() <= pos && pos <= main.end()) {
        if c.count() >= CARETS_MAX {
            return Err(TOO_MANY_CARETS);
        }
        c.more.push(*main);
    }
    *main = Sel::new(a, b);
    c.col = None;
    c.tidy(main);
    c.version = doc.version;
    Ok(())
}

/// Remove last cursor: the main one goes, the newest of the others takes its place.
pub fn remove_last_caret(main: &mut Sel, c: &mut Carets) {
    if let Some(s) = c.more.pop() {
        *main = s;
    }
    c.col = None;
}

/// One search a tab of matching lines was made with: its matcher, whether it kept the lines without a match, and what
/// was searched for (for its name and note). A tab of lines filtered again has the searches in the order they ran.
#[derive(Clone)]
pub struct FilterStep {
    pub matcher: Arc<crate::core::search::Matcher>,
    pub invert: bool,
    pub query: String,
}

/// The lines of `snap` the searches of `steps` keep, one after the other (a tab of matching lines made again from the
/// text it came from, when that changed: a log that grew): their text, its line breaks, which line of `snap` each
/// one is, and what the last search found. Err: written nowhere, cancelled, or a step kept no line.
pub fn filter_again(
    steps: &[FilterStep],
    snap: Snapshot,
    ctx: &Ctx,
) -> io::Result<(Arc<Source>, u64, crate::core::search::LineMap, crate::core::search::Filtered)> {
    let mut snap = snap;
    let mut map: Option<crate::core::search::LineMap> = None;
    let mut last = None;
    for step in steps {
        let mut sink = Sink::new(snap.len())?;
        let mut idx = IndexBuilder::new();
        let found = step.matcher.filter_lines_to(&snap, step.invert, &mut sink, &mut idx, ctx)?;
        let (src, nl) = sink.finish(idx)?;
        map = Some(match &map {
            Some(outer) => found.map.through(outer),
            None => found.map.clone(),
        });
        snap = crate::core::buffer::Buffer::from_source(src.clone(), nl).snapshot();
        last = Some((src, nl, found));
    }
    let (Some((src, nl, found)), Some(map)) = (last, map) else { return Err(io::Error::other("no search")) };
    Ok((src, nl, map, found))
}

/// What a tab of matching lines says about itself: `lines` of the `total` lines of `name` have the search `q` (or don't).
pub fn filtered_note(lines: u64, total: Option<u64>, name: &str, q: &str, invert: bool, cut: bool) -> String {
    let verb = match (invert, lines == 1) {
        (false, true) => "has",
        (false, false) => "have",
        (true, true) => "doesn't have",
        (true, false) => "don't have",
    };
    let which = match total {
        Some(t) => format!("{} of the {} lines of {name}", group(lines), group(t)),
        None => format!("{} of {name}", plural(lines, "line", "lines")),
    };
    let cut = if cut { " (the first ones: there are too many to list)" } else { "" };
    format!("{which} {verb} “{q}”{cut}. Enter or a double-click goes to one there.")
}

/// Bookmarks as line numbers, to put back on the same lines with `marks_at_lines` after the whole text was replaced
/// by one whose lines are the same (line endings converted).
pub fn marks_as_lines(marks: &[u64], doc: &Document) -> Vec<u64> {
    marks.iter().filter_map(|&m| doc.line_of(m)).collect()
}

pub fn marks_at_lines(lines: &[u64], doc: &Document) -> Vec<u64> {
    let mut v: Vec<u64> = lines.iter().filter_map(|&l| doc.line_start(l)).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Text to insert for a newline in `doc`.
pub fn eol(doc: &Document) -> &'static [u8] {
    doc.eol.as_bytes()
}

/// The segment containing `off`, given `buf` = document bytes `[w0, w0 + buf.len())` covering at least
/// `[off - 2*SEG, off + 2*SEG + 4)` (clipped to the document).
pub fn segment_in(buf: &[u8], w0: u64, len: u64, off: u64) -> Seg {
    let w1 = w0 + buf.len() as u64;
    let at = |p: u64| buf[(p - w0) as usize];
    // A grid point is a boundary if its line started at least HALF bytes earlier and doesn't end right there.
    let valid = |g: u64| -> bool {
        if g == 0 || g >= len || g < w0 + HALF {
            return false;
        }
        let a = (g - HALF - w0) as usize;
        let b = ((g + 2).min(w1) - w0) as usize;
        memchr::memchr(b'\n', &buf[a..b]).is_none()
    };
    let snap = |g: u64| -> u64 {
        if g >= w1 || !is_continuation(at(g)) {
            return g;
        }
        for k in 1..=3u64 {
            if g < w0 + k {
                break;
            }
            let b = at(g - k);
            if !is_continuation(b) {
                return if utf8_len(b) as u64 > k { g - k } else { g };
            }
        }
        g
    };
    // Where a grid point actually cuts: just after the last space, comma or `}` shortly before it, so the cut looks
    // like an ordinary wrap; otherwise at the nearest character boundary. (Not after `]`: it would split the `]]>`
    // ending XML's CDATA, or Lua's `]]`.)
    let cut = |g: u64| -> u64 {
        let lo = g.saturating_sub(CUT_BACK).max(w0);
        let (a, b) = ((lo - w0) as usize, (g.min(w1) - w0) as usize);
        match buf[a..b].iter().rposition(|&c| matches!(c, b' ' | b'\t' | b',' | b'}')) {
            Some(i) => lo + i as u64 + 1,
            None => snap(g),
        }
    };
    let rel = (off - w0) as usize;
    let mut start = match memchr::memrchr(b'\n', &buf[..rel]) {
        Some(i) => Some(w0 + i as u64 + 1),
        None if w0 == 0 => Some(0),
        None => None,
    };
    let g1 = off / SEG * SEG;
    // The next grid point counts too when its cut lands at or before `off`.
    for g in [g1 + SEG, g1, g1.wrapping_sub(SEG)] {
        if g > off + CUT_BACK + 3 || g == 0 || !valid(g) {
            continue;
        }
        let b = cut(g);
        if b <= off {
            if start.is_none_or(|s| b > s) {
                start = Some(b);
            }
            break;
        }
    }
    let start = start.unwrap_or(w0);
    let line_start = start == 0 || (start > w0 && at(start - 1) == b'\n');
    // End: the line break, or the next grid boundary.
    let from = (start - w0) as usize;
    let nl = memchr::memchr(b'\n', &buf[from..]).map(|i| start + i as u64);
    let mut gend = None;
    let mut g = (start / SEG + 1) * SEG;
    while g < w1 && g <= start + 2 * SEG {
        if valid(g) {
            let b = cut(g);
            if b > start {
                gend = Some(b);
                break;
            }
        }
        g += SEG;
    }
    let content_end = nl.map(|p| if p > start && at(p - 1) == b'\r' { p - 1 } else { p });
    match (content_end, gend) {
        (Some(ce), Some(ge)) if ge < ce => Seg { start, end: ge, line_start, line_end: false, eol: 0 },
        (Some(ce), _) => {
            let p = nl.unwrap();
            Seg { start, end: ce, line_start, line_end: true, eol: (p + 1 - ce) as u8 }
        }
        (None, Some(ge)) => Seg { start, end: ge, line_start, line_end: false, eol: 0 },
        (None, None) => Seg { start, end: w1.min(len), line_start, line_end: w1 >= len, eol: 0 },
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Editing operations. They work on the document and return the new selection; the caller reveals the caret.

/// Replaces the selection with `text`.
pub fn replace_selection(doc: &mut Document, sel: Sel, text: &[u8], kind: EditKind) -> Sel {
    doc.begin(kind, sel);
    let a = sel.start();
    if !sel.is_empty() {
        doc.delete(a, sel.end());
    }
    doc.insert(a, text);
    let new = Sel::at(a + text.len() as u64);
    doc.end(new);
    new
}

/// Converts pasted text's line breaks to the document's.
pub fn normalize_eols(text: &[u8], eol: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + text.len() / 32);
    let mut i = 0;
    while i < text.len() {
        match text[i] {
            b'\r' => {
                out.extend_from_slice(eol);
                if text.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
            }
            b'\n' => out.extend_from_slice(eol),
            b => out.push(b),
        }
        i += 1;
    }
    out
}

/// The position after the character people see at `pos`: a letter with its accents, an emoji sequence, a flag
/// (Left/Right and Delete step over it whole). `\r\n` counts as one.
pub fn next_cluster(doc: &Document, pos: u64) -> u64 {
    let len = doc.len();
    if pos >= len {
        return len;
    }
    let b = doc.read(pos, (pos + 256).min(len));
    if matches!(b.first(), Some(b'\r' | b'\n')) {
        return doc.next_char(pos);
    }
    pos + text::cluster_len_at(&b).max(1) as u64
}

/// The text from shortly before `pos` (from its line's start when that's near) up to `pos`.
fn before(doc: &Document, pos: u64) -> Vec<u8> {
    let b = doc.read(pos.saturating_sub(256), pos);
    match memchr::memrchr(b'\n', &b) {
        Some(i) => b[i + 1..].to_vec(),
        None => b,
    }
}

/// The position before the character people see that ends at `pos`.
pub fn prev_cluster(doc: &Document, pos: u64) -> u64 {
    let b = before(doc, pos);
    if b.is_empty() || b.ends_with(b"\r") {
        return doc.prev_char(pos);
    }
    pos - text::cluster_len_before(&b).max(1) as u64
}

/// Where Backspace at `pos` deletes from: an emoji or a flag goes as a whole, an accented letter loses its last accent.
fn back_from(doc: &Document, pos: u64) -> u64 {
    let b = before(doc, pos);
    if b.is_empty() || b.ends_with(b"\r") { doc.prev_char(pos) } else { pos - text::backspace_len(&b).max(1) as u64 }
}

pub fn backspace(doc: &mut Document, sel: Sel, word: bool) -> Sel {
    if !sel.is_empty() {
        return replace_selection(doc, sel, b"", EditKind::Other);
    }
    if sel.caret == 0 {
        return sel;
    }
    let a = if word { doc.word_left(sel.caret) } else { back_from(doc, sel.caret) };
    doc.begin(if word { EditKind::Other } else { EditKind::Backspace }, sel);
    doc.delete(a, sel.caret);
    let new = Sel::at(a);
    doc.end(new);
    new
}

pub fn delete_forward(doc: &mut Document, sel: Sel, word: bool) -> Sel {
    if !sel.is_empty() {
        return replace_selection(doc, sel, b"", EditKind::Other);
    }
    if sel.caret >= doc.len() {
        return sel;
    }
    let b = if word { doc.word_right(sel.caret) } else { next_cluster(doc, sel.caret) };
    doc.begin(if word { EditKind::Other } else { EditKind::DeleteForward }, sel);
    doc.delete(sel.caret, b);
    doc.end(sel);
    Sel::at(sel.caret)
}

/// Enter: a line break plus the current line's indentation (one level more after `{` or `[`, and the closing
/// bracket moves to its own line). On a line holding nothing but indentation, that indentation moves to the new
/// line instead of staying behind as trailing spaces.
pub fn newline(doc: &mut Document, sel: Sel, indent_unit: &[u8]) -> Sel {
    let a = sel.start();
    let ls = doc.line_start_of(a);
    let head = doc.read(ls, a.min(ls + 4096));
    let indent: Vec<u8> = head.iter().copied().take_while(|&b| b == b' ' || b == b'\t').collect();
    if !indent.is_empty() && indent.len() as u64 == a - ls && doc.line_end_of(sel.end()) == sel.end() {
        let mut text = eol(doc).to_vec();
        text.extend_from_slice(&indent);
        let new = Sel::at(ls + text.len() as u64);
        doc.begin(EditKind::Other, sel);
        doc.delete(ls, sel.end());
        doc.insert(ls, &text);
        doc.end(new);
        return new;
    }
    let before = head.iter().rev().find(|&&b| b != b' ' && b != b'\t').copied();
    let after = doc.byte_at(sel.end());
    let mut text = eol(doc).to_vec();
    text.extend_from_slice(&indent);
    let mut caret_back = 0u64;
    if matches!(before, Some(b'{') | Some(b'[')) {
        text.extend_from_slice(indent_unit);
        let closes = matches!((before, after), (Some(b'{'), Some(b'}')) | (Some(b'['), Some(b']')));
        if closes {
            let tail_len = eol(doc).len() + indent.len();
            text.extend_from_slice(eol(doc));
            text.extend_from_slice(&indent);
            caret_back = tail_len as u64;
        }
    }
    let new = replace_selection(doc, sel, &text, EditKind::Other);
    Sel::at(new.caret - caret_back)
}

/// How far back `tag_close` reads for the elements still open.
const TAG_BACK: u64 = 64 << 10;

/// HTML's elements that never have a closing tag.
const VOID: &[&[u8]] = &[
    b"area", b"base", b"br", b"col", b"embed", b"hr", b"img", b"input", b"link", b"meta", b"param", b"source", b"track",
    b"wbr",
];

/// What typing a `>` or a `/` in HTML or XML adds (`tag_close`).
#[derive(Debug, PartialEq, Eq)]
pub enum TagAdd {
    /// The `>` ended an opening tag: its closing tag, after the caret.
    Close(Vec<u8>),
    /// The `/` of `</`: the name of the innermost element still open and a `>`, the caret after them.
    Finish(Vec<u8>),
}

/// Settings → Close HTML and XML tags as you type (discussion #2): what typing `typed` (`>` or `/`, just before `at`)
/// adds. The tags are read from up to `TAG_BACK` bytes back, starting in the state the lexer is in there (`state_at`),
/// so never inside a comment, CDATA, a script or a style. Nothing after `/>`, for HTML's void elements (`<br>`,
/// `<img>`…), when the same text follows already (for `</`: that element's closing tag), or when it can't tell.
pub fn tag_close(
    doc: &Document,
    at: u64,
    typed: u8,
    html: bool,
    state_at: impl FnOnce(&Document, u64) -> HlState,
) -> Option<TagAdd> {
    if at == 0 || at > doc.len() || !matches!(typed, b'>' | b'/') {
        return None;
    }
    // (from just after a line break or a `>` near the window's start, where the lexer's state is surely right)
    let mut from = at.saturating_sub(TAG_BACK);
    if from > 0 {
        let head = doc.read(from, (from + 4096).min(at));
        if let Some(p) = head.iter().position(|&b| b == b'\n' || b == b'>') {
            from += p as u64 + 1;
        }
    }
    let text = doc.read(from, at);
    if text.last() != Some(&typed) {
        return None;
    }
    let add = tag_scan(&text, highlight::markup_where(state_at(doc, from)), html)?;
    // (typed again in front of what it would add, or `</` right before that element's closing tag, added as its
    // opening tag was typed: nothing, rather than a second one)
    let what = match &add {
        TagAdd::Close(v) => v.clone(),
        TagAdd::Finish(v) => [&b"</"[..], v].concat(),
    };
    let after = doc.read(at, (at + what.len() as u64).min(doc.len()));
    (after != what && !matches!(&add, TagAdd::Finish(v) if doc.read(at, (at + v.len() as u64).min(doc.len())) == *v))
        .then_some(add)
}

/// After `>` or `/` was typed in HTML or XML, the caret at `at` just after it: what `tag_close` adds, as an edit of its
/// own (Undo takes it back first, then the typing). The selection then, or None when nothing was added.
pub fn close_tag_typed(
    doc: &mut Document,
    at: u64,
    typed: u8,
    html: bool,
    state_at: impl FnOnce(&Document, u64) -> HlState,
) -> Option<Sel> {
    let add = tag_close(doc, at, typed, html, state_at)?;
    doc.seal();
    let sel = match add {
        TagAdd::Close(t) => {
            replace_selection(doc, Sel::at(at), &t, EditKind::Other);
            Sel::at(at)
        }
        TagAdd::Finish(t) => replace_selection(doc, Sel::at(at), &t, EditKind::Other),
    };
    doc.seal();
    Some(sel)
}

/// `tag_close`'s reading of `t` (ending with the character typed), starting in `start`: the elements opened and not
/// closed yet, down to that character.
fn tag_scan(t: &[u8], start: highlight::MarkupWhere, html: bool) -> Option<TagAdd> {
    use highlight::MarkupWhere as W;
    let n = t.len();
    let typed = *t.last()?;
    let same = |a: &[u8], b: &[u8]| if html { a.eq_ignore_ascii_case(b) } else { a == b };
    // (what comes after a script's or a style's start tag: up to its end tag)
    let raw_end = |name: &[u8]| -> Option<&'static [u8]> {
        [&b"</script"[..], b"</style"].into_iter().find(|e| html && name.eq_ignore_ascii_case(&e[2..]))
    };
    let mut i = match start {
        W::Text => 0,
        W::Until(end) => find_in(t, 0, end, false)? + end.len(),
        W::Raw(end) => find_in(t, 0, end, true)?,
        W::Tag { quote, raw } => {
            // (a tag begun before: where it ends; the `>` typed ending it is one whose name isn't read)
            let gt = tag_end(t, 0, quote)?.ok()?;
            if gt + 1 == n {
                return None;
            }
            match raw {
                Some(end) => find_in(t, gt + 1, end, true)?,
                None => gt + 1,
            }
        }
    };
    let mut open: Vec<&[u8]> = Vec::new();
    while let Some(p) = memchr::memchr(b'<', &t[i.min(n)..]) {
        let lt = i + p;
        let next = t.get(lt + 1).copied().unwrap_or(0);
        if typed == b'/' && lt + 2 == n && next == b'/' {
            // `</` just typed: the innermost element still open
            let mut v = open.last()?.to_vec();
            v.push(b'>');
            return Some(TagAdd::Finish(v));
        }
        match next {
            b'!' => {
                let rest = &t[lt..];
                let (skip, end): (usize, &[u8]) = if rest.starts_with(b"<!--") {
                    (4, b"-->")
                } else if rest.starts_with(b"<![CDATA[") {
                    (9, b"]]>")
                } else {
                    (2, b">")
                };
                i = find_in(t, lt + skip, end, false)? + end.len();
            }
            b'?' => i = find_in(t, lt + 2, b"?>", false)? + 2,
            b'/' => {
                // a closing tag: its element, and any left open inside it, aren't open any more
                let e = tag_name_end(t, lt + 2);
                let gt = memchr::memchr(b'>', &t[e..])? + e;
                let name = &t[lt + 2..e];
                if let Some(k) = open.iter().rposition(|o| same(o, name)) {
                    open.truncate(k);
                }
                i = gt + 1;
            }
            c if c.is_ascii_alphabetic() || c == b'_' || c == b':' || c >= 0x80 => {
                let e = tag_name_end(t, lt + 1);
                let gt = match tag_end(t, e, None)? {
                    Ok(gt) => gt,
                    // (a `<` before its `>`: not a tag after all)
                    Err(k) => {
                        i = k;
                        continue;
                    }
                };
                let name = &t[lt + 1..e];
                let closed = t[gt - 1] == b'/' || (html && VOID.iter().any(|v| v.eq_ignore_ascii_case(name)));
                if gt + 1 == n {
                    // the `>` just typed ends it
                    if closed || typed != b'>' {
                        return None;
                    }
                    let mut v = b"</".to_vec();
                    v.extend_from_slice(name);
                    v.push(b'>');
                    return Some(TagAdd::Close(v));
                }
                i = gt + 1;
                if !closed {
                    open.push(name);
                    if let Some(end) = raw_end(name) {
                        i = find_in(t, i, end, true)?;
                    }
                }
            }
            _ => i = lt + 1,
        }
    }
    None
}

/// Where a tag's name starting at `i` ends.
fn tag_name_end(t: &[u8], mut i: usize) -> usize {
    while i < t.len() && (t[i].is_ascii_alphanumeric() || matches!(t[i], b'_' | b':' | b'-' | b'.') || t[i] >= 0x80) {
        i += 1;
    }
    i
}

/// From `i` inside a tag (in a quoted value with `quote`): where its `>` is (Err: a `<` outside quotes came first), or
/// None when the text ends first.
fn tag_end(t: &[u8], mut i: usize, mut quote: Option<u8>) -> Option<Result<usize, usize>> {
    while i < t.len() {
        let c = t[i];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'>' => return Some(Ok(i)),
            None if c == b'<' => return Some(Err(i)),
            None => {}
        }
        i += 1;
    }
    None
}

/// Where `what` is in `t` from `from` on (`fold`: in any letter case).
fn find_in(t: &[u8], from: usize, what: &[u8], fold: bool) -> Option<usize> {
    let mut i = from;
    while i + what.len() <= t.len() {
        let k = i + memchr::memchr(what[0], &t[i..])?;
        let hit = t.get(k..k + what.len()).is_some_and(|w| if fold { w.eq_ignore_ascii_case(what) } else { w == what });
        if hit {
            return Some(k);
        }
        i = k + 1;
    }
    None
}

/// Typing `}` or `]` with only indentation before it on the line (where Enter after `{` put one level more): the
/// line gets the indentation of the line with the matching `{` or `[`, or one level less when that isn't found
/// nearby. Done with the bracket as one step; None when there's nothing to change.
pub fn close_bracket(doc: &mut Document, sel: Sel, close: u8) -> Option<Sel> {
    let pos = sel.caret;
    let ls = doc.line_start_of(pos);
    if !sel.is_empty() || pos == ls || pos - ls > 4096 {
        return None;
    }
    let head = doc.read(ls, pos);
    if !head.iter().all(|&b| b == b' ' || b == b'\t') {
        return None;
    }
    let open = if close == b'}' { b'{' } else { b'[' };
    // (Without the bracket it closes, nothing tells what the indentation should be: typed as usual.)
    let o = matching_open(doc, ls, open, close)?;
    let ols = doc.line_start_of(o);
    let indent: Vec<u8> = doc.read(ols, o.min(ols + 4096)).into_iter().take_while(|&b| b == b' ' || b == b'\t').collect();
    if indent == head {
        return None;
    }
    let mut text = indent;
    text.push(close);
    let new = Sel::at(ls + text.len() as u64);
    doc.begin(EditKind::Other, sel);
    doc.delete(ls, pos);
    doc.insert(ls, &text);
    doc.end(new);
    Some(new)
}

/// The `open` bracket that a `close` typed at `before` would match (looking back up to 256 KB; brackets inside
/// strings or comments count too, which is good enough for indenting).
fn matching_open(doc: &Document, before: u64, open: u8, close: u8) -> Option<u64> {
    let from = before.saturating_sub(256 << 10);
    let text = doc.read(from, before);
    let mut depth = 0usize;
    for (i, &b) in text.iter().enumerate().rev() {
        if b == close {
            depth += 1;
        } else if b == open {
            if depth == 0 {
                return Some(from + i as u64);
            }
            depth -= 1;
        }
    }
    None
}

/// Typing `text` with overtype on (Insert): it replaces as many characters after the caret as it has, but not a
/// line break (at the end of a line it's added; a lone CR isn't one). A selection is replaced as usual. Characters
/// typed one after the other are one undo step, as with ordinary typing.
pub fn overtype(doc: &mut Document, sel: Sel, text: &[u8]) -> Sel {
    if !sel.is_empty() {
        return replace_selection(doc, sel, text, EditKind::Typing);
    }
    let pos = sel.caret;
    let mut end = pos;
    for _ in String::from_utf8_lossy(text).chars() {
        match doc.byte_at(end) {
            None | Some(b'\n') => break,
            Some(b'\r') if doc.byte_at(end + 1) == Some(b'\n') => break,
            _ => end = next_cluster(doc, end),
        }
    }
    doc.begin(EditKind::Typing, sel);
    doc.delete(pos, end);
    doc.insert(pos, text);
    let new = Sel::at(pos + text.len() as u64);
    doc.end(new);
    new
}

/// How far `matching_bracket` looks for the other bracket.
const BRACKET_REACH: u64 = 1 << 20;

/// The bracket just before `pos` (else the one just after it) and the bracket it pairs with: `(`, `[` and `{`
/// with their closing ones, up to 1 MB away. Brackets in strings and comments count too.
pub fn matching_bracket(doc: &Document, pos: u64) -> Option<(u64, u64)> {
    for p in [pos.checked_sub(1), Some(pos)].into_iter().flatten() {
        let Some(b) = doc.byte_at(p) else { continue };
        let (open, close, forward) = match b {
            b'(' => (b'(', b')', true),
            b'[' => (b'[', b']', true),
            b'{' => (b'{', b'}', true),
            b')' => (b'(', b')', false),
            b']' => (b'[', b']', false),
            b'}' => (b'{', b'}', false),
            _ => continue,
        };
        if let Some(q) = bracket_partner(doc, p, open, close, forward) {
            return Some((p, q));
        }
    }
    None
}

fn bracket_partner(doc: &Document, at: u64, open: u8, close: u8, forward: bool) -> Option<u64> {
    const CHUNK: u64 = 64 << 10;
    let mut depth = 0u64;
    if forward {
        let end = (at + 1 + BRACKET_REACH).min(doc.len());
        let mut a = at + 1;
        while a < end {
            let b = (a + CHUNK).min(end);
            for (i, &c) in doc.read(a, b).iter().enumerate() {
                if c == open {
                    depth += 1;
                } else if c == close {
                    if depth == 0 {
                        return Some(a + i as u64);
                    }
                    depth -= 1;
                }
            }
            a = b;
        }
    } else {
        let start = at.saturating_sub(BRACKET_REACH);
        let mut b = at;
        while b > start {
            let a = b.saturating_sub(CHUNK).max(start);
            for (i, &c) in doc.read(a, b).iter().enumerate().rev() {
                if c == close {
                    depth += 1;
                } else if c == open {
                    if depth == 0 {
                        return Some(a + i as u64);
                    }
                    depth -= 1;
                }
            }
            b = a;
        }
    }
    None
}

/// The brackets around `a..b` (a selection, or a caret where they're equal): the nearest pair whose opening bracket is
/// before `a` and whose closing one is at or after `b`, looking up to `BRACKET_REACH` back. As for
/// `matching_bracket`, a pair is `(`, `[` or `{` with its own closing one, and brackets in strings and comments count.
pub fn enclosing_brackets(doc: &Document, a: u64, b: u64) -> Option<(u64, u64)> {
    const CHUNK: u64 = 64 << 10;
    const PAIRS: [(u8, u8); 3] = [(b'(', b')'), (b'[', b']'), (b'{', b'}')];
    let start = a.saturating_sub(BRACKET_REACH);
    // (closing brackets met on the way back, each kind on its own: the opening ones they pair with are skipped)
    let mut depth = [0u64; 3];
    let mut end = a;
    while end > start {
        let s = end.saturating_sub(CHUNK).max(start);
        for (i, &c) in doc.read(s, end).iter().enumerate().rev() {
            let Some(k) = PAIRS.iter().position(|&(o, cl)| c == o || c == cl) else { continue };
            if c == PAIRS[k].1 {
                depth[k] += 1;
            } else if depth[k] > 0 {
                depth[k] -= 1;
            } else {
                let o = s + i as u64;
                // (a pair that ends inside the selection, or one never closed: the next one out)
                if let Some(q) = bracket_partner(doc, o, PAIRS[k].0, PAIRS[k].1, true).filter(|&q| q >= b) {
                    return Some((o, q));
                }
            }
        }
        end = s;
    }
    None
}

/// Edit → Go to matching bracket (Ctrl+M): where the caret goes. From a bracket next to it (the one before it
/// first, as `matching_bracket`), to the same side of the one it pairs with: after it when the caret was after this
/// one, else before it, so pressing it again comes back. With no bracket next to it, to the closing bracket of the
/// pair around it.
pub fn bracket_jump(doc: &Document, caret: u64) -> Option<u64> {
    if let Some((p, q)) = matching_bracket(doc, caret) {
        return Some(if p < caret { q + 1 } else { q });
    }
    enclosing_brackets(doc, caret, caret).map(|(_, q)| q)
}

/// Edit → Select inside brackets (Ctrl+Shift+M): what to select. Inside the pair at the caret (the one
/// `matching_bracket` highlights) or around the selection; when that's selected already, the brackets too; then
/// inside the next pair out, and so on.
pub fn bracket_select(doc: &Document, a: u64, b: u64) -> Option<(u64, u64)> {
    let at = if a == b { matching_bracket(doc, a).map(|(p, q)| (p.min(q), p.max(q))) } else { None };
    let (o, c) = match at {
        Some(pair) => pair,
        None => enclosing_brackets(doc, a, b)?,
    };
    Some(if (a, b) == (o + 1, c) { (o, c + 1) } else { (o + 1, c) })
}

/// Where line `line` (1-based, at most the last) and column `col` (in characters, 1-based, at most the line's end)
/// are; None while the document's lines are still being counted.
pub fn line_col_pos(doc: &Document, line: u64, col: Option<u64>) -> Option<u64> {
    let count = doc.line_count()?;
    let line = line.max(1).min(count.max(1));
    let ls = doc.line_start(line - 1).unwrap_or(0);
    Some(match col {
        Some(c) if c > 1 => skip_chars(doc, ls, doc.line_end_of(ls), c - 1),
        _ => ls,
    })
}

/// The place `n` characters after `from` (a character start), at most `end`. Characters are counted as the status
/// bar's column counts them (each byte that isn't a UTF-8 continuation byte starts one), a piece of text at a time,
/// so a column far into an 800 MB line is still quick.
pub fn skip_chars(doc: &Document, from: u64, end: u64, n: u64) -> u64 {
    let (mut left, mut pos, mut found) = (n, from, None);
    doc.chunks(from, end, &mut |c| {
        let here = bytecount::num_chars(c) as u64;
        if here <= left {
            left -= here;
            pos += c.len() as u64;
            return true;
        }
        // the start of character `left` (counting from 0) in this piece
        let i = c.iter().enumerate().filter(|(_, b)| !is_continuation(**b)).nth(left as usize).map_or(c.len(), |(i, _)| i);
        found = Some(pos + i as u64);
        false
    });
    found.unwrap_or(end)
}

/// A view's top kept from another version of the text (the session, the split's second view): on a character; one
/// that wasn't goes to its line's start, unless that's far back (a row of a very long line stays where it was).
pub fn top_kept(doc: &Document, top: u64) -> u64 {
    let t = char_start(doc, top);
    if t != top.min(doc.len()) {
        let ls = doc.line_start_of(t);
        if t - ls <= 64 << 10 {
            return ls;
        }
    }
    t
}

/// `pos`, moved back to the start of the character it falls in (and to the `\r` of a `\r\n`): a place from another
/// version of the text (a reopened tab, the session) never splits a character or a line break.
pub fn char_start(doc: &Document, pos: u64) -> u64 {
    let pos = pos.min(doc.len());
    let mut p = pos;
    while p > 0 && pos - p < 3 && doc.byte_at(p).is_some_and(is_continuation) {
        p -= 1;
    }
    if p > 0 && doc.byte_at(p) == Some(b'\n') && doc.byte_at(p - 1) == Some(b'\r') {
        p -= 1;
    }
    p
}

/// EditorConfig's `insert_final_newline` as a file is saved (`wanted`: it says so for that file): a line break (`eol`)
/// added at the end of a text that doesn't end with one, as an edit of its own (undone like any). Returns whether it
/// added one.
pub fn final_newline(doc: &mut Document, wanted: bool, eol: &[u8]) -> bool {
    let len = doc.len();
    if !wanted || len == 0 || matches!(doc.byte_at(len - 1), Some(b'\n' | b'\r')) {
        return false;
    }
    let sel = Sel::at(len);
    doc.begin(EditKind::Other, sel);
    doc.insert(len, eol);
    doc.end(sel);
    doc.seal();
    true
}

/// What EditorConfig's `p` says for indentation (`default_width` when it gives the kind and not the width), and for a
/// new (empty) document its line endings and encoding: (indentation, line endings, encoding).
pub fn editorconfig_of(p: &crate::editorconfig::Props, default_width: u32) -> (Option<Indent>, Option<Eol>, Option<Encoding>) {
    let indent = match (p.spaces, p.indent_size) {
        (Some(true), n) => Some(Indent::Spaces(n.unwrap_or(default_width))),
        (Some(false), _) => Some(Indent::Tabs),
        (None, Some(n)) => Some(Indent::Spaces(n)),
        (None, None) => None,
    };
    (indent, p.eol, p.charset)
}

/// Characters and words in a text (the status bar's counts).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub chars: u64,
    pub words: u64,
}

/// Counts characters and words of a text fed in pieces, which may cut a character in two. A word is a run of
/// characters that aren't spaces (as `wc -w` counts); characters are counted as the status bar's selection count
/// does (`\r\n` is two).
#[derive(Default)]
pub struct Counter {
    counts: Counts,
    in_word: bool,
    /// The start of a character the last piece ended in.
    partial: Vec<u8>,
}

impl Counter {
    pub fn feed(&mut self, data: &[u8]) {
        let mut i = 0;
        if !self.partial.is_empty() {
            let need = utf8_len(self.partial[0]);
            while self.partial.len() < need && i < data.len() && is_continuation(data[i]) {
                self.partial.push(data[i]);
                i += 1;
            }
            if self.partial.len() < need && i == data.len() {
                return;
            }
            let c = std::mem::take(&mut self.partial);
            self.char(&c);
        }
        while i < data.len() {
            let b = data[i];
            if b < 0x80 {
                self.counts.chars += 1;
                self.step(matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C));
                i += 1;
            } else if is_continuation(b) {
                // (a stray continuation byte: part of the word it's in, not a character of its own)
                self.step(false);
                i += 1;
            } else {
                let need = utf8_len(b);
                let mut j = i + 1;
                while j < data.len() && j < i + need && is_continuation(data[j]) {
                    j += 1;
                }
                if j == data.len() && j < i + need {
                    self.partial.extend_from_slice(&data[i..j]);
                    return;
                }
                self.char(&data[i..j]);
                i = j;
            }
        }
    }

    pub fn finish(mut self) -> Counts {
        if !self.partial.is_empty() {
            let c = std::mem::take(&mut self.partial);
            self.char(&c);
        }
        self.counts
    }

    fn char(&mut self, c: &[u8]) {
        self.counts.chars += 1;
        // the other Unicode spaces: U+0085, U+00A0, U+1680, U+2000..U+200A, U+2028, U+2029, U+202F, U+205F, U+3000
        let space = matches!(
            c,
            [0xC2, 0x85 | 0xA0]
                | [0xE1, 0x9A, 0x80]
                | [0xE2, 0x80, 0x80..=0x8A | 0xA8 | 0xA9 | 0xAF]
                | [0xE2, 0x81, 0x9F]
                | [0xE3, 0x80, 0x80]
        );
        self.step(space);
    }

    fn step(&mut self, space: bool) {
        if space {
            self.in_word = false;
        } else if !self.in_word {
            self.in_word = true;
            self.counts.words += 1;
        }
    }
}

/// Characters and words in `text`.
pub fn count(text: &[u8]) -> Counts {
    let mut c = Counter::default();
    c.feed(text);
    c.finish()
}

/// Line starts of the lines touched by the selection (a selection ending at a line start doesn't include that
/// line). None if there are too many.
pub fn selected_lines(doc: &Document, sel: Sel) -> Option<Vec<u64>> {
    let first = doc.line_start_of(sel.start());
    let mut last_pos = sel.end();
    if !sel.is_empty() && last_pos > first && doc.line_start_of(last_pos) == last_pos {
        last_pos -= 1;
    }
    let (Some(l0), Some(l1)) = (doc.line_of(first), doc.line_of(last_pos)) else { return None };
    if l1 - l0 > MAX_LINE_OPS {
        return None;
    }
    let mut v = Vec::with_capacity((l1 - l0 + 1) as usize);
    let mut p = first;
    loop {
        v.push(p);
        if v.len() as u64 > l1 - l0 {
            break;
        }
        match doc.next_newline(p) {
            Some(n) if n < last_pos => p = n + 1,
            _ => break,
        }
    }
    Some(v)
}

/// Replaces `[a, b)` with `text` as one undo step (from selection `before`) and returns the selection of the new
/// text.
pub fn replace_range(doc: &mut Document, before: Sel, a: u64, b: u64, text: &[u8]) -> Sel {
    doc.seal();
    doc.begin(EditKind::Other, before);
    doc.delete(a, b);
    doc.insert(a, text);
    let new = Sel::new(a, a + text.len() as u64);
    doc.end(new);
    doc.seal();
    new
}

/// Comments out the selected lines (or the caret's), or uncomments them when they all are. Says why not when it
/// can't (too many lines; a block comment can't go around text that has a comment end in it).
pub fn toggle_comment(doc: &mut Document, sel: Sel, style: CommentStyle) -> Result<Sel, String> {
    toggle_comment_with(doc, sel, style, INDENT_AT_ONCE_MAX)
}

/// `toggle_comment`, rewriting up to `at_once_max` bytes of lines as one replacement (more: line by line).
fn toggle_comment_with(doc: &mut Document, sel: Sel, style: CommentStyle, at_once_max: u64) -> Result<Sel, String> {
    let lines = selected_lines(doc, sel).ok_or(TOO_MANY_LINES)?;
    let (mut anchor, mut caret) = (sel.anchor, sel.caret);
    let start = sel.start();
    let ranged = !sel.is_empty();
    // Where an insertion moves a position: the selection's start stays before what's inserted at it.
    let ins = |p: &mut u64, at: u64, n: u64| {
        if *p > at || (*p == at && !(ranged && *p == start)) {
            *p += n;
        }
    };
    let del = |p: &mut u64, at: u64, n: u64| {
        if *p > at {
            *p = (*p).saturating_sub(n).max(at);
        }
    };
    match style {
        CommentStyle::Line(tok) | CommentStyle::AfterNumber(tok) => {
            let core = tok.trim_end().as_bytes();
            let numbered = matches!(style, CommentStyle::AfterNumber(_));
            let a = lines[0];
            let b = doc.line_end_of(*lines.last().unwrap_or(&a)).max(a);
            if b - a <= at_once_max {
                // one replacement: quick even for 200,000 lines (and so is its undo)
                return Ok(line_comment_at_once(doc, sel, a, b, core, numbered));
            }
            let wordy = core.last().is_some_and(|c| c.is_ascii_alphanumeric());
            // (line start, indentation, already commented) for each line that isn't blank
            let mut info = Vec::with_capacity(lines.len());
            for &ls in &lines {
                let le = doc.line_end_of(ls);
                let head = doc.read(ls, le.min(ls + 4096));
                let ind = text_start(&head, numbered);
                if ind == head.len() {
                    continue;
                }
                let rest = &head[ind..];
                let commented = rest.len() >= core.len()
                    && rest[..core.len()].eq_ignore_ascii_case(core)
                    && !(wordy && rest.get(core.len()).is_some_and(|c| !c.is_ascii_whitespace()));
                info.push((ls, ind as u64, commented));
            }
            if info.is_empty() {
                return Ok(sel);
            }
            let remove = info.iter().all(|x| x.2);
            let col = info.iter().map(|x| x.1).min().unwrap_or(0);
            doc.begin(EditKind::Other, sel);
            for &(ls, ind, _) in info.iter().rev() {
                if remove {
                    let at = ls + ind;
                    let mut n = core.len() as u64;
                    if doc.byte_at(at + n) == Some(b' ') {
                        n += 1;
                    }
                    doc.delete(at, at + n);
                    del(&mut anchor, at, n);
                    del(&mut caret, at, n);
                } else {
                    let at = ls + if numbered { ind } else { col };
                    let text = [core, b" "].concat();
                    doc.insert(at, &text);
                    ins(&mut anchor, at, text.len() as u64);
                    ins(&mut caret, at, text.len() as u64);
                }
            }
        }
        CommentStyle::Block(open, close) => {
            let (open, close) = (open.as_bytes(), close.as_bytes());
            let a = lines[0];
            let b = doc.line_end_of(*lines.last().unwrap_or(&a));
            if b - a > 16 << 20 {
                return Err("Too much text selected for that.".into());
            }
            let text = doc.read(a, b);
            let s = text.iter().position(|c| !c.is_ascii_whitespace());
            let Some(s) = s else { return Ok(sel) };
            let e = text.len() - text.iter().rev().position(|c| !c.is_ascii_whitespace()).unwrap_or(0);
            let body = &text[s..e];
            let commented = body.len() >= open.len() + close.len() && body.starts_with(open) && body.ends_with(close);
            let inner = if commented { &body[open.len()..body.len() - close.len()] } else { body };
            if memchr::memmem::find(inner, close).is_some() {
                // `<!-- a --> x <!-- b -->`: these comments don't nest, so neither removing nor adding one works
                let close = String::from_utf8_lossy(close);
                return Err(format!("These lines already have a comment end ({close}) in them, so they can't be commented as one block."));
            }
            doc.begin(EditKind::Other, sel);
            if commented {
                // remove the markers (and the space just inside each)
                let lead = inner.first() == Some(&b' ');
                let trail = inner.len() > lead as usize && inner.last() == Some(&b' ');
                let ce = a + e as u64;
                let cn = close.len() as u64 + trail as u64;
                doc.delete(ce - cn, ce);
                del(&mut anchor, ce - cn, cn);
                del(&mut caret, ce - cn, cn);
                let os = a + s as u64;
                let on = open.len() as u64 + lead as u64;
                doc.delete(os, os + on);
                del(&mut anchor, os, on);
                del(&mut caret, os, on);
            } else {
                let ce = a + e as u64;
                let end = [b" ", close].concat();
                doc.insert(ce, &end);
                if anchor >= ce && !(ranged && anchor == start) {
                    anchor += end.len() as u64;
                }
                if caret >= ce && !(ranged && caret == start) {
                    caret += end.len() as u64;
                }
                let os = a + s as u64;
                let begin = [open, b" "].concat();
                doc.insert(os, &begin);
                ins(&mut anchor, os, begin.len() as u64);
                ins(&mut caret, os, begin.len() as u64);
            }
        }
    }
    let new = Sel::new(anchor, caret);
    doc.end(new);
    Ok(new)
}

/// Where a line's text starts: after its indentation, and when `numbered` also after the line number before it and
/// the spaces after that (PPCL's `00010     SET(…)`, and `# 00010     SET(…)` for a line that's turned off).
pub fn text_start(line: &[u8], numbered: bool) -> usize {
    let ws = |i: usize| i + line[i..].iter().take_while(|&&c| c == b' ' || c == b'\t').count();
    let s = ws(0);
    let n = if line.get(s) == Some(&b'#') { ws(s + 1) } else { s };
    let d = n + line[n..].iter().take_while(|c| c.is_ascii_digit()).count();
    if numbered && d > n && matches!(line.get(d), None | Some(b' ' | b'\t')) { ws(d) } else { s }
}

/// Line comments added to (or taken from) the whole lines in `[a, b)`, as one replacement of their text (see
/// `toggle_comment`).
fn line_comment_at_once(doc: &mut Document, sel: Sel, a: u64, b: u64, core: &[u8], numbered: bool) -> Sel {
    let text = doc.read(a, b);
    let wordy = core.last().is_some_and(|c| c.is_ascii_alphanumeric());
    // (offset in `text`, indentation, already commented) for each line that isn't blank
    let mut info = Vec::new();
    let mut off = 0usize;
    for line in text.split(|&c| c == b'\n') {
        let content = line.strip_suffix(b"\r").unwrap_or(line);
        let head = &content[..content.len().min(4096)];
        let ind = text_start(head, numbered);
        if ind < head.len() {
            let rest = &head[ind..];
            let commented = rest.len() >= core.len()
                && rest[..core.len()].eq_ignore_ascii_case(core)
                && !(wordy && rest.get(core.len()).is_some_and(|c| !c.is_ascii_whitespace()));
            info.push((off, ind, commented));
        }
        off += line.len() + 1;
    }
    if info.is_empty() {
        return sel;
    }
    let remove = info.iter().all(|x| x.2);
    let col = info.iter().map(|x| x.1).min().unwrap_or(0);
    // the new text, and where in the document it grows or shrinks by how much
    let mut out = Vec::with_capacity(text.len() + if remove { 0 } else { info.len() * (core.len() + 1) });
    let mut edits: Vec<(u64, i64)> = Vec::with_capacity(info.len());
    let mut copied = 0usize;
    for &(off, ind, _) in &info {
        if remove {
            let at = off + ind;
            let n = core.len() + (text.get(at + core.len()) == Some(&b' ')) as usize;
            out.extend_from_slice(&text[copied..at]);
            copied = at + n;
            edits.push((a + at as u64, -(n as i64)));
        } else {
            let at = off + if numbered { ind } else { col };
            out.extend_from_slice(&text[copied..at]);
            out.extend_from_slice(core);
            out.push(b' ');
            copied = at;
            edits.push((a + at as u64, core.len() as i64 + 1));
        }
    }
    out.extend_from_slice(&text[copied..]);
    let keep = (!sel.is_empty()).then_some(sel.start());
    let new = Sel::new(map_through(&edits, sel.anchor, keep), map_through(&edits, sel.caret, keep));
    doc.begin(EditKind::Other, sel);
    doc.delete(a, b);
    doc.insert(a, &out);
    doc.end(new);
    new
}

/// Where position `p` ends up after `edits` ((where, size change), in order, not overlapping): inside removed
/// text it moves to where that was; at an insertion it moves past it, unless it's `keep` (where a selection
/// starts, which stays before what's inserted there).
fn map_through(edits: &[(u64, i64)], p: u64, keep: Option<u64>) -> u64 {
    let k = edits.partition_point(|e| e.0 < p);
    let mut shift: i64 = edits[..k].iter().map(|e| e.1).sum();
    if let Some(&(at, d)) = k.checked_sub(1).map(|j| &edits[j]) {
        if d < 0 && p < at + d.unsigned_abs() {
            return (at as i64 + shift - d) as u64;
        }
    }
    if let Some(&(at, d)) = edits.get(k) {
        if at == p && d > 0 && keep != Some(p) {
            shift += d;
        }
    }
    (p as i64 + shift) as u64
}

/// Indents (or outdents) the selected lines by one level of `ind` (outdent removes a tab, or up to that many
/// spaces). The lines are rewritten as one replacement, so even 200,000 lines take one quick step (and one quick
/// undo).
pub fn indent_lines(doc: &mut Document, sel: Sel, ind: Indent, tab_size: u32, outdent: bool) -> Result<Sel, &'static str> {
    let lines = selected_lines(doc, sel).ok_or(TOO_MANY_LINES)?;
    let unit = ind.unit();
    let width = match ind {
        Indent::Spaces(n) => n,
        Indent::Tabs => tab_size,
    }
    .max(1) as usize;
    let a = lines[0];
    let b = doc.line_end_of(*lines.last().unwrap()).max(a);
    if b - a > INDENT_AT_ONCE_MAX {
        // (Huge lines: change each one where it is instead of copying them all.)
        return Ok(indent_each(doc, sel, &lines, &unit, width, outdent));
    }
    let text = doc.read(a, b);
    let mut out = Vec::with_capacity(text.len() + if outdent { 0 } else { lines.len() * unit.len() });
    // Each line's start in the document and how much the line grows (or shrinks) there.
    let mut starts = Vec::with_capacity(lines.len());
    let mut deltas: Vec<i64> = Vec::with_capacity(lines.len());
    let mut off = a;
    for line in text.split(|&c| c == b'\n') {
        starts.push(off);
        off += line.len() as u64 + 1;
        let delta = if outdent {
            let n = if line.first() == Some(&b'\t') { 1 } else { line.iter().take(width).take_while(|&&c| c == b' ').count() };
            out.extend_from_slice(&line[n..]);
            -(n as i64)
        } else if lines.len() > 1 && matches!(line, [] | [b'\r']) {
            // empty lines stay empty
            out.extend_from_slice(line);
            0
        } else {
            out.extend_from_slice(&unit);
            out.extend_from_slice(line);
            unit.len() as i64
        };
        deltas.push(delta);
        out.push(b'\n');
    }
    out.pop();
    if deltas.iter().all(|&d| d == 0) {
        return Ok(sel);
    }
    // Where a position moves: along with the changes at the line starts before it, and at its own line's start
    // (outdenting stops at the line start; indenting moves it along, unless it's where a selection starts, which
    // stays before the new indentation).
    let mut before = vec![0i64; deltas.len()];
    for k in 1..deltas.len() {
        before[k] = before[k - 1] + deltas[k - 1];
    }
    let map = |p: u64| -> u64 {
        let k = starts.partition_point(|&s| s <= p).max(1) - 1;
        let (s, d) = (starts[k] as i64, deltas[k]);
        let p = p as i64;
        let own = if d < 0 {
            (p + d).max(s) - p
        } else if p > s || sel.is_empty() || p != sel.start() as i64 {
            d
        } else {
            0
        };
        (p + before[k] + own) as u64
    };
    let new = Sel::new(map(sel.anchor), map(sel.caret));
    doc.begin(EditKind::Other, sel);
    doc.delete(a, b);
    doc.insert(a, &out);
    doc.end(new);
    Ok(new)
}

/// `indent_lines` one line at a time (for selections with lines too long to copy).
fn indent_each(doc: &mut Document, sel: Sel, lines: &[u64], unit: &[u8], width: usize, outdent: bool) -> Sel {
    doc.begin(EditKind::Other, sel);
    let mut anchor = sel.anchor;
    let mut caret = sel.caret;
    let adjust = |p: &mut u64, at: u64, delta: i64| {
        if *p >= at {
            *p = (*p as i64 + delta).max(at as i64) as u64;
        }
    };
    // Work from the last line up so earlier offsets stay valid.
    for &ls in lines.iter().rev() {
        if outdent {
            let head = doc.read(ls, ls + width as u64);
            let n = if head.first() == Some(&b'\t') {
                1
            } else {
                head.iter().take_while(|&&b| b == b' ').count()
            };
            if n > 0 {
                doc.delete(ls, ls + n as u64);
                adjust(&mut anchor, ls, -(n as i64));
                adjust(&mut caret, ls, -(n as i64));
            }
        } else {
            let line_empty = doc.line_end_of(ls) == ls;
            if line_empty && lines.len() > 1 {
                continue;
            }
            doc.insert(ls, unit);
            if anchor > ls || (anchor == ls && (sel.is_empty() || anchor != sel.start())) {
                anchor += unit.len() as u64;
            }
            if caret > ls || (caret == ls && (sel.is_empty() || caret != sel.start())) {
                caret += unit.len() as u64;
            }
        }
    }
    let new = Sel::new(anchor, caret);
    doc.end(new);
    new
}

/// The indentation to insert for Tab at `pos`: a tab, or spaces up to the next multiple of the indent width (tabs
/// before `pos` count as `tab_size` columns).
pub fn tab_text(doc: &Document, pos: u64, ind: Indent, tab_size: u32) -> Vec<u8> {
    let Indent::Spaces(width) = ind else { return b"\t".to_vec() };
    let (width, tab_size) = (width.max(1), tab_size.max(1));
    let ls = doc.line_start_of(pos);
    let head = doc.read(pos.saturating_sub(1024).max(ls), pos);
    let mut col = 0u32;
    for c in String::from_utf8_lossy(&head).chars() {
        col = if c == '\t' { (col / tab_size + 1) * tab_size } else { col + 1 };
    }
    vec![b' '; (width - col % width) as usize]
}

/// Duplicates the selection, or the current line when nothing is selected.
pub fn duplicate(doc: &mut Document, sel: Sel) -> Result<Sel, &'static str> {
    let (a, b) = if sel.is_empty() { (doc.line_start_of(sel.caret), doc.line_end_of(sel.caret)) } else { (sel.start(), sel.end()) };
    if b - a > COPY_MAX {
        return Err(TOO_MUCH_TEXT);
    }
    doc.begin(EditKind::Other, sel);
    let new = if sel.is_empty() {
        let ls = doc.line_start_of(sel.caret);
        let le = doc.line_end_of(sel.caret);
        let mut text = eol(doc).to_vec();
        text.extend_from_slice(&doc.read(ls, le));
        doc.insert(le, &text);
        Sel::at(sel.caret + text.len() as u64)
    } else {
        let text = doc.read(sel.start(), sel.end());
        doc.insert(sel.end(), &text);
        let n = text.len() as u64;
        Sel::new(sel.anchor + n, sel.caret + n)
    };
    doc.end(new);
    Ok(new)
}

/// Edit → Lines → Join (issue #28): the lines the selection touches become one line (`lines::join`), or with
/// nothing selected (or a selection within one line) that line and the next. One step to undo. Returns the new
/// selection (the line made, when lines were selected; else a caret where the two were joined) and how many line
/// breaks went.
pub fn join_lines(doc: &mut Document, sel: Sel) -> Result<(Sel, u64), &'static str> {
    let a = doc.line_start_of(sel.start());
    let mut last = sel.end();
    if !sel.is_empty() && last > a && doc.line_start_of(last) == last {
        last -= 1;
    }
    let mut b = doc.line_end_of(last);
    let several = doc.next_newline(a).is_some_and(|n| n < b);
    if !several {
        match doc.next_newline(a) {
            Some(n) => b = doc.line_end_of(n + 1),
            None => return Err("Nothing to join: this is the last line."),
        }
    }
    if b - a > COPY_MAX {
        return Err(TOO_MUCH_TEXT);
    }
    let text = doc.read(a, b);
    let (out, breaks, first_end) = crate::core::lines::join(&text);
    doc.seal();
    doc.begin(EditKind::Other, sel);
    doc.delete(a, b);
    doc.insert(a, &out);
    let new = if several { Sel::new(a, a + out.len() as u64) } else { Sel::at(a + first_end as u64) };
    doc.end(new);
    doc.seal();
    Ok((new, breaks))
}

/// Deletes the lines touched by the selection.
pub fn delete_lines(doc: &mut Document, sel: Sel) -> Option<Sel> {
    let lines = selected_lines(doc, sel)?;
    let a = lines[0];
    let last = *lines.last().unwrap();
    let b = match doc.next_newline(last) {
        Some(n) => n + 1,
        None => doc.len(),
    };
    // Deleting the last line also takes the line break before it.
    let a2 = if b == doc.len() && a > 0 && doc.next_newline(last).is_none() {
        doc.prev_char(a)
    } else {
        a
    };
    doc.begin(EditKind::Other, sel);
    doc.delete(a2, b);
    let new = Sel::at(a2.min(doc.len()));
    doc.end(new);
    Some(new)
}

/// Where `p`, an end of a selection in lines `a..block_end` (or just after their line break), is once those lines start
/// at `to`: the same place in them; after them, the start of the line after them now (the line break after them may
/// be another kind than before, in a file with both).
fn moved_to(doc: &Document, p: u64, a: u64, block_end: u64, to: u64) -> u64 {
    if p <= block_end {
        to + (p - a)
    } else {
        doc.next_newline(to + (block_end - a)).map_or(doc.len(), |n| n + 1)
    }
}

/// Moves the selected lines up or down by one.
pub fn move_lines(doc: &mut Document, sel: Sel, down: bool) -> Result<Sel, &'static str> {
    let lines = selected_lines(doc, sel).ok_or(TOO_MANY_LINES)?;
    let a = lines[0];
    let last = *lines.last().unwrap();
    let block_end = doc.line_end_of(last);
    let e = eol(doc).to_vec();
    if down {
        let Some(nl) = doc.next_newline(block_end) else { return Ok(sel) };
        let next_start = nl + 1;
        let next_end = doc.line_end_of(next_start);
        if next_end - a > COPY_MAX {
            return Err(TOO_MUCH_TEXT);
        }
        let block = doc.read(a, block_end);
        let next = doc.read(next_start, next_end);
        doc.begin(EditKind::Other, sel);
        doc.delete(a, next_end);
        let mut t = next.clone();
        t.extend_from_slice(&e);
        t.extend_from_slice(&block);
        doc.insert(a, &t);
        let to = a + next.len() as u64 + e.len() as u64;
        let new = Sel::new(moved_to(doc, sel.anchor, a, block_end, to), moved_to(doc, sel.caret, a, block_end, to));
        doc.end(new);
        Ok(new)
    } else {
        if a == 0 {
            return Ok(sel);
        }
        let prev_start = doc.line_start_of(a - 1);
        let prev_end = doc.line_end_of(prev_start);
        if block_end - prev_start > COPY_MAX {
            return Err(TOO_MUCH_TEXT);
        }
        let block = doc.read(a, block_end);
        let prev = doc.read(prev_start, prev_end);
        doc.begin(EditKind::Other, sel);
        doc.delete(prev_start, block_end);
        let mut t = block.clone();
        t.extend_from_slice(&e);
        t.extend_from_slice(&prev);
        doc.insert(prev_start, &t);
        let to = prev_start;
        let new = Sel::new(moved_to(doc, sel.anchor, a, block_end, to), moved_to(doc, sel.caret, a, block_end, to));
        doc.end(new);
        Ok(new)
    }
}

// ---- the same on both windows: rules that depend on the file, and what commands say ----

/// What Toggle comment uses at the line holding `at`: the language's comments, but `;` in a .ini, .inf or .reg file,
/// and `//` in Inno Setup's [Code] section (Pascal, where a `;` would only be an empty statement).
pub fn comment_style(doc: &Document, lang: Lang, at: u64) -> Option<CommentStyle> {
    let mut style = lang.comment()?;
    let ext = doc.path.as_ref().and_then(|p| p.extension()).map(|e| e.to_ascii_lowercase());
    if lang == Lang::Ini && ext.as_ref().is_some_and(|e| e == "ini" || e == "inf" || e == "reg") {
        style = CommentStyle::Line(";");
    }
    if lang == Lang::InnoSetup {
        let a = doc.line_start_of(at);
        let before = doc.read(a.saturating_sub(4 << 20), a);
        if highlight::inno_code_line(&before, &doc.read(a, doc.line_end_of(a))) {
            style = CommentStyle::Line("//");
        }
    }
    Some(style)
}

/// Changes every line break in `snap` to CRLF (`to_crlf`) or LF, writing the text to `w` and its line breaks to
/// `idx`. Returns how many changed.
pub fn convert_eol(snap: &Snapshot, to_crlf: bool, w: &mut dyn Write, idx: &mut IndexBuilder, ctx: &Ctx) -> io::Result<u64> {
    let mut out = Vec::with_capacity(1 << 20);
    let mut changed = 0u64;
    let mut prev_cr = false;
    let mut pending_cr = false;
    let mut pos = 0u64;
    let mut err = None;
    while pos < snap.len() {
        if ctx.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let end = (pos + (8 << 20)).min(snap.len());
        // (the runs between line breaks copied whole, not a byte at a time: a 400 MB log took seconds)
        snap.chunks(pos, end, &mut |c| {
            if to_crlf {
                // an LF without its CR gets one (`prev_cr`: the piece before ended with a CR)
                let mut from = 0;
                for nl in memchr::memchr_iter(b'\n', c) {
                    let cr = if nl > 0 { c[nl - 1] == b'\r' } else { prev_cr };
                    out.extend_from_slice(&c[from..nl]);
                    if !cr {
                        out.push(b'\r');
                        changed += 1;
                    }
                    from = nl;
                }
                out.extend_from_slice(&c[from..]);
                if let Some(&last) = c.last() {
                    prev_cr = last == b'\r';
                }
            } else {
                // a CR before an LF goes; a lone one stays (`pending_cr`: the piece before ended with a CR)
                if pending_cr && !c.is_empty() {
                    pending_cr = false;
                    if c[0] == b'\n' {
                        changed += 1;
                    } else {
                        out.push(b'\r');
                    }
                }
                let mut from = 0;
                for cr in memchr::memchr_iter(b'\r', c) {
                    out.extend_from_slice(&c[from..cr]);
                    from = cr + 1;
                    match c.get(cr + 1) {
                        Some(b'\n') => changed += 1,
                        Some(_) => out.push(b'\r'),
                        None => pending_cr = true,
                    }
                }
                out.extend_from_slice(&c[from..]);
            }
            if out.len() >= 1 << 20 {
                idx.push(&out);
                if let Err(e) = w.write_all(&out) {
                    err = Some(e);
                    return false;
                }
                out.clear();
            }
            true
        });
        if let Some(e) = err.take() {
            return Err(e);
        }
        pos = end;
        ctx.set(pos);
    }
    if pending_cr {
        out.push(b'\r');
    }
    idx.push(&out);
    w.write_all(&out)?;
    Ok(changed)
}

/// `with` in place of each of `places` (byte ranges, in order, not overlapping), as one undo step; the selection
/// `sel` moves with the text around it. Returns it.
pub fn replace_places(doc: &mut Document, places: &[(u64, u64)], with: &[u8], sel: Sel) -> Sel {
    let shift = |p: u64| {
        let mut d: i64 = 0;
        for &(a, b) in places {
            if b <= p {
                d += with.len() as i64 - (b - a) as i64;
            } else if a < p {
                // (inside a place: to its end)
                return (a as i64 + d + with.len() as i64) as u64;
            }
        }
        (p as i64 + d) as u64
    };
    let after = Sel { anchor: shift(sel.anchor), caret: shift(sel.caret) };
    doc.begin(EditKind::Other, sel);
    for &(a, b) in places.iter().rev() {
        doc.delete(a, b);
        doc.insert(a, with);
    }
    doc.end(after);
    after
}

/// `n` with thousands separators: 4,851,721.
pub fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "1 line", "4,851,721 lines".
pub fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{} {many}", group(n)) }
}

/// What a line tool did, for the status bar.
pub fn lines_done(op: LineOp, n: u64) -> String {
    match op {
        LineOp::SortAsc | LineOp::SortDesc => format!("Sorted {}", plural(n, "line", "lines")),
        LineOp::Dedupe => format!("Removed {}", plural(n, "duplicate line", "duplicate lines")),
        LineOp::RemoveBlank => format!("Removed {}", plural(n, "blank line", "blank lines")),
        LineOp::TrimTrailing => format!("Trimmed spaces from {}", plural(n, "line", "lines")),
    }
}

/// What a line tool says when it finds nothing to do.
pub fn nothing_to_clean(op: LineOp) -> &'static str {
    match op {
        LineOp::SortAsc | LineOp::SortDesc => "The lines are already in that order",
        LineOp::Dedupe => "No duplicate lines",
        LineOp::RemoveBlank => "No blank lines",
        LineOp::TrimTrailing => "No spaces at line ends",
    }
}

// ---- find and replace ----

/// The replacement as typed: in a regular expression's, `\n` is a line break (`eol`: the document's kind), `\t` a
/// tab, `\r` a carriage return and `\\` a backslash; any other `\` stays as it is. Plain text is taken as it is.
pub fn replacement(typed: &str, regex: bool, eol: &[u8]) -> Vec<u8> {
    if !regex || !typed.contains('\\') {
        return typed.as_bytes().to_vec();
    }
    let b = typed.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1)) {
            (b'\\', Some(b'n')) => out.extend_from_slice(eol),
            (b'\\', Some(b't')) => out.push(b'\t'),
            (b'\\', Some(b'r')) => out.push(b'\r'),
            (b'\\', Some(b'\\')) => out.push(b'\\'),
            (c, _) => {
                out.push(c);
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    out
}

/// Adds `query` to the front of a search history (Up and Down in the find box go through it), once, at most 20.
pub fn remember(history: &mut Vec<String>, query: &str) {
    if query.is_empty() || query.len() > 1000 {
        return;
    }
    history.retain(|h| h != query);
    history.insert(0, query.to_string());
    history.truncate(20);
}

// ---- the character at the caret ----

/// The names of characters that look like nothing, or like another (`text::display_char` shows most as ▯ or ⇄).
fn char_name(c: char) -> Option<&'static str> {
    Some(match c {
        '\t' => "tab",
        '\n' => "line feed (LF)",
        '\r' => "carriage return (CR)",
        ' ' => "space",
        '\u{A0}' => "non-breaking space",
        '\u{AD}' => "soft hyphen",
        '\u{1680}' => "Ogham space mark",
        '\u{180E}' => "Mongolian vowel separator",
        '\u{2000}'..='\u{200A}' => "typographic space",
        '\u{200B}' => "zero-width space",
        '\u{200C}' => "zero-width non-joiner",
        '\u{200D}' => "zero-width joiner",
        '\u{200E}' => "left-to-right mark",
        '\u{200F}' => "right-to-left mark",
        '\u{2028}' => "line separator",
        '\u{2029}' => "paragraph separator",
        '\u{202A}' => "left-to-right embedding",
        '\u{202B}' => "right-to-left embedding",
        '\u{202C}' => "pop directional formatting",
        '\u{202D}' => "left-to-right override",
        '\u{202E}' => "right-to-left override",
        '\u{202F}' => "narrow non-breaking space",
        '\u{205F}' => "medium mathematical space",
        '\u{2060}' => "word joiner",
        '\u{2066}' => "left-to-right isolate",
        '\u{2067}' => "right-to-left isolate",
        '\u{2068}' => "first strong isolate",
        '\u{2069}' => "pop directional isolate",
        '\u{3000}' => "ideographic space",
        '\u{FEFF}' => "byte order mark (zero-width no-break space)",
        '\u{FFFD}' => "replacement character",
        '\u{61C}' => "Arabic letter mark",
        c if c.is_control() => "control character",
        _ => return None,
    })
}

/// The character at `pos` as View → Character at the caret says it: `é  U+00E9  ·  UTF-8: C3 A9`, with a name for
/// one that looks like nothing or like another, and its bytes in the document's encoding (UTF-16's in the file's
/// order; "not in ANSI" for one that encoding can't hold). A byte that isn't UTF-8 text says so. None at the end.
pub fn char_info(doc: &Document, pos: u64, enc: text::Encoding) -> Option<String> {
    use text::Encoding;
    let bytes = doc.read(pos, (pos + 4).min(doc.len()));
    let first = *bytes.first()?;
    let n = text::char_len_at(&bytes);
    let Some(c) = (n > 0).then(|| std::str::from_utf8(&bytes[..n]).ok().and_then(|s| s.chars().next())).flatten() else {
        return Some(format!("Byte {first:02X}: not UTF-8 text"));
    };
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ");
    let utf8 = &bytes[..n];
    let shown = match char_name(c) {
        Some(name) if c.is_control() || c.is_whitespace() || text::is_invisible(c) || text::is_bidi_control(c) || ('\u{200B}'..='\u{200F}').contains(&c) => name.to_string(),
        Some(name) => format!("{c}  {name}"),
        None => c.to_string(),
    };
    let coded = match enc {
        Encoding::Utf8 | Encoding::Utf8Bom => format!("UTF-8: {}", hex(utf8)),
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let mut units = [0u16; 2];
            let b: Vec<u8> = c
                .encode_utf16(&mut units)
                .iter()
                .flat_map(|u| if enc == Encoding::Utf16Le { u.to_le_bytes() } else { u.to_be_bytes() })
                .collect();
            format!("{}: {}", enc.label(), hex(&b))
        }
        Encoding::Ansi => match text::utf8_to_ansi(utf8) {
            (_, true) => "not in ANSI (saving in ANSI makes it \"?\")".to_string(),
            (b, false) => format!("ANSI: {}", hex(&b)),
        },
    };
    // (a Windows line break is two characters)
    let crlf = if c == '\r' && bytes.get(1) == Some(&b'\n') { ", before a line feed: a Windows line break (CRLF)" } else { "" };
    Some(format!("{shown}  U+{:04X}  ·  {coded}{crlf}", c as u32))
}

// ---- CSV and TSV ----

/// How much of a CSV document's start is read for its separator and its first row.
const CSV_HEAD: u64 = 64 << 10;

/// A CSV or TSV document's dialect: the separator its language says ("CSV (semicolons)", TSV), plain CSV's found from
/// its first lines (`csv::sniff`); None for other languages.
pub fn csv_dialect(lang: Lang, doc: &Document) -> Option<csv::Dialect> {
    match lang {
        Lang::Tsv => Some(csv::Dialect::tsv()),
        Lang::CsvSemi => Some(csv::Dialect::csv(b';')),
        Lang::Csv => Some(csv::Dialect::csv(csv::sniff(&doc.read(0, doc.len().min(CSV_HEAD))))),
        _ => None,
    }
}

/// A CSV document's first row (as much of it as its first 64 KiB hold) and whether it's a header.
pub fn csv_header(doc: &Document, d: csv::Dialect) -> (Vec<u8>, bool) {
    let head = doc.read(0, doc.len().min(CSV_HEAD));
    let row = csv::first_row(&head, d).to_vec();
    let header = csv::has_header(&row, d);
    (row, header)
}

/// The name of column `col` (from 0) in a header row, if it has one there.
pub fn csv_column_name(row: &[u8], d: csv::Dialect, col: usize) -> Option<String> {
    let f = csv::fields(row, d, col + 1).into_iter().nth(col)?;
    let name = String::from_utf8_lossy(f.trim_ascii()).into_owned();
    (!name.is_empty()).then(|| if name.chars().count() > 30 { name.chars().take(29).collect::<String>() + "…" } else { name })
}

/// The caret's field in a CSV or TSV document: its number (from 0), and its column's name when the first row is a
/// header. None when the caret is over 1 MiB into its line (not read for the status bar).
pub fn csv_field(doc: &Document, d: csv::Dialect, caret: u64) -> Option<(usize, Option<String>)> {
    let ls = doc.line_start_of(caret);
    if caret - ls > 1 << 20 {
        return None;
    }
    let col = csv::field_at(&doc.read(ls, caret), d);
    let (row, header) = csv_header(doc, d);
    Some((col, if header { csv_column_name(&row, d, col) } else { None }))
}

/// The status bar's text for the caret's field: "status (4)", or "Field 4" without a header.
pub fn csv_field_text(col: usize, name: Option<&str>) -> String {
    match name {
        Some(n) => format!("{n} ({})", col + 1),
        None => format!("Field {}", col + 1),
    }
}

/// What Sort by this column says when it's done.
pub fn csv_sorted(rows: u64, col: usize, name: Option<&str>, header: bool) -> String {
    let by = match name {
        Some(n) => format!("“{n}”"),
        None => format!("field {}", col + 1),
    };
    let rest = if header { " (the header row stays on top)" } else { "" };
    format!("Sorted {} by {by}{rest}", plural(rows, "row", "rows"))
}

/// What Check says about a valid CSV or TSV file.
pub fn csv_valid(d: csv::Dialect, s: csv::Stats) -> String {
    format!("Valid {}: {} of {}", d.name(), plural(s.rows, "row", "rows"), plural(s.fields as u64, "field", "fields"))
}

/// What Enter in the find box does, as the find bar's list shows it (discussion #19; both apps): Find and Replace set
/// it back to Find next; Find next / previous (F3, Shift+F3), Find in all tabs, Find in files and Show (only) matching
/// lines / lines not matching set it (those four open the bar to type the search, they don't run it).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum OnEnter {
    #[default]
    Next,
    Prev,
    InTabs,
    InFiles,
    Filter,
    FilterNot,
}

impl OnEnter {
    pub const ALL: [OnEnter; 6] =
        [OnEnter::Next, OnEnter::Prev, OnEnter::InTabs, OnEnter::InFiles, OnEnter::Filter, OnEnter::FilterNot];

    /// Whether the search typed searches the tab shown as it's typed (its first match selected, its matches counted
    /// and marked): not when Enter searches elsewhere, where "No results" would only mean "not in this tab" (issue
    /// #25). The bar's arrows (and Shift+Enter) still search this tab, and from then on it's searched (both apps'
    /// `Find::stepped`) until the search or this changes.
    pub fn searches_here(self) -> bool {
        !matches!(self, OnEnter::InTabs | OnEnter::InFiles)
    }

    /// What the bar's button says.
    pub fn label(self) -> &'static str {
        match self {
            OnEnter::Next => "Find next",
            OnEnter::Prev => "Find previous",
            OnEnter::InTabs => "Find in all tabs",
            OnEnter::InFiles => "Find in files",
            OnEnter::Filter => "Matching lines",
            OnEnter::FilterNot => "Lines not matching",
        }
    }

    /// Its item in the button's list (a letter each).
    pub fn menu_label(self) -> &'static str {
        match self {
            OnEnter::Next => "Find &next",
            OnEnter::Prev => "Find &previous",
            OnEnter::InTabs => "Find in all &tabs",
            OnEnter::InFiles => "Find in &files",
            OnEnter::Filter => "Show only &matching lines",
            OnEnter::FilterNot => "Show lines n&ot matching",
        }
    }

    /// The command that sets it (and whose keys its item shows: `crate::shortcuts`).
    pub fn id(self) -> &'static str {
        match self {
            OnEnter::Next => "find-next",
            OnEnter::Prev => "find-prev",
            OnEnter::InTabs => "find-in-tabs",
            OnEnter::InFiles => "find-in-files",
            OnEnter::Filter => "filter-lines",
            OnEnter::FilterNot => "filter-lines-not",
        }
    }

    /// Its name in test mode's `print:onenter`.
    pub fn name(self) -> &'static str {
        match self {
            OnEnter::Next => "next",
            OnEnter::Prev => "prev",
            OnEnter::InTabs => "tabs",
            OnEnter::InFiles => "files",
            OnEnter::Filter => "filter",
            OnEnter::FilterNot => "filter-not",
        }
    }

    /// The one `name` gives (the Linux list's action takes it).
    pub fn from_name(name: &str) -> Option<OnEnter> {
        OnEnter::ALL.into_iter().find(|m| m.name() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_are_counted_in_bulk() {
        // as the character-by-character walk counted them, over text made of several pieces
        let mut d = Document::from_text("aé€😀 x\t".as_bytes());
        d.begin(EditKind::Other, Sel::at(0));
        d.insert(3, "日本".as_bytes());
        d.insert(0, "zz".as_bytes());
        d.end(Sel::at(0));
        let len = d.len();
        let mut walk = 0;
        for n in 0..20 {
            assert_eq!(skip_chars(&d, 0, len, n), walk, "{n} characters");
            walk = d.next_char(walk).min(len);
        }
        // at most the end given
        assert_eq!(skip_chars(&d, 0, 4, 99), 4);
        assert_eq!(skip_chars(&d, 2, len, 0), 2);
    }

    #[test]
    fn lines_and_columns_to_positions() {
        let d = Document::from_text("ab\r\ncdé\nlast".as_bytes());
        assert_eq!(line_col_pos(&d, 1, None), Some(0));
        assert_eq!(line_col_pos(&d, 2, Some(3)), Some(6));
        // past the end of the line, or of the document: the end of the line, the last line
        assert_eq!(line_col_pos(&d, 2, Some(99)), Some(8));
        assert_eq!(line_col_pos(&d, 99, None), Some(9));
        assert_eq!(line_col_pos(&d, 0, None), Some(0));
    }

    #[test]
    fn the_thumb_keeps_its_size() {
        // 1,000 lines, 40 rows on screen: the same share wherever it is, whatever the lines on screen hold
        assert_eq!(thumb_share(30_000, Some(1000), 40, SEG, 120), 0.04);
        assert_eq!(thumb_share(30_000, Some(1000), 40, SEG, 2400), 0.04);
        // all of it on one screen; or reckoned to fit but not (30 lines just past a row's width each): by the bytes
        assert_eq!(thumb_share(300, Some(10), 40, SEG, 300), 1.0);
        assert_eq!(thumb_share(3300, Some(30), 40, 100, 2200), 2.0 / 3.0);
        // one huge line: its rows (8 KiB pieces without word wrap, 100 columns with it)
        assert_eq!(thumb_share(819_200, Some(1), 40, SEG, 327_680), 0.4);
        assert_eq!(thumb_share(819_200, Some(1), 40, 100, 4000), 40.0 / 8192.0);
        // lines not counted yet: the bytes on screen
        assert_eq!(thumb_share(10_000, None, 40, SEG, 2500), 0.25);
    }

    /// What typing `typed` after `before` adds (`tag_close`), the lexer's state worked out from the start.
    fn tag_typed(before: &str, typed: char, html: bool) -> Option<String> {
        let doc = Document::from_text(format!("{before}{typed}").as_bytes());
        let lang = if html { Lang::Html } else { Lang::Xml };
        let st = |d: &Document, p: u64| highlight::lex(lang, &d.read(0, p), HlState::START, None);
        tag_close(&doc, doc.len(), typed as u8, html, st).map(|a| match a {
            TagAdd::Close(v) => format!("close {}", String::from_utf8(v).unwrap()),
            TagAdd::Finish(v) => format!("finish {}", String::from_utf8(v).unwrap()),
        })
    }

    #[test]
    fn tags_close_as_they_are_typed() {
        let close = |b: &str| tag_typed(b, '>', true);
        assert_eq!(close("<p>x <div class=\"a > b\" id='c'").as_deref(), Some("close </div>"));
        assert_eq!(close("<Div").as_deref(), Some("close </Div>"));
        // not: self-closing, void, inside a quoted value, a closing tag, a comment, a script, a doctype, plain text
        let not = ["<div/", "<br", "<IMG src=x", "<a href=\"x", "</div", "<!-- <div", "<script>let s = '<div'"];
        for b in not.into_iter().chain(["<!DOCTYPE html", "a -", "a <"]) {
            assert_eq!(close(b), None, "{b}");
        }
        // after a comment, a script and a style that end: as usual
        let after = "<!-- c --><script>if (a<b) x()</script><style>a>b{}</style><ul";
        assert_eq!(close(after).as_deref(), Some("close </ul>"));
        // `</`: the innermost element still open (HTML: in any letter case; void ones never open)
        let finish = |b: &str, html| tag_typed(b, '/', html);
        assert_eq!(finish("<ul><li>a<br><img src=x><li>b</LI><li><b>c</b><", true).as_deref(), Some("finish li>"));
        assert_eq!(finish("<div><p>a</p><", true).as_deref(), Some("finish div>"));
        assert_eq!(finish("<div></div><", true), None);
        assert_eq!(finish("<a><a/></A><", false).as_deref(), Some("finish a>"), "XML minds the case");
        assert_eq!(finish("<x><![CDATA[<y>]]><?pi <z>?><", false).as_deref(), Some("finish x>"));
        // (not inside a value, a comment or a script)
        assert_eq!(finish("<div><a href=\"<", true), None);
        assert_eq!(finish("<div><!-- <", true), None);
        assert_eq!(finish("<div><script>a<", true), None);
        // XML: nothing is void
        assert_eq!(tag_typed("<br", '>', false).as_deref(), Some("close </br>"));
    }

    #[test]
    fn a_closed_tag_is_one_undo_step() {
        let mut doc = Document::from_text(b"<p></p>");
        let sel = replace_selection(&mut doc, Sel::at(3), b"<b", EditKind::Typing);
        let sel = replace_selection(&mut doc, sel, b">", EditKind::Typing);
        let st = |d: &Document, p: u64| highlight::lex(Lang::Html, &d.read(0, p), HlState::START, None);
        let new = close_tag_typed(&mut doc, sel.caret, b'>', true, st).unwrap();
        assert_eq!((doc.read(0, doc.len()), new), (b"<p><b></b></p>".to_vec(), Sel::at(6)));
        // typed again in front of it: nothing more
        assert_eq!(close_tag_typed(&mut doc, 6, b'>', true, st), None);
        doc.undo();
        assert_eq!(doc.read(0, doc.len()), b"<p><b></p>".to_vec());
        // `</` finished, the caret after the name
        let mut doc = Document::from_text(b"<p>a</");
        assert_eq!(close_tag_typed(&mut doc, 6, b'/', true, st), Some(Sel::at(8)));
        assert_eq!(doc.read(0, doc.len()), b"<p>a</p>".to_vec());
        // `</` typed right before the closing tag `>` added: nothing more (not a second `</b>`)
        let mut doc = Document::from_text(b"<p><b>x</b></p>");
        let sel = replace_selection(&mut doc, Sel::at(7), b"</", EditKind::Typing);
        assert_eq!(close_tag_typed(&mut doc, sel.caret, b'/', true, st), None);
        assert_eq!(doc.read(0, doc.len()), b"<p><b>x</</b></p>".to_vec());
        // far from where the elements opened (past what it reads back): nothing, rather than a guess
        let mut far = String::from("<div>");
        far.push_str(&"x ".repeat((TAG_BACK as usize) / 2 + 100));
        far.push_str("</");
        let doc = Document::from_text(far.as_bytes());
        assert_eq!(tag_close(&doc, doc.len(), b'/', true, |_, _| HlState::START), None);
    }

    #[test]
    fn line_endings_change_as_a_byte_at_a_time_would() {
        use crate::core::buffer::Buffer;
        // CR, LF, CRLF, LF CR, CRs in a row, at the start and the end, in pieces of 7 bytes (breaks split between them)
        let text = b"\r\na\nb\r\nc\rd\n\re\r\r\nf\n\n\r\r\rg\r\n\r".repeat(50);
        let mut b = Buffer::new();
        for chunk in text.chunks(7).rev() {
            b.insert(0, chunk);
        }
        let snap = b.snapshot();
        let ctx = Ctx { cancel: Default::default(), progress: Default::default() };
        // the way it was: a byte at a time
        let simple = |to_crlf: bool| {
            let (mut out, mut n) = (Vec::new(), 0u64);
            for (i, &c) in text.iter().enumerate() {
                let prev = i.checked_sub(1).map(|k| text[k]);
                let next = text.get(i + 1);
                if to_crlf && c == b'\n' && prev != Some(b'\r') {
                    out.push(b'\r');
                    n += 1;
                }
                if !to_crlf && c == b'\r' && next == Some(&b'\n') {
                    n += 1;
                    continue;
                }
                out.push(c);
            }
            (out, n)
        };
        for to_crlf in [true, false] {
            let mut out = Vec::new();
            let n = convert_eol(&snap, to_crlf, &mut out, &mut IndexBuilder::new(), &ctx).unwrap();
            assert_eq!((out, n), simple(to_crlf), "to CRLF: {to_crlf}");
        }
    }

    #[test]
    fn coloring_from_a_remembered_line_start_ends_as_from_a_checkpoint() {
        // block comments and strings running over lines, in a text longer than a checkpoint's stretch
        let mut text = String::new();
        for i in 0..2000 {
            text.push_str(&format!("let a{i} = \"x\\\" y\"; /* {i}\n still a comment */ fn f() {{ \"two\nlines\" }}\n"));
        }
        let doc = Document::from_text(text.as_bytes());
        let starts: Vec<u64> = std::iter::once(0).chain(memchr::memchr_iter(b'\n', text.as_bytes()).map(|p| p as u64 + 1)).collect();
        // one index asked line after line (from the line before), against a fresh one for each (from a checkpoint)
        let mut going = HlIndex::default();
        for &s in starts.iter().step_by(7) {
            let st = going.state_at(&doc, Lang::Rust, s, true);
            assert_eq!(st, HlIndex::default().state_at(&doc, Lang::Rust, s, true), "at {s}");
        }
    }

    #[test]
    fn replacements_as_typed() {
        assert_eq!(replacement(r"a\nb\tc\\n\x$1", true, b"\r\n"), b"a\r\nb\tc\\n\\x$1");
        assert_eq!(replacement(r"a\nb", false, b"\n"), br"a\nb");
        assert_eq!(replacement(r"end\", true, b"\n"), br"end\");
        let mut h = vec!["b".to_string(), "a".to_string()];
        remember(&mut h, "a");
        remember(&mut h, "");
        assert_eq!(h, ["a", "b"]);
    }

    #[test]
    fn column_selections() {
        let all = |d: &Document| String::from_utf8(d.read(0, d.len())).unwrap();
        let mut d = Document::from_text(b"abcd\nefgh\nij\n");
        let b = Block { anchor: (0, 1), caret: (2, 3) };
        assert_eq!(block_text(&d, &b, 4, b"\n").unwrap(), b"bc\nfg\nj");
        // typed on every line (one past its end: padded)
        let b = block_edit(&mut d, &b, 4, BlockEdit::Put(vec![b"XY"]));
        assert_eq!(all(&d), "aXYd\neXYh\niXY\n");
        assert_eq!(b, Block { anchor: (0, 3), caret: (2, 3) });
        // Backspace on a column of carets
        let b = block_edit(&mut d, &b, 4, BlockEdit::Delete { back: true });
        assert_eq!(all(&d), "aXd\neXh\niX\n");
        assert_eq!(b.cols(), (2, 2));
        // a column pasted: one line on each
        let b = block_edit(&mut d, &Block { anchor: (0, 0), caret: (2, 0) }, 4, BlockEdit::Put(vec![b"1", b"2", b"3"]));
        assert_eq!(all(&d), "1aXd\n2eXh\n3iX\n");
        assert_eq!(b.cols(), (1, 1));
        // each an undo step
        d.undo();
        assert_eq!(all(&d), "aXd\neXh\niX\n");
        // short lines padded with spaces up to the column; Delete with nothing after the column does nothing there
        let mut d = Document::from_text(b"abcdef\nab\nabcdef");
        block_edit(&mut d, &Block { anchor: (0, 4), caret: (2, 4) }, 4, BlockEdit::Put(vec![b"|"]));
        assert_eq!(all(&d), "abcd|ef\nab  |\nabcd|ef");
        // tabs to the next stop, a wide character two columns, CRLF lines
        let d = Document::from_text("\tx\r\n日本\r\nabc".as_bytes());
        let b = Block { anchor: (0, 2), caret: (2, 5) };
        assert_eq!(String::from_utf8(block_text(&d, &b, 4, b"\r\n").unwrap()).unwrap(), "\tx\r\n本\r\nc");
        assert_eq!(col_of(&d, 1, 4), 4);
        assert_eq!(pos_at_col(&d, 1, 2, 4), 7);
    }

    #[test]
    fn columns_are_found_reading_a_line_in_pieces() {
        // (the pieces are 7 bytes in tests: characters of 2, 3 and 4 bytes, a tab and bytes that aren't UTF-8 fall
        // across their seams)
        let line = "a\u{e9}b\t\u{65e5}\u{672c}cd\u{1F600}e\u{301}f".as_bytes().iter().copied().chain([0xFF, b'g']).collect::<Vec<u8>>();
        let mut text = line.clone();
        text.extend_from_slice(b"\r\nnext");
        let d = Document::from_text(&text);
        // what reading the whole line gives
        let whole = |col: u32| {
            let (mut at, mut c) = (0usize, 0u32);
            while at < line.len() && c < col {
                let (ch, n) = text::decode_char(&line[at..]);
                let w = col_width(ch, c, 4);
                if c + w > col {
                    break;
                }
                c += w;
                at += n.max(1);
            }
            (at as u64, if at >= line.len() { col - c } else { 0 })
        };
        for col in 0..30 {
            assert_eq!(place_of_col(&d, (0, line.len() as u64), col, 4), whole(col), "column {col}");
            assert_eq!(pos_at_col(&d, 0, col, 4), whole(col).0, "column {col}");
            for r in col..30 {
                let (a, e, short) = line_part(&d, (0, line.len() as u64), col, r, 4);
                assert_eq!((a, e, short), (whole(col).0, whole(r).0, whole(col).1), "columns {col} to {r}");
            }
        }
        // (the line's end is before its CR)
        assert_eq!(line_span(&d, 0), Some((0, line.len() as u64)));
        assert_eq!(pos_at_col(&d, 1, 2, 4), line.len() as u64 + 4);
    }

    #[test]
    fn a_column_selection_stays_within_reach() {
        let mut long = vec![b'x'; BLOCK_COLS_MAX as usize + 10];
        long.extend_from_slice(b"\nshort");
        let d = Document::from_text(&long);
        assert_eq!(block_at(&d, 5, 4), Ok(Block::at(0, 5)));
        assert_eq!(block_at(&d, BLOCK_COLS_MAX as u64, 4), Ok(Block::at(0, BLOCK_COLS_MAX)));
        assert_eq!(block_at(&d, BLOCK_COLS_MAX as u64 + 1, 4), Err(BLOCK_TOO_FAR));
        assert_eq!(block_at(&d, d.len(), 4), Ok(Block::at(1, 5)));
        // more than COPY_MAX of a block isn't copied
        let lines = (COPY_MAX / 1000) as usize + 2;
        let d = Document::from_text(&vec![b'y'; 1000].iter().copied().chain(*b"\n").cycle().take(lines * 1001).collect::<Vec<u8>>());
        assert_eq!(block_text(&d, &Block { anchor: (0, 0), caret: (lines as u64 - 1, 1000) }, 4, b"\n"), Err(TOO_MUCH_TEXT));
        assert_eq!(block_text(&d, &Block { anchor: (0, 0), caret: (2, 2) }, 4, b"\n"), Ok(b"yy\nyy\nyy".to_vec()));
    }

    #[test]
    fn a_tab_of_lines_filtered_twice_is_made_again() {
        use crate::core::search::{Matcher, Query};
        let step = |text: &str, invert| FilterStep {
            matcher: Arc::new(Matcher::new(&Query { text: text.into(), ..Default::default() }).unwrap()),
            invert,
            query: text.into(),
        };
        let ctx = Ctx { cancel: Default::default(), progress: Default::default() };
        // the lines with ERROR, then of those the ones without "disk"
        let mut doc = Document::from_text(b"ok\nERROR net\nok\nERROR disk\nERROR net 2\nok");
        let (src, nl, map, found) = filter_again(&[step("ERROR", false), step("disk", true)], doc.snapshot(), &ctx).unwrap();
        let out = Document::from_buffer(crate::core::buffer::Buffer::from_source(src, nl));
        assert_eq!(out.read(0, out.len()), b"ERROR net\nERROR net 2\n");
        assert_eq!((0..map.lines).map(|l| map.source(l).unwrap()).collect::<Vec<_>>(), [1, 4]);
        assert_eq!(found.matches, 1);
    }

    #[test]
    fn the_character_at_a_place() {
        use crate::core::text::Encoding;
        let doc = Document::from_text("aé\u{202E}😀\u{A0}\r\n\u{93}".as_bytes());
        let info = |pos, enc| char_info(&doc, pos, enc);
        assert_eq!(info(0, Encoding::Utf8).unwrap(), "a  U+0061  ·  UTF-8: 61");
        assert_eq!(info(1, Encoding::Utf16Le).unwrap(), "é  U+00E9  ·  UTF-16 LE: E9 00");
        assert_eq!(info(3, Encoding::Utf8).unwrap(), "right-to-left override  U+202E  ·  UTF-8: E2 80 AE");
        assert_eq!(info(6, Encoding::Utf16Be).unwrap(), "😀  U+1F600  ·  UTF-16 BE: D8 3D DE 00");
        assert_eq!(info(10, Encoding::Utf8).unwrap(), "non-breaking space  U+00A0  ·  UTF-8: C2 A0");
        assert!(info(12, Encoding::Utf8).unwrap().ends_with("a Windows line break (CRLF)"));
        assert!(info(1, Encoding::Ansi).unwrap().starts_with("é  U+00E9  ·  ANSI:"));
        assert_eq!(info(0, Encoding::Ansi).unwrap(), "a  U+0061  ·  ANSI: 61");
        assert!(info(3, Encoding::Ansi).unwrap().contains("not in ANSI"));
        assert_eq!(info(doc.len(), Encoding::Utf8), None);
        let bad = Document::from_text(b"\x93x");
        assert_eq!(char_info(&bad, 0, Encoding::Utf8).unwrap(), "Byte 93: not UTF-8 text");
    }

    #[test]
    fn bookmarks_follow_edits_and_stay_at_line_starts() {
        let mut doc = Document::from_text(b"one\ntwo\nthree\nfour\n");
        let mut marks = Vec::new();
        assert!(toggle_mark(&mut marks, &doc, 5)); // "two"
        assert!(toggle_mark(&mut marks, &doc, 14)); // "four"
        assert_eq!(marks, [4, 14]);
        assert_eq!(next_mark(&marks, &doc, 0, true), Some(4));
        assert_eq!(next_mark(&marks, &doc, 4, true), Some(14));
        assert_eq!(next_mark(&marks, &doc, 15, true), Some(4));
        assert_eq!(next_mark(&marks, &doc, 15, false), Some(4));
        assert_eq!(next_mark(&marks, &doc, 0, false), Some(14));
        // a line typed before them moves them down
        doc.begin(EditKind::Other, Sel::at(0));
        doc.insert(0, b"zero\n");
        doc.end(Sel::at(5));
        for c in doc.take_changes() {
            map_marks(&mut marks, &c);
        }
        tidy_marks(&mut marks, &doc);
        assert_eq!(marks, [9, 19]);
        // the line break before "two" deleted: the mark goes to the start of the line it joined
        doc.begin(EditKind::Other, Sel::at(8));
        doc.delete(8, 9);
        doc.end(Sel::at(8));
        for c in doc.take_changes() {
            map_marks(&mut marks, &c);
        }
        tidy_marks(&mut marks, &doc);
        assert_eq!(marks, [5, 18]);
        assert_eq!(doc.read(5, 11), b"onetwo");
        // the same lines after the line endings changed
        let lines = marks_as_lines(&marks, &doc);
        assert_eq!(lines, [1, 3]);
        let crlf = Document::from_text(b"zero\r\nonetwo\r\nthree\r\nfour\r\n");
        assert_eq!(marks_at_lines(&lines, &crlf), [6, 21]);
        assert!(!toggle_mark(&mut marks, &doc, 7));
        assert_eq!(marks, [18]);
    }

    #[test]
    fn a_result_bigger_than_thought_goes_to_disk_and_an_absurd_one_is_refused() {
        let mut s = Sink::new(10).unwrap();
        let chunk = vec![b'x'; 1 << 20];
        for _ in 0..(MEM_LIMIT >> 20) + 2 {
            s.write_all(&chunk).unwrap();
        }
        assert!(matches!(s.out, SinkOut::File(..)));
        let (src, _) = s.finish(IndexBuilder::new()).unwrap();
        assert_eq!(src.len(), MEM_LIMIT + (2 << 20));
        let mut s = Sink::limited(10, 100).unwrap();
        s.write_all(&[0; 100]).unwrap();
        assert!(s.write_all(&[0]).is_err_and(|e| e.to_string() == TOO_BIG));
        assert!(transform_max(1 << 20) > 32 << 20);
    }

    #[test]
    fn places_from_another_text_never_split_a_character_or_a_line_break() {
        let d = Document::from_text("abcd\r\nefgh é\r\n".as_bytes());
        assert_eq!(char_start(&d, 5), 4);
        assert_eq!(char_start(&d, 4), 4);
        assert_eq!(char_start(&d, 6), 6);
        assert_eq!(char_start(&d, 12), 11);
        assert_eq!(char_start(&d, 99), d.len());
    }

    fn segs(text: &[u8]) -> Vec<Seg> {
        let len = text.len() as u64;
        let mut out = Vec::new();
        let mut off = 0u64;
        loop {
            let s = segment_in(text, 0, len, off);
            out.push(s);
            if s.eol == 0 && s.end >= len {
                break;
            }
            off = s.next_start();
        }
        out
    }

    #[test]
    fn short_lines_are_one_segment_each() {
        let s = segs(b"one\r\ntwo\n\nthree");
        assert_eq!(s.len(), 4);
        assert_eq!((s[0].start, s[0].end, s[0].eol), (0, 3, 2));
        assert_eq!((s[1].start, s[1].end, s[1].eol), (5, 8, 1));
        assert_eq!((s[2].start, s[2].end, s[2].eol), (9, 9, 1));
        assert_eq!((s[3].start, s[3].end, s[3].eol), (10, 15, 0));
        assert!(s.iter().all(|x| x.line_start));
        let s = segs(b"abc\n");
        assert_eq!(s.len(), 2);
        assert_eq!((s[1].start, s[1].end), (4, 4));
    }

    #[test]
    fn long_lines_split_on_the_grid_and_agree_from_any_offset() {
        let mut text = Vec::new();
        text.extend_from_slice(b"short\n");
        text.extend(std::iter::repeat_n(b'x', 57_337));
        text.extend_from_slice("é".as_bytes()); // straddles the grid point at 57344: the cut moves before it
        text.extend(std::iter::repeat_n(b'y', 20_000));
        text.push(b'\n');
        text.extend(std::iter::repeat_n(b'z', 4000)); // shorter than HALF: never split
        let len = text.len() as u64;
        let all = segs(&text);
        // every segment is at most ~1.5 SEG and the long line got split
        assert!(all.iter().all(|s| s.end - s.start <= SEG + HALF + 4));
        assert!(all.len() > 8);
        // segment_at from any offset inside a segment gives the same segment
        for s in &all {
            for off in [s.start, (s.start + s.end) / 2, s.end.saturating_sub(1).max(s.start)] {
                let w0 = off.saturating_sub(2 * SEG);
                let w1 = (off + 2 * SEG + 4).min(len);
                let got = segment_in(&text[w0 as usize..w1 as usize], w0, len, off);
                assert_eq!(got, *s, "from {off}");
            }
        }
        // boundaries fall on char boundaries
        for s in &all {
            assert!(std::str::from_utf8(&text[s.start as usize..s.end as usize]).is_ok());
        }
        assert!(all.iter().any(|s| s.start == 57_343), "cut before the é");
        // Long lines of words are cut right after a space, like an ordinary wrap.
        let words: Vec<u8> = (0..30_000).flat_map(|i| format!("word{} ", i % 97).into_bytes()).collect();
        let s = segs(&words);
        assert!(s.len() > 10);
        for x in &s[1..] {
            assert_eq!(words[x.start as usize - 1], b' ', "cut at {}", x.start);
            let w0 = x.start.saturating_sub(2 * SEG);
            let w1 = (x.start + 2 * SEG + 4).min(words.len() as u64);
            assert_eq!(segment_in(&words[w0 as usize..w1 as usize], w0, words.len() as u64, x.start + 5), *x);
        }
        let last = all.last().unwrap();
        assert_eq!(last.end - last.start, 4000);
        assert!(last.line_start);
    }

    /// A document whose new line breaks are CRLF (the tests' expectations are written for them).
    fn crlf(text: &[u8]) -> Document {
        let mut d = Document::from_text(text);
        d.eol = crate::core::text::Eol::Crlf;
        d
    }

    #[test]
    fn places_inside_a_replaced_range_go_back() {
        // a whole-text change that keeps the lines (case, Replace all within lines): line and column again
        let before = Document::from_text(b"one\ntwo\nthree\nfour\n");
        let p = Places::of(&before, &[9, 0, 19], &[4, 14]);
        let mut d = Document::from_text(b"one\ntwo\nthree\nfour\n");
        d.begin(EditKind::Other, Sel::at(0));
        d.delete(0, d.len());
        d.insert(0, b"ONE!\nTWO!\nTHREE!\nFOUR!\n");
        d.end(Sel::at(0));
        let r = one_replacement(&d.take_changes()).unwrap();
        assert_eq!(r, Change { at: 0, del: 19, ins: 23 });
        // "three" at line 2 col 1 -> "THREE!" line 2 col 1; a place at the range's start isn't inside it (it stays)
        assert_eq!(p.spot(&d, r, 0), Some(11));
        assert_eq!(p.spot(&d, r, 1), None);
        // (the end of the text is the end of the range: it follows as usual)
        assert_eq!(p.spot(&d, r, 2), None);
        assert_eq!(p.marks(&d, r), Some(vec![5, 17]));
        // lines changed (Minify, sort removing some): the same share of the range, on a line start for bookmarks
        let mut d = Document::from_text(b"one\ntwo\nthree\nfour\n");
        d.begin(EditKind::Other, Sel::at(0));
        d.delete(0, d.len());
        d.insert(0, b"one two three four five six seven eight\n");
        d.end(Sel::at(0));
        let r = one_replacement(&d.take_changes()).unwrap();
        assert_eq!(p.spot(&d, r, 0), Some(9 * 40 / 19));
        assert_eq!(p.marks(&d, r), Some(vec![0]));
        // a deletion only, or changes that aren't one replacement: as the views' own following leaves them
        let only_delete = Change { at: 0, del: 19, ins: 0 };
        assert_eq!(p.spot(&d, only_delete, 0), None);
        assert_eq!(one_replacement(&[Change { at: 0, del: 1, ins: 0 }, Change { at: 5, del: 0, ins: 1 }]), None);
    }

    #[test]
    fn edits() {
        let mut d = crlf(b"{}\n  [1, 2]\n");
        let s = newline(&mut d, Sel::at(1), b"  ");
        assert_eq!(d.read(0, d.len()), b"{\r\n  \r\n}\n  [1, 2]\n");
        assert_eq!(s, Sel::at(5));
        let mut d = crlf(b"a\nb\nc");
        let s = move_lines(&mut d, Sel::at(0), true).unwrap();
        assert_eq!(d.read(0, d.len()), b"b\r\na\nc");
        assert_eq!(s, Sel::at(3));
        let mut d = crlf(b"a\nb\nc");
        delete_lines(&mut d, Sel::at(2)).unwrap();
        assert_eq!(d.read(0, d.len()), b"a\nc");
        let mut d = crlf(b"a\nb\nc");
        delete_lines(&mut d, Sel::at(4)).unwrap();
        assert_eq!(d.read(0, d.len()), b"a\nb");
        let mut d = crlf(b"x\ny");
        let s = indent_lines(&mut d, Sel::new(0, 3), Indent::Tabs, 4, false).unwrap();
        assert_eq!(d.read(0, d.len()), b"\tx\n\ty");
        assert_eq!(s, Sel::new(0, 5));
        indent_lines(&mut d, s, Indent::Tabs, 4, true).unwrap();
        assert_eq!(d.read(0, d.len()), b"x\ny");
        assert_eq!(normalize_eols(b"a\nb\r\nc\rd", b"\r\n"), b"a\r\nb\r\nc\r\nd");
        let mut d = crlf(b"ab");
        let s = duplicate(&mut d, Sel::at(1)).unwrap();
        assert_eq!(d.read(0, d.len()), b"ab\r\nab");
        assert_eq!(s, Sel::at(5));
        // Join lines: the caret's line and the next; then the lines a selection touches, as one step to undo
        let mut d = crlf(b"  a  \r\n\t b\r\nc\r\nd");
        assert_eq!(join_lines(&mut d, Sel::at(1)), Ok((Sel::at(3), 1)));
        assert_eq!(d.read(0, d.len()), b"  a b\r\nc\r\nd");
        assert_eq!(join_lines(&mut d, Sel::new(0, 8)), Ok((Sel::new(0, 7), 1)));
        assert_eq!(d.read(0, d.len()), b"  a b c\r\nd");
        d.undo();
        assert_eq!(d.read(0, d.len()), b"  a b\r\nc\r\nd");
        // (a selection ending at a line's start doesn't take that line; one within a line joins it with the next)
        let mut d = crlf(b"a\nb\nc\nd");
        assert_eq!(join_lines(&mut d, Sel::new(0, 4)), Ok((Sel::new(0, 3), 1)));
        assert_eq!(d.read(0, d.len()), b"a b\nc\nd");
        assert_eq!(join_lines(&mut d, Sel::new(4, 5)), Ok((Sel::at(5), 1)));
        assert_eq!(d.read(0, d.len()), b"a b\nc d");
        assert_eq!(join_lines(&mut d, Sel::at(6)), Err("Nothing to join: this is the last line."));
        assert_eq!(d.read(0, d.len()), b"a b\nc d");
        // Enter on a line of nothing but indentation takes the indentation along instead of leaving it behind.
        let mut d = crlf(b"  x\n    \ny");
        let s = newline(&mut d, Sel::at(8), b"  ");
        assert_eq!(d.read(0, d.len()), b"  x\n\r\n    \ny");
        assert_eq!(s, Sel::at(10));
    }

    #[test]
    fn indenting_at_once_matches_line_by_line() {
        let text = b"a\n  b\n\n\tc\r\n     d\r\n\r\ne  \n    \nf";
        let len = text.len() as u64;
        for ind in [Indent::Tabs, Indent::Spaces(2), Indent::Spaces(4)] {
            for outdent in [false, true] {
                for anchor in 0..=len {
                    for caret in [0, 1, 3, 7, 12, 20, len - 1, len] {
                        let sel = Sel::new(anchor, caret.min(len));
                        let mut one = Document::from_text(text);
                        let mut each = Document::from_text(text);
                        let a = indent_lines(&mut one, sel, ind, 4, outdent).unwrap();
                        let lines = selected_lines(&each, sel).unwrap();
                        let width = match ind {
                            Indent::Spaces(n) => n as usize,
                            Indent::Tabs => 4,
                        };
                        let b = indent_each(&mut each, sel, &lines, &ind.unit(), width, outdent);
                        assert_eq!(one.read(0, one.len()), each.read(0, each.len()), "{ind:?} {outdent} {sel:?}");
                        assert_eq!(a, b, "{ind:?} {outdent} {sel:?}");
                        // one undo step brings it all back
                        if one.can_undo() {
                            one.undo();
                            assert_eq!(one.read(0, one.len()), text);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn commenting_at_once_matches_line_by_line() {
        let text: &[u8] = b"a\n  b // x\n\n\t// c\r\n     d\r\n  \r\n//e  \n    \n// f";
        let ppcl: &[u8] = b"00010     SET(1)\n00020     C x\n\n  30\tGOTO 10\r\n00040 \r\nC top\n9 C\n# 00045 ON(\"A\")\n00050     c lower";
        for (text, style) in
            [(text, CommentStyle::Line("// ")), (text, CommentStyle::Line("REM ")), (ppcl, CommentStyle::AfterNumber("C "))]
        {
            let len = text.len() as u64;
            for anchor in 0..=len {
                for caret in [0, 1, 3, 7, 12, 20, len - 1, len] {
                    let sel = Sel::new(anchor, caret.min(len));
                    let mut one = Document::from_text(text);
                    let mut each = Document::from_text(text);
                    let a = toggle_comment_with(&mut one, sel, style, u64::MAX).unwrap();
                    let b = toggle_comment_with(&mut each, sel, style, 0).unwrap();
                    assert_eq!(one.read(0, one.len()), each.read(0, each.len()), "{sel:?}");
                    assert_eq!(a, b, "{sel:?}");
                    // and back
                    let a2 = toggle_comment_with(&mut one, a, style, u64::MAX).unwrap();
                    let b2 = toggle_comment_with(&mut each, b, style, 0).unwrap();
                    assert_eq!(one.read(0, one.len()), each.read(0, each.len()), "{sel:?} again");
                    assert_eq!(a2, b2, "{sel:?} again");
                }
            }
        }
    }

    #[test]
    fn ppcl_comments_go_after_each_line_number() {
        let style = CommentStyle::AfterNumber("C ");
        let text: &[u8] = b"00010     SET(1,\"A\")\r\n100 ON(\"B\")\r\n00030     \r\nGOTO 10\r\n# 00040\tOFF(\"B\")\r\n";
        let commented: &[u8] = b"00010     C SET(1,\"A\")\r\n100 C ON(\"B\")\r\n00030     \r\nC GOTO 10\r\n# 00040\tC OFF(\"B\")\r\n";
        let mut d = Document::from_text(text);
        let all = Sel::new(0, d.len());
        let s = toggle_comment(&mut d, all, style).unwrap();
        assert_eq!(d.read(0, d.len()), commented);
        toggle_comment(&mut d, s, style).unwrap();
        assert_eq!(d.read(0, d.len()), text);
        // a comment line's `C` is taken off (a tab after it stays)
        let mut d = Document::from_text(b"01096     C\tNOTE\n01098     C");
        let all = Sel::new(0, d.len());
        toggle_comment(&mut d, all, style).unwrap();
        assert_eq!(d.read(0, d.len()), b"01096     \tNOTE\n01098     ");
    }

    #[test]
    fn closing_brackets_line_up_with_their_opening_line() {
        let mut d = Document::from_text(b"  if (x) {\n      ");
        let s = close_bracket(&mut d, Sel::at(17), b'}').unwrap();
        assert_eq!(d.read(0, d.len()), b"  if (x) {\n  }");
        assert_eq!(s, Sel::at(14));
        // no opening bracket around: typed as usual (a `}` in a TSV row or a makefile recipe keeps its tab)
        let mut d = Document::from_text(b"a\n      ");
        assert!(close_bracket(&mut d, Sel::at(8), b']').is_none());
        let mut d = Document::from_text(b"a\n\t\t");
        assert!(close_bracket(&mut d, Sel::at(4), b'}').is_none());
        // nested: the line of the bracket it closes
        let mut d = Document::from_text(b"[\n  [1,\n   2],\n  {\n    ");
        let end = d.len();
        close_bracket(&mut d, Sel::at(end), b'}').unwrap();
        assert!(d.read(0, d.len()).ends_with(b"  {\n  }"));
        // text before the caret, or already in place: typed as usual
        let mut d = Document::from_text(b"{\n  x ");
        assert!(close_bracket(&mut d, Sel::at(6), b'}').is_none());
        let mut d = Document::from_text(b"{\n");
        assert!(close_bracket(&mut d, Sel::at(2), b'}').is_none());
    }

    #[test]
    fn indentation_is_detected() {
        assert_eq!(detect_indent(b"a\n\tb\n\t\tc\n\td\n"), Some(Indent::Tabs));
        assert_eq!(detect_indent(b"a:\n  b:\n    c: 1\n  d: 2\n"), Some(Indent::Spaces(2)));
        assert_eq!(detect_indent(b"def f():\n    if x:\n        y()\n    return 1\n"), Some(Indent::Spaces(4)));
        // block comments in a tab-indented file
        assert_eq!(detect_indent(b"/*\n * x\n * y\n */\nint f() {\n\treturn 1;\n\tx;\n\ty;\n}\n"), Some(Indent::Tabs));
        assert_eq!(detect_indent(b"no\nindentation\nhere\n"), None);
        assert_eq!(detect_indent(b""), None);
        assert_eq!(detect_indent(b"    starts indented\nx\n"), Some(Indent::Spaces(4)));
    }

    #[test]
    fn overtype_replaces_characters_but_not_line_breaks() {
        let mut d = Document::from_text("abc\r\néx".as_bytes());
        let s = overtype(&mut d, Sel::at(1), b"X");
        let s = overtype(&mut d, s, b"Y");
        assert_eq!(d.read(0, d.len()), b"aXY\r\n\xC3\xA9x");
        // at the end of the line it adds instead
        let s = overtype(&mut d, s, b"Z");
        assert_eq!(d.read(0, d.len()), b"aXYZ\r\n\xC3\xA9x");
        assert_eq!(s, Sel::at(4));
        // a whole character goes, and a selection is replaced as usual
        let s = overtype(&mut d, Sel::at(6), b"e");
        assert_eq!(d.read(0, d.len()), b"aXYZ\r\nex");
        assert_eq!(s, Sel::at(7));
        overtype(&mut d, Sel::new(0, 2), b"Q");
        assert_eq!(d.read(0, d.len()), b"QYZ\r\nex");
        // a lone CR is a character like any other; CRLF is a line break
        let mut d = Document::from_text(b"a\rb\r\nc");
        let s = overtype(&mut d, Sel::at(1), b"X");
        assert_eq!(d.read(0, d.len()), b"aXb\r\nc");
        overtype(&mut d, Sel::at(s.caret + 1), b"Y");
        assert_eq!(d.read(0, d.len()), b"aXbY\r\nc");
        // typed one after another: one undo step
        let mut d = Document::from_text(b"hello");
        let mut s = Sel::at(0);
        for c in [b"j", b"e", b"l"] {
            s = overtype(&mut d, s, c);
        }
        assert_eq!(d.read(0, d.len()), b"jello");
        d.undo();
        assert_eq!(d.read(0, d.len()), b"hello");
    }

    #[test]
    fn brackets_pair_up() {
        let d = Document::from_text(b"f(a[1], {b: (2)}) x");
        // before the caret first, then after it
        assert_eq!(matching_bracket(&d, 2), Some((1, 16)));
        assert_eq!(matching_bracket(&d, 1), Some((1, 16)));
        assert_eq!(matching_bracket(&d, 17), Some((16, 1)));
        assert_eq!(matching_bracket(&d, 16), Some((15, 8)));
        assert_eq!(matching_bracket(&d, 9), Some((8, 15)));
        assert_eq!(matching_bracket(&d, 18), None);
        // unmatched: nothing
        let d = Document::from_text(b"((x)");
        assert_eq!(matching_bracket(&d, 0), None);
        assert_eq!(matching_bracket(&d, 1), Some((1, 3)));
        assert_eq!(matching_bracket(&d, 2), Some((1, 3)));
    }

    #[test]
    fn brackets_are_gone_to_and_selected() {
        //                           0123456789012345678901
        let d = Document::from_text(b"f(a, [b, c], {d: (e)})");
        // next to a bracket: to the same side of its partner, and back
        assert_eq!(bracket_jump(&d, 2), Some(22));
        assert_eq!(bracket_jump(&d, 22), Some(2));
        assert_eq!(bracket_jump(&d, 1), Some(21));
        // inside a pair: its closing bracket
        assert_eq!(bracket_jump(&d, 7), Some(10));
        assert_eq!(bracket_jump(&d, 15), Some(20));
        // inside, then the brackets too, then the next pair out
        assert_eq!(bracket_select(&d, 7, 7), Some((6, 10)));
        assert_eq!(bracket_select(&d, 6, 10), Some((5, 11)));
        assert_eq!(bracket_select(&d, 5, 11), Some((2, 21)));
        assert_eq!(bracket_select(&d, 2, 21), Some((1, 22)));
        assert_eq!(bracket_select(&d, 1, 22), None);
        // a selection running out of a pair: the pair around all of it
        assert_eq!(bracket_select(&d, 7, 16), Some((2, 21)));
        // the caret at a bracket: that pair
        assert_eq!(bracket_select(&d, 18, 18), Some((18, 19)));
        assert_eq!(bracket_select(&d, 13, 13), Some((14, 20)));
        // none
        let d = Document::from_text(b"no brackets) here");
        assert_eq!(bracket_jump(&d, 3), None);
        assert_eq!(bracket_select(&d, 3, 3), None);
        // a pair left open is passed over
        let d = Document::from_text(b"[ ( x ]");
        assert_eq!(enclosing_brackets(&d, 4, 4), Some((0, 6)));
    }

    #[test]
    fn words_and_characters_are_counted_in_pieces() {
        let text = "Hello, wörld!\r\n  two\u{a0}words\u{3000}三 ".as_bytes();
        let all = count(text);
        assert_eq!(all, Counts { chars: bytecount::num_chars(text) as u64, words: 5 });
        // cut anywhere, even inside a character: the same
        for cut in 0..=text.len() {
            let mut c = Counter::default();
            c.feed(&text[..cut]);
            c.feed(&text[cut..]);
            assert_eq!(c.finish(), all, "cut at {cut}");
        }
        assert_eq!(count(b""), Counts::default());
        assert_eq!(count(b"   \n\t"), Counts { chars: 5, words: 0 });
        // broken UTF-8 counts like the selection count does
        let bad = b"a\xC3 b\x80c";
        assert_eq!(count(bad), Counts { chars: bytecount::num_chars(bad) as u64, words: 2 });
    }

    #[test]
    fn huge_lines_are_not_copied() {
        let mut big = vec![b'a'; (COPY_MAX + 10) as usize];
        big.extend_from_slice(b"\nb");
        let mut d = crlf(&big);
        assert_eq!(duplicate(&mut d, Sel::at(5)), Err(TOO_MUCH_TEXT));
        assert_eq!(move_lines(&mut d, Sel::at(5), true), Err(TOO_MUCH_TEXT));
        let end = d.len();
        assert_eq!(move_lines(&mut d, Sel::at(end), false), Err(TOO_MUCH_TEXT));
        assert_eq!(d.len(), big.len() as u64);
        let s = duplicate(&mut d, Sel::at(end)).unwrap();
        assert!(d.read(0, d.len()).ends_with(b"\nb\r\nb"));
        assert_eq!(s, Sel::at(d.len()));
    }
}

#[cfg(test)]
mod caret_tests {
    use super::*;

    fn text(doc: &Document) -> String {
        String::from_utf8(doc.read(0, doc.len())).unwrap()
    }

    fn lf(s: &str) -> Document {
        let mut d = Document::from_text(s.as_bytes());
        d.eol = Eol::Lf;
        d
    }

    #[test]
    fn typing_and_deleting_at_every_cursor() {
        let mut doc = lf("ab\ncd\nef");
        let (mut main, mut c) = (Sel::at(8), Carets::default());
        c.more = vec![Sel::at(2), Sel::at(5)];
        multi_edit(&mut doc, &mut main, &mut c, MultiEdit::Put(vec![b"X"]), EditKind::Typing);
        assert_eq!(text(&doc), "abX\ncdX\nefX");
        assert_eq!((main, c.more.clone()), (Sel::at(11), vec![Sel::at(3), Sel::at(7)]));
        multi_edit(&mut doc, &mut main, &mut c, MultiEdit::Put(vec![b"Y"]), EditKind::Typing);
        // one step to undo for the typing, as with one cursor
        doc.undo();
        assert_eq!(text(&doc), "ab\ncd\nef");
        let mut doc = lf("ab\ncd\nef");
        let (mut main, mut c) = (Sel::at(8), Carets { more: vec![Sel::at(2), Sel::new(3, 5)], ..Default::default() });
        multi_edit(&mut doc, &mut main, &mut c, MultiEdit::Delete { back: true, word: false }, EditKind::Backspace);
        assert_eq!(text(&doc), "a\n\ne");
        multi_edit(&mut doc, &mut main, &mut c, MultiEdit::Newline, EditKind::Other);
        assert_eq!(text(&doc), "a\n\n\n\ne\n");
        assert_eq!(c.count(), 3);
        assert_eq!(c.version, doc.version);
    }

    #[test]
    fn going_back_and_forward() {
        let doc = lf(&"line\n".repeat(100));
        let mut nav = Nav::default();
        let at = |tab, line: u64| Spot { tab, pos: line * 5 };
        // small moves aren't jumps; a jump keeps where it came from
        nav.note(at(1, 0), &doc);
        nav.note(at(1, 3), &doc);
        nav.note(at(1, 50), &doc);
        nav.note(at(1, 52), &doc);
        // another tab is a jump too
        nav.note(at(2, 0), &doc);
        let open = |_| true;
        assert_eq!(nav.go(true, at(2, 0), open), Some(at(1, 52)));
        nav.note(at(1, 52), &doc);
        assert_eq!(nav.go(true, at(1, 52), open), Some(at(1, 3)));
        nav.note(at(1, 3), &doc);
        assert_eq!(nav.go(true, at(1, 3), open), None);
        // forward retraces them
        assert_eq!(nav.go(false, at(1, 3), open), Some(at(1, 52)));
        nav.note(at(1, 52), &doc);
        assert_eq!(nav.go(false, at(1, 52), open), Some(at(2, 0)));
        // a jump after going back drops what was forward; a closed tab's places are passed over
        nav.note(at(2, 0), &doc);
        nav.note(at(2, 90), &doc);
        assert_eq!(nav.go(false, at(2, 90), open), None);
        assert_eq!(nav.go(true, at(2, 90), |t| t != 2), Some(at(1, 52)));
    }

    #[test]
    fn going_back_after_edits_and_page_keys() {
        let mut doc = lf(&"line\n".repeat(100));
        let mut nav = Nav::default();
        let at = |line: u64| Spot { tab: 1, pos: line * 5 };
        nav.note(at(80), &doc);
        nav.note(at(10), &doc);
        // ten lines deleted at the caret, above the place kept: it stays on its line
        doc.begin(EditKind::Other, Sel::at(50));
        doc.delete(50, 100);
        doc.end(Sel::at(50));
        nav.note(at(10), &doc);
        assert_eq!(nav.go(true, at(10), |_| true), Some(at(70)));
        // a screenful (Page Down) isn't a jump; more is
        let mut nav = Nav::default();
        nav.note_in(at(0), &doc, 30);
        nav.note_in(at(29), &doc, 30);
        assert_eq!(nav.go(true, at(29), |_| true), None);
        nav.note_in(at(70), &doc, 30);
        assert_eq!(nav.go(true, at(70), |_| true), Some(at(29)));
    }

    #[test]
    fn several_places_replaced_as_one_step() {
        let mut doc = Document::from_text(b"a teh b teh c");
        let sel = Sel::at(12);
        let after = replace_places(&mut doc, &[(2, 5), (8, 11)], b"thee", sel);
        assert_eq!(doc.read(0, doc.len()), b"a thee b thee c");
        assert_eq!(after, Sel::at(14));
        // inside a place: to its end
        let mut doc2 = Document::from_text(b"a teh b");
        assert_eq!(replace_places(&mut doc2, &[(2, 5)], b"the", Sel::at(3)), Sel::at(5));
        // one undo step
        doc.undo();
        assert_eq!(doc.read(0, doc.len()), b"a teh b teh c");
    }

    #[test]
    fn undo_puts_the_cursors_back() {
        // issue #5: typing at three cursors, then Undo: the text as it was, and all three cursors where they were
        let mut doc = lf("ab\ncd\nef");
        let (mut main, mut c) = (Sel::at(8), Carets { more: vec![Sel::at(2), Sel::at(5)], ..Default::default() });
        for t in [&b"x"[..], b"y"] {
            multi_edit(&mut doc, &mut main, &mut c, MultiEdit::Put(vec![t]), EditKind::Typing);
        }
        assert_eq!(text(&doc), "abxy\ncdxy\nefxy");
        let mut sel = doc.undo().unwrap();
        carets_after_undo(&doc, &mut sel, &mut c, true);
        assert_eq!(text(&doc), "ab\ncd\nef");
        assert_eq!((sel, c.ordered(sel).into_iter().map(|(s, _)| s.caret).collect::<Vec<_>>()), (Sel::at(8), vec![2, 5, 8]));
        // Redo: the typing again, the cursors after it
        let mut sel = doc.redo().unwrap();
        carets_after_undo(&doc, &mut sel, &mut c, false);
        assert_eq!(c.ordered(sel).into_iter().map(|(s, _)| s.caret).collect::<Vec<_>>(), vec![4, 9, 14]);
        assert_eq!(c.version, doc.version);
        // a step with one cursor brings none back; adding a cursor starts a new step
        let mut doc = lf("ab\ncd");
        let mut main = Sel::at(2);
        main = replace_selection(&mut doc, main, b"x", EditKind::Typing);
        let mut c = Carets { more: vec![Sel::at(6)], ..Default::default() };
        multi_edit(&mut doc, &mut main, &mut c, MultiEdit::Put(vec![b"y"]), EditKind::Typing);
        assert_eq!(text(&doc), "abxy\ncdy");
        let mut sel = doc.undo().unwrap();
        carets_after_undo(&doc, &mut sel, &mut c, true);
        assert_eq!((text(&doc).as_str(), sel, c.count()), ("abx\ncd", Sel::at(3), 2));
        let mut sel = doc.undo().unwrap();
        carets_after_undo(&doc, &mut sel, &mut c, true);
        assert_eq!((text(&doc).as_str(), sel, c.count()), ("ab\ncd", Sel::at(2), 1));
    }

    #[test]
    fn cursors_that_meet_become_one() {
        let mut doc = lf("abcdef");
        let (mut main, mut c) = (Sel::at(3), Carets { more: vec![Sel::at(2), Sel::at(1)], ..Default::default() });
        // Backspace three times: each deletes the character before it, and they meet at the start
        for _ in 0..3 {
            multi_edit(&mut doc, &mut main, &mut c, MultiEdit::Delete { back: true, word: false }, EditKind::Backspace);
        }
        assert_eq!(text(&doc), "def");
        assert_eq!((main, c.count()), (Sel::at(0), 1));
        // a caret inside another selection goes; the newer one stays
        let (mut main, mut c) = (Sel::new(0, 4), Carets { more: vec![Sel::at(2)], ..Default::default() });
        c.tidy(&mut main);
        assert_eq!((main, c.count()), (Sel::new(0, 4), 1));
    }

    #[test]
    fn copying_and_pasting_with_several() {
        let doc = lf("one two three");
        let (main, c) = (Sel::new(8, 13), Carets { more: vec![Sel::new(0, 3), Sel::at(5)], ..Default::default() });
        assert_eq!(multi_text(&doc, main, &c).as_deref(), Some(&b"one\nthree"[..]));
        assert_eq!(paste_parts(b"1\n2\n3\n", 3), vec![&b"1"[..], b"2", b"3"]);
        assert_eq!(paste_parts(b"1\r\n2", 3), vec![&b"1\r\n2"[..]]);
        let mut doc = lf("a\nb\nc");
        let (mut main, mut c) = (Sel::at(5), Carets { more: vec![Sel::at(1), Sel::at(3)], ..Default::default() });
        multi_edit(&mut doc, &mut main, &mut c, MultiEdit::Put(paste_parts(b"1\n2\n3", 3)), EditKind::Other);
        assert_eq!(text(&doc), "a1\nb2\nc3");
    }

    #[test]
    fn adding_and_taking_away_cursors() {
        let doc = lf("foo bar foo baz foo\nxy\nlonger line");
        let (mut main, mut c) = (Sel::at(1), Carets::default());
        // the word first, then the next ones, round to the start
        add_next_match(&doc, &mut main, &mut c, false).unwrap();
        assert_eq!(main, Sel::new(0, 3));
        add_next_match(&doc, &mut main, &mut c, false).unwrap();
        add_next_match(&doc, &mut main, &mut c, false).unwrap();
        assert_eq!((main, c.count()), (Sel::new(16, 19), 3));
        assert_eq!(add_next_match(&doc, &mut main, &mut c, false), Err("No other match."));
        remove_last_caret(&mut main, &mut c);
        assert_eq!((main, c.count()), (Sel::new(8, 11), 2));
        // skipping: the main one moves on instead
        add_next_match(&doc, &mut main, &mut c, true).unwrap();
        assert_eq!((main, c.count()), (Sel::new(16, 19), 2));
        // all of them
        let (mut main, mut c) = (Sel::new(8, 11), Carets::default());
        assert_eq!(all_matches(&doc, &mut main, &mut c), Ok(3));
        assert_eq!(main, Sel::new(8, 11));
        // Ctrl+click: added, then taken away
        let (mut main, mut c) = (Sel::at(0), Carets::default());
        toggle_caret(&doc, &mut main, &mut c, 21).unwrap();
        assert_eq!((main, c.more.clone()), (Sel::at(21), vec![Sel::at(0)]));
        toggle_caret(&doc, &mut main, &mut c, 21).unwrap();
        assert_eq!((main, c.count()), (Sel::at(0), 1));
        // above and below keep the column, short lines between
        let (mut main, mut c) = (Sel::at(5), Carets::default());
        add_caret_line(&doc, &mut main, &mut c, true, 4).unwrap();
        add_caret_line(&doc, &mut main, &mut c, true, 4).unwrap();
        assert_eq!(main, Sel::at(23 + 5));
        assert_eq!(c.more, vec![Sel::at(5), Sel::at(22)]);
        // that far into a very long line (a minified file): the same distance in bytes, no column worked out
        let far = BLOCK_COLS_MAX as usize * 4 + 10;
        let long = Document::from_text(format!("{}\n{}\nshort", "a".repeat(far + 5), "b".repeat(far + 20)).as_bytes());
        let (mut main, mut c) = (Sel::at(far as u64), Carets::default());
        add_caret_line(&long, &mut main, &mut c, true, 4).unwrap();
        assert_eq!(main, Sel::at((far + 5 + 1 + far) as u64));
        add_caret_line(&long, &mut main, &mut c, true, 4).unwrap();
        // (a short line: its end)
        assert_eq!(main, Sel::at(long.len()));
        // ... never inside a character: a line of two-byte ones below, the distance odd (round-2 review, Fable 1)
        let wide = Document::from_text(format!("{}\n{}", "a".repeat(far + 1), "\u{e9}".repeat(far)).as_bytes());
        let (mut main, mut c) = (Sel::at(far as u64 + 1), Carets::default());
        add_caret_line(&wide, &mut main, &mut c, true, 4).unwrap();
        assert_eq!(main, Sel::at((far + 2 + far) as u64));
        // line starts and ends
        let (mut main, mut c) = (Sel::new(2, 22), Carets::default());
        carets_on_lines(&doc, &mut main, &mut c, true).unwrap();
        assert_eq!((main, c.more.clone()), (Sel::at(22), vec![Sel::at(19)]));
    }

    #[test]
    fn moving_lines_with_both_kinds_of_line_break() {
        let mut doc = Document::from_text(b"l1\r\nl2\r\nl3\nl4\n");
        doc.eol = Eol::Crlf;
        // l1 and l2 selected whole (to the start of l3), moved down and up: still those two lines, whole
        let new = move_lines(&mut doc, Sel::new(0, 8), true).unwrap();
        assert_eq!(&doc.read(0, doc.len())[..], b"l3\r\nl1\r\nl2\nl4\n");
        assert_eq!(new, Sel::new(4, 11));
        let back = move_lines(&mut doc, new, false).unwrap();
        assert_eq!(&doc.read(0, doc.len())[..], b"l1\r\nl2\r\nl3\nl4\n");
        assert_eq!(back, Sel::new(0, 8));
    }

    #[test]
    fn ctrl_double_click_adds_the_word() {
        let doc = lf("one two\nthree");
        // (Ctrl+click added a caret in "two", the main one: the double-click makes it the word, "one" stays)
        let (mut main, mut c) = (Sel::at(5), Carets { more: vec![Sel::at(1)], ..Default::default() });
        add_caret_word(&doc, &mut main, &mut c, 5, false).unwrap();
        assert_eq!((main, c.more.clone()), (Sel::new(4, 7), vec![Sel::at(1)]));
        // (a triple: the line; elsewhere than the main one, a new one)
        add_caret_word(&doc, &mut main, &mut c, 10, true).unwrap();
        assert_eq!((main, c.more.clone()), (Sel::new(8, 13), vec![Sel::at(1), Sel::new(4, 7)]));
    }

    #[test]
    fn moving_the_cursors() {
        let doc = lf("abc\nde\nfghij");
        let mut main = Sel::at(0);
        let mut c = Carets { more: vec![Sel::at(2), Sel::at(9)], ..Default::default() };
        // (Up, Down, Home and End move the main one too, by the same rule; Left and Right leave it to the view)
        assert!(move_carets(&doc, &mut main, &mut c, CaretMove::Down, false, 4));
        assert_eq!((main, c.more.clone()), (Sel::at(4), vec![Sel::at(6), Sel::at(12)]));
        assert!(move_carets(&doc, &mut main, &mut c, CaretMove::Home, true, 4));
        assert_eq!((main, c.more.clone()), (Sel::at(4), vec![Sel::new(6, 4), Sel::new(12, 7)]));
        assert!(!move_carets(&doc, &mut main, &mut c, CaretMove::Left, false, 4));
        assert_eq!((main, c.more.clone()), (Sel::at(4), vec![Sel::at(4), Sel::at(7)]));
        // Home stops where the indentation ends, then at the line's start, at every cursor
        let doc = lf("    a\n\tb");
        let (mut main, mut c) = (Sel::at(5), Carets { more: vec![Sel::at(8)], ..Default::default() });
        move_carets(&doc, &mut main, &mut c, CaretMove::Home, false, 4);
        assert_eq!((main, c.more.clone()), (Sel::at(4), vec![Sel::at(7)]));
        move_carets(&doc, &mut main, &mut c, CaretMove::Home, false, 4);
        assert_eq!((main, c.more.clone()), (Sel::at(0), vec![Sel::at(6)]));
    }
}
