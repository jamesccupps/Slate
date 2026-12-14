//! A document: the piece table plus undo/redo, the file it belongs to, its encoding and line endings.
//!
//! Edits are grouped into undo steps between `begin` and `end`. Consecutive typing (or backspacing) at the caret
//! joins the previous step, so undo removes a run of typing at once; `seal` ends such a run.
//!
//! A big file is usable before its newline index is finished ("pending"): text, scrolling and search work right
//! away; line numbers come in as the index grows, and editing waits until it is complete (about a second for
//! hundreds of MB).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::buffer::{Buffer, Piece, Snapshot};
use super::source::Source;
use super::text::{self, CharClass, Encoding, Eol, char_class};

/// A selection: `caret` is where the cursor is, `anchor` the other end (equal when nothing is selected).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Sel {
    pub anchor: u64,
    pub caret: u64,
}

impl Sel {
    pub fn at(pos: u64) -> Sel {
        Sel { anchor: pos, caret: pos }
    }
    pub fn new(anchor: u64, caret: u64) -> Sel {
        Sel { anchor, caret }
    }
    pub fn start(&self) -> u64 {
        self.anchor.min(self.caret)
    }
    pub fn end(&self) -> u64 {
        self.anchor.max(self.caret)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.caret
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditKind {
    Typing,
    Backspace,
    DeleteForward,
    Other,
}

#[derive(Clone, Debug)]
enum Op {
    Insert { at: u64, pieces: Vec<Piece> },
    Delete { at: u64, pieces: Vec<Piece> },
}

fn plen(p: &[Piece]) -> u64 {
    p.iter().map(|x| x.len).sum()
}

fn append_pieces(dst: &mut Vec<Piece>, src: Vec<Piece>) {
    for p in src {
        if let Some(last) = dst.last_mut() {
            if last.src == p.src && last.start + last.len == p.start {
                last.len += p.len;
                last.nl += p.nl;
                continue;
            }
        }
        dst.push(p);
    }
}

struct Step {
    ops: Vec<Op>,
    before: Sel,
    after: Sel,
    kind: EditKind,
    /// State id after this step, and before it.
    state: u64,
    prev: u64,
    /// Multiple cursors: the other cursors' selections before the step and after it (None: there was one cursor),
    /// so Undo and Redo put them back too (issue #5).
    more: Option<Box<(Vec<Sel>, Vec<Sel>)>>,
}

impl Step {
    fn more_after(&self) -> &[Sel] {
        self.more.as_deref().map_or(&[], |m| &m.1)
    }
}

/// One change to the text, for views that keep positions (scroll position, search results) up to date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub at: u64,
    pub del: u64,
    pub ins: u64,
}

impl Change {
    /// Where `pos` ends up after this change (positions inside deleted text move to its start).
    pub fn map(&self, pos: u64) -> u64 {
        if pos <= self.at {
            pos
        } else if pos >= self.at + self.del {
            pos - self.del + self.ins
        } else {
            self.at
        }
    }
}

static VERSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_version() -> u64 {
    VERSIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// What the file looked like on disk when we last read or wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskInfo {
    pub len: u64,
    pub modified: SystemTime,
}

impl DiskInfo {
    /// Whether the file looks as it did when this was taken (`now`: what it looks like now). The session keeps the
    /// time in whole milliseconds (the file system has 100 ns or 1 ns): a time on a millisecond, as one read from the
    /// session is, matches any time within that millisecond. (Compared exactly, every tab put back with unsaved
    /// changes said another program had changed its file.)
    pub fn same(self, now: DiskInfo) -> bool {
        let ns = |t: SystemTime| t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let (a, b) = (ns(self.modified), ns(now.modified));
        self.len == now.len && (a == b || (a % 1_000_000 == 0 && a / 1_000_000 == b / 1_000_000))
    }
}

pub struct Document {
    buf: Buffer,
    /// While the main source is still being indexed: that source and where the document starts in it (after a BOM).
    pending: Option<(Arc<Source>, u64)>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    cur: Option<Step>,
    cur_reopened: bool,
    sealed: bool,
    state: u64,
    next_state: u64,
    saved: Option<u64>,
    /// Changes on every edit. Unique across all documents of the process, so a cache keyed on it can't confuse
    /// a reloaded document with the old one.
    pub version: u64,
    /// Which document this is (unique too, and kept through edits): a save that finishes after its tab got another
    /// document (a reload) leaves that one alone.
    id: u64,
    changes: Vec<Change>,
    pub path: Option<PathBuf>,
    pub encoding: Encoding,
    /// The file has a byte order mark (UTF-16 files may or may not).
    pub bom: bool,
    pub eol: Eol,
    pub disk: Option<DiskInfo>,
    /// Parts of the file that weren't text in its encoding (UTF-16 halves of characters without their other half,
    /// an odd byte at the end): they read as U+FFFD and can't be saved back as they were, so saving asks first.
    pub bad_units: u64,
    /// Text was put in after a read of the file failed (`Buffer::all_read_errors` went up): a failed read gives zeros,
    /// and an edit that copies text (Indent, a line tool, Paste of a copy) may have put them in, where nothing would
    /// show it any more (the part that failed may not be used now). Saving asks first; a save clears it.
    pub suspect: bool,
    /// `all_read_errors` at the last insert.
    errors_seen: u64,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    /// An empty, unsaved document.
    pub fn new() -> Document {
        Document::from_buffer(Buffer::new())
    }

    pub fn from_buffer(buf: Buffer) -> Document {
        Document {
            buf,
            pending: None,
            undo: Vec::new(),
            redo: Vec::new(),
            cur: None,
            cur_reopened: false,
            sealed: false,
            state: 0,
            next_state: 1,
            saved: Some(0),
            version: next_version(),
            id: next_version(),
            changes: Vec::new(),
            path: None,
            encoding: Encoding::Utf8,
            bom: false,
            eol: Eol::NATIVE,
            disk: None,
            bad_units: 0,
            suspect: false,
            errors_seen: 0,
        }
    }

    pub fn from_text(text: &[u8]) -> Document {
        let nl = bytecount::count(text, b'\n') as u64;
        Document::from_buffer(Buffer::from_source(Arc::new(Source::from_vec(text.to_vec())), nl))
    }

    /// A document over `[base, src.len())` of a file source whose index is still being built.
    pub fn new_pending(src: Arc<Source>, base: u64) -> Document {
        let mut buf = Buffer::new();
        let len = src.len().saturating_sub(base);
        let id = buf.push_source(src.clone());
        if len > 0 {
            buf.insert_pieces(0, &[Piece { src: id, start: base, len, nl: 0 }]);
        }
        let mut d = Document::from_buffer(buf);
        if src.index_complete() {
            d.buf.recount();
        } else {
            d.pending = Some((src, base));
        }
        d
    }

    pub fn buffer(&self) -> &Buffer {
        &self.buf
    }

    // ---- state ----

    pub fn is_ready(&self) -> bool {
        self.pending.is_none()
    }

    /// (bytes indexed, total) while the index is being built.
    pub fn index_progress(&self) -> Option<(u64, u64)> {
        self.pending.as_ref().map(|(s, _)| (s.indexed_bytes(), s.len()))
    }

    /// Call when the indexer reports progress; returns true when the document just became ready.
    pub fn poll_index(&mut self) -> bool {
        let done = matches!(&self.pending, Some((s, _)) if s.index_complete());
        if done {
            // The text is unchanged, so `version` stays (caches keyed on it remain valid).
            self.pending = None;
            self.buf.recount();
        }
        done
    }

    pub fn pending_source(&self) -> Option<Arc<Source>> {
        self.pending.as_ref().map(|(s, _)| s.clone())
    }

    /// Why the index of a pending document couldn't be finished (see `Source::build_index`). It then stays
    /// pending (readable, not editable) until it is opened again.
    pub fn index_error(&self) -> Option<String> {
        self.pending.as_ref().and_then(|(s, _)| s.index_error())
    }

    /// The files (not memory) the current text is read from: a big file, or the file it was last saved to.
    pub fn file_sources(&self) -> Vec<Arc<Source>> {
        self.buf.file_sources()
    }

    pub fn is_dirty(&self) -> bool {
        self.saved != Some(self.state)
    }
    pub fn mark_saved(&mut self) {
        self.saved = Some(self.state);
        self.sealed = true;
    }
    /// Marks the state as saved as of `state` (from `state_id`), e.g. when a save finishes after more edits.
    pub fn mark_saved_at(&mut self, state: u64) {
        self.saved = Some(state);
        self.sealed = true;
    }
    pub fn mark_dirty(&mut self) {
        self.saved = None;
    }
    pub fn state_id(&self) -> u64 {
        self.state
    }
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }

    /// Changes not taken yet (in order).
    pub fn pending_changes(&self) -> &[Change] {
        &self.changes
    }

    // ---- reading ----

    pub fn len(&self) -> u64 {
        self.buf.len()
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
    pub fn read(&self, a: u64, b: u64) -> Vec<u8> {
        self.buf.read(a, b)
    }
    pub fn read_into(&self, a: u64, b: u64, out: &mut Vec<u8>) {
        self.buf.read_into(a, b, out)
    }
    pub fn chunks(&self, a: u64, b: u64, f: &mut dyn FnMut(&[u8]) -> bool) -> bool {
        self.buf.chunks(a, b, f)
    }
    pub fn byte_at(&self, pos: u64) -> Option<u8> {
        self.buf.byte_at(pos)
    }
    pub fn snapshot(&mut self) -> Snapshot {
        self.buf.snapshot()
    }
    pub fn read_errors(&self) -> u64 {
        self.buf.read_errors()
    }

    // ---- lines (work while pending, with less information) ----

    pub fn next_newline(&self, off: u64) -> Option<u64> {
        match &self.pending {
            Some((s, base)) => s.find_nl_fwd(off + base, s.len()).map(|p| p - base),
            None => self.buf.next_newline(off),
        }
    }

    pub fn prev_newline(&self, off: u64) -> Option<u64> {
        match &self.pending {
            Some((s, base)) => s.find_nl_back(*base, off + base).map(|p| p - base),
            None => self.buf.prev_newline(off),
        }
    }

    /// 0-based line of `off`; None while that part of a big file isn't indexed yet.
    pub fn line_of(&self, off: u64) -> Option<u64> {
        match &self.pending {
            Some((s, base)) => {
                if off + base <= s.indexed_bytes() {
                    Some(s.count_nl(*base, off + base))
                } else {
                    None
                }
            }
            None => Some(self.buf.line_of(off)),
        }
    }

    /// Number of lines; None while pending.
    pub fn line_count(&self) -> Option<u64> {
        match &self.pending {
            Some(_) => None,
            None => Some(self.buf.line_count()),
        }
    }

    /// Start offset of a 0-based line; None while pending.
    pub fn line_start(&self, line: u64) -> Option<u64> {
        match &self.pending {
            Some(_) => None,
            None => Some(self.buf.line_start(line)),
        }
    }

    pub fn line_start_of(&self, off: u64) -> u64 {
        self.prev_newline(off).map_or(0, |p| p + 1)
    }

    /// Where `off` is as (line, bytes into it), to find the same place again with `offset_of_place` after the line
    /// breaks changed (CRLF to LF, say: an offset kept as it was would land elsewhere, or inside a CRLF).
    pub fn place_of(&self, off: u64) -> Option<(u64, u64)> {
        let line = self.line_of(off)?;
        Some((line, off - self.line_start_of(off)))
    }

    /// The offset of a place from `place_of` (at most its line's end).
    pub fn offset_of_place(&self, (line, col): (u64, u64)) -> Option<u64> {
        let start = self.line_start(line)?;
        Some((start + col).min(self.line_end_of(start)))
    }

    /// End of the text of the line containing `off` (before `\r\n` / `\n`).
    pub fn line_end_of(&self, off: u64) -> u64 {
        match self.next_newline(off) {
            Some(p) if p > 0 && self.byte_at(p - 1) == Some(b'\r') => p - 1,
            Some(p) => p,
            None => self.len(),
        }
    }

    // ---- characters and words ----

    /// The position after the character at `pos` (`\r\n` counts as one).
    pub fn next_char(&self, pos: u64) -> u64 {
        if pos >= self.len() {
            return self.len();
        }
        let b = self.read(pos, pos + 4);
        if b.starts_with(b"\r\n") {
            return pos + 2;
        }
        pos + text::char_len_at(&b).max(1) as u64
    }

    /// The position before the character that ends at `pos`.
    pub fn prev_char(&self, pos: u64) -> u64 {
        if pos == 0 {
            return 0;
        }
        let pos = pos.min(self.len());
        let s = pos.saturating_sub(4);
        let b = self.read(s, pos);
        if b.ends_with(b"\r\n") {
            return pos - 2;
        }
        pos - text::decode_char_before(&b).1.max(1) as u64
    }

    /// Ctrl+Right: to the end of the next word (or to the next line from the end of a line).
    pub fn word_right(&self, pos: u64) -> u64 {
        const LIMIT: u64 = 1 << 16;
        // (the text read a window at a time: a read for each character was an allocation each, 64K of them in a long
        // token)
        // (a place past the end, as a view not yet told its text got shorter has, is the end)
        let pos = pos.min(self.len());
        let mut w = Ahead::new(self, pos);
        let start = pos;
        let mut pos = pos;
        if matches!(w.char_at(pos), Some('\r' | '\n')) {
            return w.next_char(pos);
        }
        while let Some(c) = w.char_at(pos) {
            if char_class(c) != CharClass::Space || pos - start > LIMIT {
                break;
            }
            pos = w.next_char(pos);
        }
        let Some(c) = w.char_at(pos) else { return pos };
        let class = char_class(c);
        if class == CharClass::Newline {
            return pos;
        }
        while let Some(c) = w.char_at(pos) {
            if char_class(c) != class || pos - start > LIMIT {
                break;
            }
            pos = w.next_char(pos);
        }
        pos
    }

    /// Ctrl+Left: to the start of the previous word (or to the previous line from the start of a line).
    pub fn word_left(&self, pos: u64) -> u64 {
        const LIMIT: u64 = 1 << 16;
        let pos = pos.min(self.len());
        let mut w = Behind::new(self, pos);
        let start = pos;
        let mut pos = pos;
        if matches!(w.char_before(pos), Some('\r' | '\n')) {
            return w.prev_char(pos);
        }
        while let Some(c) = w.char_before(pos) {
            if char_class(c) != CharClass::Space || start - pos > LIMIT {
                break;
            }
            pos = w.prev_char(pos);
        }
        let Some(c) = w.char_before(pos) else { return pos };
        let class = char_class(c);
        if class == CharClass::Newline {
            return pos;
        }
        while let Some(c) = w.char_before(pos) {
            if char_class(c) != class || start - pos > LIMIT {
                break;
            }
            pos = w.prev_char(pos);
        }
        pos
    }

    /// The word (or run of spaces / punctuation) at `pos`, for double-click.
    pub fn word_at(&self, pos: u64) -> (u64, u64) {
        const LIMIT: u64 = 1 << 16;
        let pos = pos.min(self.len());
        let (mut ahead, mut behind) = (Ahead::new(self, pos), Behind::new(self, pos));
        let class = match ahead.char_at(pos) {
            Some(c) if char_class(c) != CharClass::Newline => char_class(c),
            _ => match behind.char_before(pos) {
                Some(c) if char_class(c) != CharClass::Newline => char_class(c),
                _ => return (pos, pos),
            },
        };
        let mut a = pos;
        while let Some(c) = behind.char_before(a) {
            if char_class(c) != class || pos - a > LIMIT {
                break;
            }
            a = behind.prev_char(a);
        }
        let mut b = pos;
        while let Some(c) = ahead.char_at(b) {
            if char_class(c) != class || b - pos > LIMIT {
                break;
            }
            b = ahead.next_char(b);
        }
        (a, b)
    }

    // ---- editing ----

    /// Ends the current typing run, so the next edit starts a new undo step.
    pub fn seal(&mut self) {
        self.sealed = true;
    }

    /// Starts an edit. Typing / backspacing right where the previous step of the same kind left the caret
    /// continues that step.
    pub fn begin(&mut self, kind: EditKind, before: Sel) {
        self.begin_more(kind, before, &[]);
    }

    /// `begin` with multiple cursors: `more` are the other cursors' selections (the previous step continues only if
    /// they're all where it left them too).
    pub fn begin_more(&mut self, kind: EditKind, before: Sel, more: &[Sel]) {
        if let Some(open) = &self.cur {
            // An edit was interrupted (a panic between begin and end): keep what it did as its own step.
            let after = open.after;
            self.end(after);
        }
        if kind != EditKind::Other && !self.sealed && before.is_empty() && self.redo.is_empty() {
            if let Some(top) = self.undo.last() {
                if top.kind == kind && top.after == before && top.state == self.state && top.more_after() == more {
                    self.cur = self.undo.pop();
                    self.cur_reopened = true;
                    return;
                }
            }
        }
        let more = (!more.is_empty()).then(|| Box::new((more.to_vec(), more.to_vec())));
        self.cur = Some(Step { ops: Vec::new(), before, after: before, kind, state: 0, prev: self.state, more });
        self.cur_reopened = false;
    }

    pub fn insert(&mut self, at: u64, text: &[u8]) {
        if text.is_empty() {
            return;
        }
        let errors = self.buf.all_read_errors();
        if errors > self.errors_seen {
            self.suspect = true;
        }
        self.errors_seen = errors;
        let pieces = self.buf.insert(at, text);
        self.changes.push(Change { at, del: 0, ins: text.len() as u64 });
        self.record(Op::Insert { at, pieces });
    }

    pub fn delete(&mut self, a: u64, b: u64) {
        let b = b.min(self.len());
        if a >= b {
            return;
        }
        let pieces = self.buf.delete(a, b);
        self.changes.push(Change { at: a, del: b - a, ins: 0 });
        self.record(Op::Delete { at: a, pieces });
    }

    /// Replaces the whole text with `src` (big transforms: formatting, replace all, conversions).
    pub fn replace_all_with(&mut self, src: Arc<Source>, nl: u64) {
        let len = src.len();
        let id = self.buf.push_source(src);
        let new = if len > 0 { vec![Piece { src: id, start: 0, len, nl }] } else { Vec::new() };
        let old_len = self.len();
        let old = self.buf.replace_all(&new);
        self.changes.push(Change { at: 0, del: old_len, ins: len });
        self.record(Op::Delete { at: 0, pieces: old });
        self.record(Op::Insert { at: 0, pieces: new });
    }

    fn record(&mut self, op: Op) {
        let step = self.cur.as_mut().expect("edit outside begin/end");
        match (step.ops.last_mut(), op) {
            (Some(Op::Insert { at, pieces }), Op::Insert { at: a2, pieces: p2 }) if *at + plen(pieces) == a2 => {
                append_pieces(pieces, p2);
            }
            (Some(Op::Delete { at, pieces }), Op::Delete { at: a2, pieces: p2 })
                if a2 + plen(&p2) == *at && step.kind == EditKind::Backspace =>
            {
                let mut joined = p2;
                append_pieces(&mut joined, std::mem::take(pieces));
                *pieces = joined;
                *at = a2;
            }
            (Some(Op::Delete { at, pieces }), Op::Delete { at: a2, pieces: p2 })
                if a2 == *at && step.kind == EditKind::DeleteForward =>
            {
                append_pieces(pieces, p2);
            }
            (_, op) => step.ops.push(op),
        }
    }

    pub fn end(&mut self, after: Sel) {
        self.end_more(after, &[]);
    }

    /// `end` with multiple cursors: `more` are the other cursors' selections after the edit.
    pub fn end_more(&mut self, after: Sel, more: &[Sel]) {
        let mut step = self.cur.take().expect("end() without begin()");
        if step.ops.is_empty() {
            if self.cur_reopened {
                self.undo.push(step);
            }
            return;
        }
        step.after = after;
        match &mut step.more {
            Some(m) => m.1 = more.to_vec(),
            None if !more.is_empty() => step.more = Some(Box::new((Vec::new(), more.to_vec()))),
            None => {}
        }
        step.state = self.next_state;
        self.next_state += 1;
        self.state = step.state;
        self.undo.push(step);
        self.redo.clear();
        self.sealed = false;
        self.version = next_version();
    }

    /// Where the last step left the selection, corrected (Format's caret, worked out by its path once the new text is
    /// in): Redo puts it there. Only while that step is what the text is.
    pub fn set_last_after(&mut self, after: Sel) {
        let state = self.state;
        if let Some(step) = self.undo.last_mut().filter(|s| s.state == state) {
            step.after = after;
        }
    }

    /// Undoes the last step; returns the selection to restore.
    pub fn undo(&mut self) -> Option<Sel> {
        let step = self.undo.pop()?;
        for op in step.ops.iter().rev() {
            match op {
                Op::Insert { at, pieces } => {
                    let n = plen(pieces);
                    self.buf.delete(*at, at + n);
                    self.changes.push(Change { at: *at, del: n, ins: 0 });
                }
                Op::Delete { at, pieces } => {
                    self.buf.insert_pieces(*at, pieces);
                    self.changes.push(Change { at: *at, del: 0, ins: plen(pieces) });
                }
            }
        }
        self.state = step.prev;
        let sel = step.before;
        self.redo.push(step);
        self.sealed = true;
        self.version = next_version();
        Some(sel)
    }

    /// The other cursors (multiple cursors) as they were before the step the last Undo took back, to put back with
    /// the selection it returned (none if there was one cursor).
    pub fn undone_more(&self) -> &[Sel] {
        self.redo.last().and_then(|s| s.more.as_deref()).map_or(&[], |m| &m.0)
    }

    /// The other cursors after the step the last Redo did again.
    pub fn redone_more(&self) -> &[Sel] {
        self.undo.last().map_or(&[], |s| s.more_after())
    }

    pub fn redo(&mut self) -> Option<Sel> {
        let step = self.redo.pop()?;
        for op in &step.ops {
            match op {
                Op::Insert { at, pieces } => {
                    self.buf.insert_pieces(*at, pieces);
                    self.changes.push(Change { at: *at, del: 0, ins: plen(pieces) });
                }
                Op::Delete { at, pieces } => {
                    let n = plen(pieces);
                    self.buf.delete(*at, at + n);
                    self.changes.push(Change { at: *at, del: n, ins: 0 });
                }
            }
        }
        self.state = step.state;
        let sel = step.after;
        self.undo.push(step);
        self.sealed = true;
        self.version = next_version();
        Some(sel)
    }

    /// Swaps the current content for `src` without an undo step (after saving, the file on disk holds exactly
    /// the current text). Undo history stays valid: it keeps its own references.
    pub fn rebase_on(&mut self, src: Arc<Source>, start: u64, nl: u64) {
        let len = src.len() - start;
        debug_assert_eq!(len, self.len());
        let id = self.buf.push_source(src);
        let new = if len > 0 { vec![Piece { src: id, start, len, nl }] } else { Vec::new() };
        self.buf.replace_all(&new);
        // Same text, same offsets: `version` stays so caches remain valid.
        self.release_unused();
    }

    /// After `saved` (an earlier snapshot of this text) was written to `src` from `start` on, while the text
    /// changed: what's still of `saved` reads from `src` from now on (`Buffer::move_onto`). Same text, so `version`
    /// stays; undo history keeps its own references.
    pub fn rebase_after_save(&mut self, saved: &Snapshot, src: Arc<Source>, start: u64) {
        self.buf.move_onto(saved, src, start);
        self.release_unused();
    }

    /// Lets go of sources only the old text used (e.g. the previous version of a big file after a save).
    pub fn release_unused(&mut self) {
        let mut ids = Vec::new();
        for step in self.undo.iter().chain(self.redo.iter()) {
            for op in &step.ops {
                let (Op::Insert { pieces, .. } | Op::Delete { pieces, .. }) = op;
                ids.extend(pieces.iter().map(|p| p.src));
            }
        }
        if let Some(step) = &self.cur {
            for op in &step.ops {
                let (Op::Insert { pieces, .. } | Op::Delete { pieces, .. }) = op;
                ids.extend(pieces.iter().map(|p| p.src));
            }
        }
        ids.sort_unstable();
        ids.dedup();
        self.buf.release_unused(&ids);
    }
}

/// The text from a place on, read a window at a time (`Document::word_right`, `word_at`): `char_at` and `next_char`
/// as the document's, without a read for each character.
struct Ahead<'a> {
    doc: &'a Document,
    /// `buf` is the text from `a` on.
    a: u64,
    buf: Vec<u8>,
}

impl<'a> Ahead<'a> {
    fn new(doc: &'a Document, a: u64) -> Ahead<'a> {
        Ahead { doc, a: a.min(doc.len()), buf: Vec::new() }
    }

    /// The text from `pos` (at or after `a`) on: at least 4 bytes, unless it ends sooner.
    fn from(&mut self, pos: u64) -> &[u8] {
        let have = self.a + self.buf.len() as u64;
        if pos + 4 > have && have < self.doc.len() {
            let to = (self.a + (self.buf.len() as u64 * 2).max(4096)).max(pos + 4).min(self.doc.len());
            let more = self.doc.read(have, to);
            self.buf.extend_from_slice(&more);
        }
        &self.buf[((pos - self.a) as usize).min(self.buf.len())..]
    }

    fn char_at(&mut self, pos: u64) -> Option<char> {
        if pos >= self.doc.len() {
            return None;
        }
        Some(text::decode_char(self.from(pos)).0)
    }

    fn next_char(&mut self, pos: u64) -> u64 {
        if pos >= self.doc.len() {
            return self.doc.len();
        }
        let b = self.from(pos);
        if b.starts_with(b"\r\n") {
            return pos + 2;
        }
        pos + text::char_len_at(b).max(1) as u64
    }
}

/// The text before a place, read a window at a time (`Document::word_left`, `word_at`): `char_before` and
/// `prev_char` as the document's, without a read for each character.
struct Behind<'a> {
    doc: &'a Document,
    /// `buf` is the text before `b`, from `b - buf.len()`.
    b: u64,
    buf: Vec<u8>,
}

impl<'a> Behind<'a> {
    fn new(doc: &'a Document, b: u64) -> Behind<'a> {
        Behind { doc, b: b.min(doc.len()), buf: Vec::new() }
    }

    /// The text before `pos` (at or before `b`): at least 4 bytes, unless it starts sooner.
    fn before(&mut self, pos: u64) -> &[u8] {
        // (a place past the end, as a view not yet told its text got shorter has, is the end)
        let pos = pos.min(self.b);
        let from = self.b - self.buf.len() as u64;
        if pos.saturating_sub(4) < from && from > 0 {
            let to = self.b.saturating_sub((self.buf.len() as u64 * 2).max(4096)).min(pos.saturating_sub(4));
            let mut more = self.doc.read(to, from);
            more.extend_from_slice(&self.buf);
            self.buf = more;
        }
        let from = self.b - self.buf.len() as u64;
        &self.buf[..(pos.max(from) - from) as usize]
    }

    fn char_before(&mut self, pos: u64) -> Option<char> {
        if pos == 0 {
            return None;
        }
        Some(text::decode_char_before(self.before(pos)).0)
    }

    fn prev_char(&mut self, pos: u64) -> u64 {
        if pos == 0 {
            return 0;
        }
        let pos = pos.min(self.doc.len());
        let b = self.before(pos);
        if b.ends_with(b"\r\n") {
            return pos - 2;
        }
        pos - text::decode_char_before(b).1.max(1) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_moves_from_past_the_end_go_from_the_end() {
        let doc = Document::from_text(b"one two");
        assert_eq!(doc.word_left(20), doc.word_left(7));
        assert_eq!(doc.word_right(20), 7);
        assert_eq!(doc.word_at(20), doc.word_at(7));
    }

    #[test]
    fn word_moves_read_a_window_at_a_time_and_land_where_they_did() {
        // CRLF and LF, characters of 2, 3 and 4 bytes, punctuation, and tokens longer than a window (4 KiB)
        let mut s = String::new();
        for i in 0..30 {
            s.push_str(&format!("word{i}, é€😀 x\r\n  ;;  {} b\n", "a".repeat(i * 200)));
        }
        let doc = Document::from_text(s.as_bytes());
        let len = doc.len();
        // the way they were: a read for each character
        let at = |p: u64| (p < len).then(|| text::decode_char(&doc.read(p, p + 4)).0);
        let before = |p: u64| (p > 0).then(|| text::decode_char_before(&doc.read(p.saturating_sub(4), p)).0);
        let run = |mut p: u64, class: CharClass, fwd: bool| {
            let start = p;
            loop {
                let c = if fwd { at(p) } else { before(p) };
                match c {
                    Some(c) if char_class(c) == class && start.abs_diff(p) <= 1 << 16 => {
                        p = if fwd { doc.next_char(p) } else { doc.prev_char(p) };
                    }
                    _ => return p,
                }
            }
        };
        let right = |p: u64| {
            if matches!(at(p), Some('\r' | '\n')) {
                return doc.next_char(p);
            }
            let p = run(p, CharClass::Space, true);
            match at(p).map(char_class) {
                None | Some(CharClass::Newline) => p,
                Some(c) => run(p, c, true),
            }
        };
        let left = |p: u64| {
            if matches!(before(p), Some('\r' | '\n')) {
                return doc.prev_char(p);
            }
            let p = run(p, CharClass::Space, false);
            match before(p).map(char_class) {
                None | Some(CharClass::Newline) => p,
                Some(c) => run(p, c, false),
            }
        };
        let mut p = 0;
        let mut k = 0;
        while p <= len {
            if k % 97 == 0 {
                assert_eq!(doc.word_right(p), right(p), "right from {p}");
                assert_eq!(doc.word_left(p), left(p), "left from {p}");
                let class = at(p).map(char_class).filter(|&c| c != CharClass::Newline).or(before(p).map(char_class).filter(|&c| c != CharClass::Newline));
                let want = class.map_or((p, p), |c| (run(p, c, false), run(p, c, true)));
                assert_eq!(doc.word_at(p), want, "word at {p}");
            }
            if p == len {
                break;
            }
            p = doc.next_char(p);
            k += 1;
        }
    }

    fn text(d: &Document) -> String {
        String::from_utf8(d.read(0, d.len())).unwrap()
    }

    #[test]
    fn text_put_in_after_a_failed_read_is_suspect() {
        use std::io::Write;
        // a file source that says it's longer than its file: reading its end fails, giving zeros
        let (mut f, path) = crate::core::source::create_temp_file().unwrap();
        f.write_all(&vec![b'x'; 300_000]).unwrap();
        let src = Arc::new(Source::from_file(f, 400_000, path, true, None));
        let mut d = Document::from_buffer(Buffer::from_source(src, 0));
        d.begin(EditKind::Other, Sel::at(0));
        d.insert(0, b"typed");
        d.end(Sel::at(0));
        assert!(!d.suspect);
        // Indent-like: the part that failed read, then put back in place of itself (no piece of the file left there)
        let copy = d.read(350_000, 350_010);
        d.begin(EditKind::Other, Sel::at(0));
        d.delete(350_000, 350_010);
        d.insert(350_000, &copy);
        d.end(Sel::at(0));
        assert!(d.suspect && d.read(350_000, 350_010) == vec![0; 10]);
    }

    #[test]
    fn a_place_is_found_again_after_the_line_breaks_change() {
        let mut d = Document::from_text(b"abc\ndef\nxy");
        let places: Vec<(u64, u64)> = [0, 2, 3, 4, 6, 8, 10].iter().map(|&p| d.place_of(p).unwrap()).collect();
        d.begin(EditKind::Other, Sel::at(0));
        d.replace_all_with(Arc::new(Source::from_vec(b"abc\r\ndef\r\nxy".to_vec())), 2);
        d.end(Sel::at(0));
        let back: Vec<u64> = places.iter().map(|&p| d.offset_of_place(p).unwrap()).collect();
        assert_eq!(back, [0, 2, 3, 5, 7, 10, 12]);
        // and back to LF
        d.begin(EditKind::Other, Sel::at(0));
        d.replace_all_with(Arc::new(Source::from_vec(b"abc\ndef\nxy".to_vec())), 2);
        d.end(Sel::at(0));
        let again: Vec<u64> = places.iter().map(|&p| d.offset_of_place(p).unwrap()).collect();
        assert_eq!(again, [0, 2, 3, 4, 6, 8, 10]);
    }

    fn typ(d: &mut Document, sel: &mut Sel, s: &str) {
        for ch in s.chars() {
            let mut b = [0u8; 4];
            let t = ch.encode_utf8(&mut b).as_bytes().to_vec();
            if ch == ' ' {
                d.seal();
            }
            d.begin(EditKind::Typing, *sel);
            d.insert(sel.caret, &t);
            *sel = Sel::at(sel.caret + t.len() as u64);
            d.end(*sel);
        }
    }

    #[test]
    fn typing_groups_by_word_and_undoes() {
        let mut d = Document::from_text(b"start\n");
        let mut sel = Sel::at(6);
        typ(&mut d, &mut sel, "hello world");
        assert_eq!(text(&d), "start\nhello world");
        assert!(d.is_dirty());
        assert_eq!(d.undo(), Some(Sel::at(11)));
        assert_eq!(text(&d), "start\nhello");
        assert_eq!(d.undo(), Some(Sel::at(6)));
        assert_eq!(text(&d), "start\n");
        assert!(!d.is_dirty());
        d.redo();
        d.redo();
        assert_eq!(text(&d), "start\nhello world");
        d.mark_saved();
        assert!(!d.is_dirty());
        d.undo();
        assert!(d.is_dirty());
        d.redo();
        assert!(!d.is_dirty());
    }

    #[test]
    fn backspace_and_delete_runs_merge() {
        let mut d = Document::from_text(b"abcdefgh");
        let mut sel = Sel::at(6);
        for _ in 0..3 {
            d.begin(EditKind::Backspace, sel);
            d.delete(sel.caret - 1, sel.caret);
            sel = Sel::at(sel.caret - 1);
            d.end(sel);
        }
        assert_eq!(text(&d), "abcgh");
        d.begin(EditKind::DeleteForward, sel);
        d.delete(3, 4);
        d.end(sel);
        d.begin(EditKind::DeleteForward, sel);
        d.delete(3, 4);
        d.end(sel);
        assert_eq!(text(&d), "abc");
        d.undo();
        assert_eq!(text(&d), "abcgh");
        d.undo();
        assert_eq!(text(&d), "abcdefgh");
        assert!(!d.can_undo());
    }

    #[test]
    fn moving_the_caret_starts_a_new_step() {
        let mut d = Document::from_text(b"");
        let mut sel = Sel::at(0);
        typ(&mut d, &mut sel, "ab");
        sel = Sel::at(0);
        typ(&mut d, &mut sel, "X");
        assert_eq!(text(&d), "Xab");
        d.undo();
        assert_eq!(text(&d), "ab");
    }

    #[test]
    fn replace_all_is_one_step() {
        let mut d = Document::from_text(b"one two");
        d.begin(EditKind::Other, Sel::at(0));
        d.replace_all_with(Arc::new(Source::from_vec(b"ONE\nTWO".to_vec())), 1);
        d.end(Sel::at(0));
        assert_eq!(text(&d), "ONE\nTWO");
        assert_eq!(d.line_count(), Some(2));
        d.undo();
        assert_eq!(text(&d), "one two");
        d.redo();
        assert_eq!(text(&d), "ONE\nTWO");
    }

    #[test]
    fn words_and_chars() {
        let d = Document::from_text("foo.bar  baz\r\nnext é".as_bytes());
        assert_eq!(d.word_right(0), 3);
        assert_eq!(d.word_right(3), 4);
        assert_eq!(d.word_right(4), 7);
        assert_eq!(d.word_right(7), 12);
        assert_eq!(d.word_right(12), 14);
        assert_eq!(d.word_left(14), 12);
        assert_eq!(d.word_left(12), 9);
        assert_eq!(d.word_at(5), (4, 7));
        assert_eq!(d.next_char(12), 14);
        assert_eq!(d.prev_char(14), 12);
        let end = d.len();
        assert_eq!(d.prev_char(end), end - 2);
        assert_eq!(d.line_end_of(0), 12);
    }

    #[test]
    fn change_mapping() {
        let c = Change { at: 10, del: 5, ins: 2 };
        assert_eq!(c.map(3), 3);
        assert_eq!(c.map(10), 10);
        assert_eq!(c.map(12), 10);
        assert_eq!(c.map(15), 12);
        assert_eq!(c.map(20), 17);
    }
}
