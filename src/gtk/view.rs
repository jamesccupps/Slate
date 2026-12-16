//! The text view on Linux: the document cut into display segments (`edit::segment_in`: a whole line, or pieces of
//! a long one), each laid out once by Pango and cached, drawn row by row with cairo; the caret, the selection,
//! scrolling and hit testing. Rows have one height (the font's), so a row is found by its y alone. The scroll
//! position is the segment at the top and the row in it, and the scrollbar maps bytes, not rows: nothing ever lays
//! out more than what's on screen, so an 800 MB line scrolls like a small file.
//!
//! Colors aren't Pango attributes: thousands of them per segment (minified JSON) made Pango shape the text in as
//! many pieces, a few milliseconds per segment. The text is laid out plain (bold and italic aside, which change the
//! font) and each row is drawn glyph by glyph with cairo, only the glyphs in view, in the colors of their bytes
//! (`draw_row`).

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use gtk4::cairo;
use gtk4::glib::prelude::Cast;
use gtk4::pango;

use crate::core::document::{Document, Sel};
use crate::core::text;
use crate::edit::{self, HlIndex, Seg, SEG};
use crate::highlight::{self, Lang, Span, State as HlState, Tok};
use crate::theme::{Theme, tok_color};

/// Bytes read around a segment, so its neighbours come from the same read.
const WINDOW_EXTRA: u64 = 64 * 1024;
/// Documents up to this size get exact coloring of what spans lines (block comments, multi-line strings...).
const HL_EXACT_MAX: u64 = 32 << 20;
/// Layouts kept: at most this many, and this much text.
const CACHE_MAX: usize = 3000;
const CACHE_BYTES: usize = 2 << 20;
/// A line indented more than this part of the width doesn't hang its wrapped rows under the indentation.
const HANG_MAX: f64 = 0.5;

/// The font and what text is laid out with.
#[derive(Clone)]
pub struct Style {
    pub font: pango::FontDescription,
    /// `font` as a hash, for the layouts' cache (`shape_of`): its name made once, not for every layout.
    pub font_key: u64,
    /// Every printable ASCII character's width (pixels, exact: whole Pango units) when they're all the same (a
    /// monospaced font): rows of it can be laid out in part (`Lay::cols`).
    pub ascii_w: Option<f64>,
    /// Width of a digit (and of most characters of a monospaced font), height of a row, and the baseline in it.
    pub char_w: f64,
    pub row_h: f64,
    pub baseline: f64,
    pub tab_size: u32,
    pub wrap: bool,
    pub line_numbers: bool,
    /// Dots for spaces, arrows for tabs and a mark for each line break (View → Show whitespace).
    pub show_whitespace: bool,
    /// Settings → Size the scrollbar by the text on screen (`Settings::thumb_by_text`).
    pub thumb_by_text: bool,
}

impl Style {
    pub fn new(ctx: &pango::Context, family: &str, points: f64, tab_size: u32, wrap: bool, line_numbers: bool) -> Style {
        let mut font = pango::FontDescription::from_string(family);
        font.set_size((points * pango::SCALE as f64) as i32);
        let m = ctx.metrics(Some(&font), None);
        let px = |v: i32| v as f64 / pango::SCALE as f64;
        let (asc, desc) = (px(m.ascent()), px(m.descent()));
        // (a monospaced font's "M" is its cell; the digit width can be a little narrower in some)
        let probe = pango::Layout::new(ctx);
        probe.set_font_description(Some(&font));
        probe.set_text("MMMMMMMMMM");
        let char_w = (probe.pixel_size().0 as f64 / 10.0).max(1.0);
        let row_h = (asc + desc).ceil().max(px(m.height()).ceil()) + 2.0;
        let font_key = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            font.to_string().hash(&mut h);
            h.finish()
        };
        let baseline = ((row_h - asc - desc) / 2.0 + asc).round();
        // (all 95 in a row as wide as 95 of one: no kerning, no character of another width)
        probe.set_text(&(0x20u8..0x7F).map(|b| b as char).collect::<String>());
        let all = probe.size().0;
        probe.set_text("M");
        let one = probe.size().0;
        let ascii_w = (one > 0 && all == one * 95).then(|| one as f64 / pango::SCALE as f64);
        let (show_whitespace, thumb_by_text) = (false, false);
        Style { font, font_key, ascii_w, char_w, row_h, baseline, tab_size, wrap, line_numbers, show_whitespace, thumb_by_text }
    }
}

/// The text area: what lays text out there, and its size (without the gutter), in pixels.
pub struct Geom {
    pub pango: pango::Context,
    pub width: f64,
    pub height: f64,
}

/// What the view needs to lay text out and draw it.
pub struct Ctx<'a> {
    pub doc: &'a Document,
    pub lang: Lang,
    pub style: &'a Style,
    pub theme: &'a Theme,
    pub pango: &'a pango::Context,
    /// The text area's size (without the gutter), in pixels.
    pub width: f64,
    pub height: f64,
}

impl Ctx<'_> {
    pub fn visible_rows(&self) -> usize {
        ((self.height / self.style.row_h).floor() as usize).max(1)
    }
}

/// A laid out segment: the layout, which display byte is which byte of the segment (`map`, one more at the end:
/// the segment's length), and its lines' y and baseline in the layout (Pango units).
pub struct Lay {
    pub layout: pango::Layout,
    pub map: Vec<u32>,
    pub line_y: Vec<i32>,
    /// The colored display ranges `[a, b)` (sorted, never crossing) and their colors.
    pub colors: Vec<(u32, u32, u32)>,
    bytes: usize,
    /// Where the text an input method is composing starts (display index), in the caret's segment while it does
    /// (`map` gives its bytes the caret's byte, so everything after it maps as before).
    pub composing: Option<i32>,
    /// Word wrap off, a long row of printable ASCII in a monospaced font: only the columns around those in view are
    /// laid out (`View::slice_of`), as on Windows. (An 8 KiB row of a minified file laid out whole for the 150
    /// characters that show: Fable's finding 5.)
    pub cols: Option<Cols>,
}

/// A row laid out in part (`Lay::cols`): every character `cw` wide, so display index `i` is at `i × cw`, laid out or
/// not; the layout's index 0 is display index `a`, of the row's `n`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cols {
    pub cw: f64,
    pub a: i32,
    pub n: i32,
}

/// Rows at least this long are laid out in part with word wrap off (`Lay::cols`).
const SLICE_MIN: u64 = 1024;
/// The columns laid out start and end on this grid (scrolling within it lays nothing out again)...
const SLICE_BLOCK: u32 = 256;
/// ...with at least this many columns either side of those in view.
const SLICE_MARGIN: u32 = 64;

impl Lay {
    /// Display index 0 of the layout (`cols`).
    fn base(&self) -> u32 {
        self.cols.map_or(0, |c| c.a as u32)
    }

    /// How wide the text is (pixels).
    pub fn width(&self) -> f64 {
        match self.cols {
            Some(c) => c.n as f64 * c.cw,
            None => self.layout.pixel_size().0 as f64,
        }
    }

    /// Where `draw_row` draws layout line `line` from (pixels, in the layout): the line's own x (an indent, a wrapped
    /// row hanging under the indentation).
    pub fn row_x(&self, line: usize) -> f64 {
        if let Some(c) = self.cols {
            return c.a as f64 * c.cw;
        }
        let Some(l) = self.layout.line_readonly(line as i32) else { return 0.0 };
        self.x_of(l.start_index()) - line_x_from_start(self, line)
    }

    /// The x ranges (pixels, in the layout) of display range `[ia, ib)` on layout line `line`.
    pub fn x_ranges(&self, line: usize, ia: i32, ib: i32) -> Vec<(f64, f64)> {
        if let Some(c) = self.cols {
            return vec![(ia as f64 * c.cw, ib as f64 * c.cw)];
        }
        let Some(l) = self.layout.line_readonly(line as i32) else { return Vec::new() };
        let s = pango::SCALE as f64;
        l.x_ranges(ia, ib).chunks(2).filter(|p| p.len() == 2).map(|p| (p[0] as f64 / s, p[1] as f64 / s)).collect()
    }

    /// The color of display byte `i` (None: the text's own).
    fn color_at(&self, i: u32) -> Option<u32> {
        let k = self.colors.partition_point(|c| c.1 <= i);
        self.colors.get(k).filter(|c| c.0 <= i).map(|c| c.2)
    }

    pub fn lines(&self) -> usize {
        self.line_y.len().max(1)
    }

    /// The display index of byte `rel` of the segment (the first that's at or after it).
    pub fn disp(&self, rel: u64) -> i32 {
        self.map.partition_point(|&m| (m as u64) < rel) as i32
    }

    /// The byte of the segment display index `i` is (or the segment's end).
    pub fn rel(&self, i: i32) -> u64 {
        *self.map.get(i.max(0) as usize).unwrap_or(self.map.last().unwrap_or(&0)) as u64
    }

    /// The layout line display index `i` is on (`trailing`: an index at a wrap belongs to the line before).
    pub fn line_of(&self, i: i32, trailing: bool) -> usize {
        if self.cols.is_some() {
            return 0;
        }
        let (line, _) = self.layout.index_to_line_x(i, trailing);
        (line.max(0) as usize).min(self.lines() - 1)
    }

    /// x (pixels, in the layout) of display index `i`.
    pub fn x_of(&self, i: i32) -> f64 {
        if let Some(c) = self.cols {
            return i as f64 * c.cw;
        }
        self.layout.index_to_pos(i).x() as f64 / pango::SCALE as f64
    }

    /// The display range `[a, b)` of layout line `line`.
    pub fn line_range(&self, line: usize) -> (i32, i32) {
        if let Some(c) = self.cols {
            return (0, c.n);
        }
        match self.layout.line_readonly(line as i32) {
            Some(l) => (l.start_index(), l.start_index() + l.length()),
            None => (0, 0),
        }
    }

    /// The display index nearest x (pixels, in the layout) on layout line `line`.
    pub fn index_at(&self, line: usize, x: f64) -> i32 {
        // (the nearer edge of the character there, as `xy_to_index` gives it)
        if let Some(c) = self.cols {
            return ((x / c.cw + 0.5).floor() as i32).clamp(0, c.n);
        }
        let y = self.line_y.get(line).copied().unwrap_or(0) + 1;
        let (_, idx, trailing) = self.layout.xy_to_index((x * pango::SCALE as f64) as i32, y);
        // (trailing: past the middle of a cluster; the index after it, which can't leave the line)
        let (a, b) = self.line_range(line);
        let mut i = idx;
        if trailing > 0 {
            i = self.next_index(idx);
        }
        i.clamp(a, b)
    }

    /// The display index after the character at `i`.
    fn next_index(&self, i: i32) -> i32 {
        if let Some(c) = self.cols {
            return (i + 1).min(c.n);
        }
        let text = self.layout.text();
        let s = text.as_str();
        let i = (i.max(0) as usize).min(s.len());
        match s[i..].chars().next() {
            Some(c) => (i + c.len_utf8()) as i32,
            None => i as i32,
        }
    }
}

/// A row on screen: layout line `line` of segment `seg`, at `y` (pixels, in the text area).
#[derive(Clone)]
pub struct VisRow {
    pub seg: Seg,
    pub lay: Rc<Lay>,
    pub line: usize,
    pub y: f64,
    /// 1-based line number on the first row of a line (when it's known).
    pub line_no: Option<u64>,
}

struct CacheEntry {
    lay: Rc<Lay>,
    used: u64,
}

#[derive(Default)]
struct TextWindow {
    start: u64,
    data: Vec<u8>,
    version: u64,
    len: u64,
    valid: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Drag {
    /// A column selection (Alt+drag: `View::block`).
    Block,
    /// The selection taken by the mouse to somewhere else (pressed in it at `at`, at `x`, `y` in the text): it moves
    /// once the mouse has (`moved`), and `View::drop_at` shows where it goes.
    Text { at: u64, x: i32, y: i32, moved: bool },
    Chars,
    Words(u64, u64),
    Lines(u64, u64),
}

pub struct View {
    pub sel: Sel,
    /// The x the caret keeps while it moves up and down (pixels, in the text).
    pub want_x: Option<f64>,
    /// The segment at the top, and the row in it.
    pub top: u64,
    pub top_row: usize,
    pub scroll_x: f64,
    /// Widest row seen lately (horizontal scrolling without word wrap).
    pub max_w: f64,
    pub rows: Vec<VisRow>,
    /// The scrollbar, once the lines are counted (`edit::thumb_share`): the thumb's share of the bar, and the top as
    /// far down as it goes (bytes), the bar's range. None: by the bytes on screen.
    pub bar: Option<(f64, u64)>,
    /// `max_top`'s top kept for `bar`, with what it depends on.
    last_top: Option<((u64, u64, u64, u64, bool, u64), u64)>,
    pub drag: Option<Drag>,
    /// Where text dragged with the mouse would go (`Drag::Text`).
    pub drop_at: Option<u64>,
    /// A column selection (Alt+drag, Shift+Alt+arrows): what's selected instead of `sel` (whose caret is at the
    /// block's caret).
    pub block: Option<edit::Block>,
    /// Multiple cursors: the others besides `sel` (`edit::Carets`; none unless the user made some).
    pub carets: edit::Carets,
    /// The starts of the lines bookmarked, in order (`edit::toggle_mark`); they follow edits (`sync`).
    pub bookmarks: Vec<u64>,
    /// Find in selection: the part of the text the find bar searches (drawn faintly); it follows edits (`sync`).
    pub scope: Option<(u64, u64)>,
    cache: HashMap<u64, CacheEntry>,
    cache_bytes: usize,
    tick: u64,
    win: TextWindow,
    hl: HlIndex,
    /// The layout settings the cache is for (width, wrap, font...).
    shape: u64,
    spans: Vec<Span>,
    /// Each segment's cache key, for one version of the document (no reading and hashing it every frame).
    /// A segment's layout's key, by its place and the columns that would be laid out (`slice_of`).
    keys: HashMap<(u64, u64, Option<(i32, i32)>), u64>,
    keys_version: u64,
    /// Text an input method is composing, shown at the caret (`set_composing`).
    pub composing: Option<edit::Composing>,
    /// The caret's segment laid out with it (by everything its layout depends on).
    composed: Option<(u64, Rc<Lay>)>,
    /// The bracket pair at the caret, for (document version, caret).
    bracket: Option<((u64, u64), Option<(u64, u64)>)>,
}

impl Default for View {
    fn default() -> Self {
        View::new()
    }
}

/// What an input method composes, from GTK's preedit: its text, its attributes (a clause where they change; one with a
/// background, which input methods use to mark the clause being converted, is that one) and the cursor (characters).
pub fn composing_of(text: &str, attrs: &pango::AttrList, cursor: i32) -> edit::Composing {
    let n = text.len() as i32;
    let mut clauses = Vec::new();
    let mut it = attrs.iterator();
    loop {
        let (a, b) = it.range();
        let (a, b) = (a.clamp(0, n), b.clamp(0, n));
        if b > a && text.is_char_boundary(a as usize) && text.is_char_boundary(b as usize) {
            clauses.push((a as usize, b as usize, it.get(pango::AttrType::Background).is_some()));
        }
        if !it.next_style_change() {
            break;
        }
    }
    if clauses.is_empty() && n > 0 {
        clauses.push((0, n as usize, false));
    }
    let cursor = text.char_indices().nth(cursor.max(0) as usize).map_or(text.len(), |(i, _)| i);
    edit::Composing { text: text.to_string(), clauses, cursor }
}

/// A color 0xAARRGGBB for cairo.
pub fn set_color(cr: &cairo::Context, argb: u32) {
    let f = |s: u32| ((argb >> s) & 0xFF) as f64 / 255.0;
    cr.set_source_rgba(f(16), f(8), f(0), f(24));
}

/// The segment's bytes as text Pango can lay out: control characters as their symbols (␀, ␍...), bytes that
/// aren't UTF-8 as U+FFFD; with which byte of the segment each display byte is.
pub fn display_text(bytes: &[u8]) -> (String, Vec<u32>) {
    let mut out = String::with_capacity(bytes.len());
    let mut map = Vec::with_capacity(bytes.len() + 1);
    let mut i = 0;
    let mut flag = false;
    while i < bytes.len() {
        let b = bytes[i];
        let (c, n) = if b < 0x80 {
            flag = false;
            let c = match b {
                b'\t' => '\t',
                0x00..=0x1F => char::from_u32(0x2400 + b as u32).unwrap(),
                0x7F => '\u{2421}',
                _ => b as char,
            };
            (c, 1)
        } else {
            let n = text::char_len_at(&bytes[i..]).max(1);
            match std::str::from_utf8(&bytes[i..i + n]).ok().and_then(|s| s.chars().next()) {
                // (line separators and invisible characters as their symbols, as on Windows)
                Some(c) => (text::display_char_in(c, &mut flag), n),
                None => ('\u{FFFD}', 1),
            }
        };
        let start = out.len();
        out.push(c);
        map.extend(std::iter::repeat_n(i as u32, out.len() - start));
        i += n;
    }
    map.push(bytes.len() as u32);
    (out, map)
}

/// Columns of a line's indentation (spaces and tabs at its start).
fn indent_cols(bytes: &[u8], tab: u32) -> u32 {
    let mut col = 0u32;
    for &b in bytes {
        match b {
            b' ' => col += 1,
            b'\t' => col = (col / tab.max(1) + 1) * tab.max(1),
            _ => break,
        }
    }
    col
}

impl View {
    pub fn new() -> View {
        View {
            sel: Sel::at(0),
            want_x: None,
            top: 0,
            top_row: 0,
            scroll_x: 0.0,
            max_w: 0.0,
            rows: Vec::new(),
            drag: None,
            drop_at: None,
            block: None,
            carets: Default::default(),
            cache: HashMap::new(),
            cache_bytes: 0,
            tick: 0,
            win: TextWindow::default(),
            hl: HlIndex::default(),
            bar: None,
            last_top: None,
            shape: 0,
            spans: Vec::new(),
            keys: HashMap::new(),
            keys_version: u64::MAX,
            bookmarks: Vec::new(),
            scope: None,
            composing: None,
            composed: None,
            bracket: None,
        }
    }

    /// Takes the document's changes (after edits, undo, a reload): coloring states after them are worked out again,
    /// and the bookmarks follow them.
    pub fn sync(&mut self, doc: &mut Document) -> Vec<crate::core::document::Change> {
        let changes = doc.take_changes();
        self.follow(doc, &changes, false);
        changes
    }

    /// `changes` (the document's, taken by `sync`) applied to this view. `other`: this is the view without the
    /// keyboard (View → Split): its selection and top follow them too, so what it shows doesn't move (an edit
    /// above it doesn't scroll it), and its other cursors go.
    pub fn follow(&mut self, doc: &Document, changes: &[crate::core::document::Change], other: bool) {
        // (the coloring index applies pending changes itself as it's asked; those it hasn't seen yet, here)
        let mut moved = false;
        for (k, c) in changes.iter().enumerate() {
            crate::edit::map_marks(&mut self.bookmarks, c);
            if let Some((a, b)) = self.scope {
                self.scope = Some((c.map(a), c.map(b)));
            }
            if other {
                self.sel = Sel::new(c.map(self.sel.anchor), c.map(self.sel.caret));
                self.top = c.map(self.top);
            }
            moved = true;
            if k >= self.hl.seen {
                self.hl.edited(c.at);
            }
        }
        if moved && !self.bookmarks.is_empty() {
            crate::edit::tidy_marks(&mut self.bookmarks, doc);
        }
        if moved {
            self.carets.follow(doc);
            if other {
                self.carets.clear();
                self.block = None;
                self.drag = None;
            }
        }
        self.hl.seen = 0;
        self.hl.len = doc.len();
        self.win.valid = false;
        let len = doc.len();
        self.sel.anchor = self.sel.anchor.min(len);
        self.sel.caret = self.sel.caret.min(len);
        self.top = self.top.min(len);
    }

    /// A second view of the same text, at the same place (View → Split).
    pub fn twin(&self) -> View {
        let mut v = View::new();
        v.sel = self.sel;
        v.top = self.top;
        v.top_row = self.top_row;
        v.scroll_x = self.scroll_x;
        v.max_w = self.max_w;
        // (the coloring's checkpoints too: a first paint far down a big file needn't lex it all again; the bookmarks
        // are the tab's, kept in its own view)
        v.hl = self.hl.clone();
        v
    }

    /// Forgets the laid out text (another font, theme or language).
    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.composed = None;
        self.keys.clear();
        self.cache_bytes = 0;
        self.hl.reset();
        self.rows.clear();
    }

    // ---- segments ----

    fn window(&mut self, doc: &Document, a: u64, b: u64) -> &[u8] {
        let w = &mut self.win;
        let len = doc.len();
        let b = b.min(len);
        let ok = w.valid && w.version == doc.version && w.len == len && a >= w.start && b <= w.start + w.data.len() as u64;
        if !ok {
            w.data.clear();
            doc.read_into(a, (b + WINDOW_EXTRA).min(len), &mut w.data);
            w.start = a;
            w.version = doc.version;
            w.len = len;
            w.valid = true;
        }
        &w.data[(a - w.start) as usize..(b - w.start) as usize]
    }

    /// The segment containing `off` (or ending at it).
    pub fn segment_at(&mut self, doc: &Document, off: u64) -> Seg {
        let len = doc.len();
        let off = off.min(len);
        let w0 = off.saturating_sub(2 * SEG);
        let w1 = (off + 2 * SEG + 4).min(len);
        let buf = self.window(doc, w0, w1);
        edit::segment_in(buf, w0, len, off)
    }

    /// The segment before `seg` (None at the start).
    pub fn prev_segment(&mut self, doc: &Document, seg: &Seg) -> Option<Seg> {
        (seg.start > 0).then(|| self.segment_at(doc, seg.start - 1))
    }

    fn is_last(seg: &Seg, len: u64) -> bool {
        seg.next_start() >= len && (seg.eol == 0 || seg.next_start() > len)
    }

    // ---- layouts ----

    /// The lexer's state at `pos` (closing tags as they're typed: `edit::tag_close`): as coloring has it, or a line's
    /// start in a document too big for that.
    pub fn state_at(&mut self, doc: &Document, lang: Lang, pos: u64) -> HlState {
        if lang == Lang::Plain || !doc.is_ready() || doc.len() > HL_EXACT_MAX {
            return HlState::START;
        }
        let line_start = pos == 0 || doc.line_start_of(pos) == pos;
        self.hl.state_at(doc, lang, pos, line_start)
    }

    fn hl_state(&mut self, cx: &Ctx, seg: &Seg) -> HlState {
        if cx.lang == Lang::Plain {
            return HlState::START;
        }
        if cx.doc.is_ready() && cx.doc.len() <= HL_EXACT_MAX {
            return self.hl.state_at(cx.doc, cx.lang, seg.start, seg.line_start);
        }
        // Too big to know: a line starts fresh; a piece of a long line from what's just before it.
        if seg.line_start {
            return HlState::START;
        }
        let a = seg.start.saturating_sub(4096);
        let prefix = cx.doc.read(a, seg.start);
        let from = memchr::memrchr(b'\n', &prefix).map_or(0, |p| p + 1);
        highlight::lex(cx.lang, &prefix[from..], HlState::START, None)
    }

    /// What the layouts depend on besides their text: the font, the width, word wrap, the theme's colors.
    fn shape_of(cx: &Ctx) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        cx.style.font_key.hash(&mut h);
        cx.style.tab_size.hash(&mut h);
        cx.style.wrap.hash(&mut h);
        if cx.style.wrap {
            (cx.width as i64).hash(&mut h);
        }
        cx.theme.syn_key.hash(&mut h);
        cx.theme.text.hash(&mut h);
        cx.theme.dark.hash(&mut h);
        h.finish()
    }

    pub fn layout_of(&mut self, cx: &Ctx, seg: &Seg) -> Rc<Lay> {
        let shape = Self::shape_of(cx);
        if shape != self.shape {
            self.cache.clear();
            self.keys.clear();
            self.cache_bytes = 0;
            self.shape = shape;
        }
        if self.keys_version != cx.doc.version {
            self.keys.clear();
            self.keys_version = cx.doc.version;
        }
        // (the caret's segment while an input method composes: with the composition in it, kept apart)
        if let Some(c) = self.composing.clone() {
            let caret = self.sel.caret;
            if seg.start <= caret && caret <= seg.end && self.segment_at(cx.doc, caret).start == seg.start {
                let st = self.hl_state(cx, seg);
                let bytes = cx.doc.read(seg.start, seg.end);
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (&bytes, st, seg.line_start, cx.lang, shape, caret, &c.text).hash(&mut h);
                let ckey = h.finish();
                if let Some((k, lay)) = &self.composed {
                    if *k == ckey {
                        return lay.clone();
                    }
                }
                let lay = Rc::new(self.build(cx, &bytes, st, seg.line_start, Some((caret - seg.start, &c.text)), None));
                self.composed = Some((ckey, lay.clone()));
                return lay;
            }
        }
        self.tick += 1;
        let cand = self.slice_of(cx, seg);
        if let Some(e) = self.keys.get(&(seg.start, seg.end, cand)).and_then(|k| self.cache.get_mut(k)) {
            e.used = self.tick;
            return e.lay.clone();
        }
        let st = self.hl_state(cx, seg);
        let bytes = cx.doc.read(seg.start, seg.end);
        // (in part only a row of printable ASCII; any other is the same layout wherever the view is scrolled to)
        let slice = cand.filter(|_| bytes.iter().all(|&b| (0x20..0x7F).contains(&b)));
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        st.hash(&mut h);
        seg.line_start.hash(&mut h);
        cx.lang.hash(&mut h);
        slice.hash(&mut h);
        let key = h.finish();
        if self.keys.len() >= CACHE_MAX * 4 {
            // (scrolled through a huge file without an edit: worked out again; the layouts themselves stay)
            self.keys.clear();
        }
        self.keys.insert((seg.start, seg.end, cand), key);
        if let Some(e) = self.cache.get_mut(&key) {
            e.used = self.tick;
            return e.lay.clone();
        }
        let lay = Rc::new(self.build(cx, &bytes, st, seg.line_start, None, slice));
        self.cache_bytes += lay.bytes;
        if self.cache.len() >= CACHE_MAX || self.cache_bytes > CACHE_BYTES {
            // the oldest half goes (never what's on screen: those were used since)
            let mut ages: Vec<u64> = self.cache.values().map(|e| e.used).collect();
            ages.sort_unstable();
            let cut = ages[ages.len() / 2];
            let on_screen: Vec<*const Lay> = self.rows.iter().map(|r| Rc::as_ptr(&r.lay)).collect();
            self.cache.retain(|_, e| e.used > cut || on_screen.contains(&Rc::as_ptr(&e.lay)));
            self.cache_bytes = self.cache.values().map(|e| e.lay.bytes).sum();
        }
        self.cache.insert(key, CacheEntry { lay: lay.clone(), used: self.tick });
        lay
    }

    /// The columns of segment `seg` to lay out (`Lay::cols`), if its bytes are printable ASCII: with word wrap off, in a
    /// font where they're all one width, a row of at least `SLICE_MIN` bytes; those in view and a margin, on a grid
    /// (`SLICE_BLOCK`).
    fn slice_of(&self, cx: &Ctx, seg: &Seg) -> Option<(i32, i32)> {
        let cw = cx.style.ascii_w?;
        let n = seg.end - seg.start;
        if cx.style.wrap || n < SLICE_MIN || n > i32::MAX as u64 {
            return None;
        }
        let (n, x) = (n as u32, self.scroll_x.max(0.0));
        let first = (x / cw) as u32;
        let last = ((x + cx.width.max(0.0)) / cw).ceil() as u32;
        let a = first.saturating_sub(SLICE_MARGIN) / SLICE_BLOCK * SLICE_BLOCK;
        let b = (last + SLICE_MARGIN).div_ceil(SLICE_BLOCK) * SLICE_BLOCK;
        // (scrolled past this row's end: its last block, none of which shows)
        let a = a.min(n.saturating_sub(SLICE_BLOCK));
        Some((a as i32, b.min(n) as i32))
    }

    /// `comp`: text an input method is composing, put in at that byte (`Lay::composing`). `slice`: the columns to lay
    /// out, if only some (`slice_of`).
    fn build(&mut self, cx: &Ctx, bytes: &[u8], st: HlState, line_start: bool, comp: Option<(u64, &str)>, slice: Option<(i32, i32)>) -> Lay {
        let (mut text, mut map) = display_text(bytes);
        let composing = comp.map(|(rel, s)| {
            let k = map.partition_point(|&m| (m as u64) < rel);
            text.insert_str(k, s);
            map.splice(k..k, std::iter::repeat_n(rel as u32, s.len()));
            k as i32
        });
        let layout = pango::Layout::new(cx.pango);
        layout.set_font_description(Some(&cx.style.font));
        let tab_px = (cx.style.tab_size.max(1) as f64 * cx.style.char_w).round() as i32;
        let mut tabs = pango::TabArray::new(1, true);
        tabs.set_tab(0, pango::TabAlign::Left, tab_px);
        layout.set_tabs(Some(&tabs));
        layout.set_single_paragraph_mode(true);
        if cx.style.wrap {
            layout.set_width((cx.width.max(cx.style.char_w * 4.0) * pango::SCALE as f64) as i32);
            layout.set_wrap(pango::WrapMode::WordChar);
            // wrapped rows hang under the line's indentation (unless it's most of the width, or a long line's piece)
            if line_start && bytes.len() < 4096 {
                let hang = indent_cols(bytes, cx.style.tab_size) as f64 * cx.style.char_w;
                if hang > 0.0 && hang < cx.width * HANG_MAX {
                    layout.set_indent(-(hang * pango::SCALE as f64) as i32);
                }
            }
        }
        // colors (drawn with the glyphs), and bold and italic (fonts: on the layout)
        let mut colors = Vec::new();
        let (mut kept, mut sized) = (None, false);
        if cx.lang != Lang::Plain && !cx.theme.hc {
            self.spans.clear();
            highlight::lex(cx.lang, bytes, st, Some(&mut self.spans));
            let attrs = pango::AttrList::new();
            let disp = |rel: u32| map.partition_point(|&m| m < rel) as u32;
            for &(s, e, tok) in &self.spans {
                let (a, b) = (disp(s), disp(e));
                if b <= a {
                    continue;
                }
                let color = tok_color(cx.theme, tok);
                match colors.last_mut() {
                    // (neighbours of one color as one range)
                    Some((_, end, c)) if *end == a && *c == color => *end = b,
                    _ => colors.push((a, b, color)),
                }
                if matches!(tok, Tok::Bold | Tok::Heading | Tok::Error) {
                    sized = true;
                    let mut w = pango::AttrInt::new_weight(pango::Weight::Bold);
                    w.set_start_index(a);
                    w.set_end_index(b);
                    attrs.insert(w);
                } else if tok == Tok::Italic {
                    sized = true;
                    let mut i = pango::AttrInt::new_style(pango::Style::Italic);
                    i.set_start_index(a);
                    i.set_end_index(b);
                    attrs.insert(i);
                }
            }
            kept = Some(attrs);
        }
        // In part (`Lay::cols`): not with bold or italic in the row, whose faces can be wider in some fonts.
        let slice = slice.filter(|_| comp.is_none() && text.len() == bytes.len() && !sized);
        match slice {
            Some((a, b)) => layout.set_text(&text[a as usize..b as usize]),
            None => {
                layout.set_text(&text);
                if let Some(l) = &kept {
                    layout.set_attributes(Some(l));
                }
            }
        }
        let mut line_y = Vec::with_capacity(layout.line_count().max(1) as usize);
        let mut it = layout.iter();
        loop {
            line_y.push(it.line_yrange().0);
            if !it.next_line() {
                break;
            }
        }
        let bytes_kept = text.len() * 6 + map.len() * 4 + colors.len() * 12 + 256;
        let cols = match (slice, cx.style.ascii_w) {
            (Some((a, _)), Some(cw)) => Some(Cols { cw, a, n: text.len() as i32 }),
            _ => None,
        };
        Lay { layout, map, line_y, colors, bytes: bytes_kept, composing, cols }
    }

    // ---- rows ----

    /// Works out the rows on screen from the top down.
    pub fn layout_rows(&mut self, cx: &Ctx) {
        let len = cx.doc.len();
        let n = cx.visible_rows() + 1;
        let mut rows = Vec::with_capacity(n);
        let mut seg = self.segment_at(cx.doc, self.top);
        if seg.start != self.top {
            self.top = seg.start;
            self.top_row = 0;
        }
        let mut row = self.top_row;
        let mut y = 0.0;
        'outer: loop {
            let lay = self.layout_of(cx, &seg);
            if row >= lay.lines() {
                row = lay.lines() - 1;
                self.top_row = self.top_row.min(row);
            }
            let line_no = if seg.line_start { cx.doc.line_of(seg.start).map(|l| l + 1) } else { None };
            for line in row..lay.lines() {
                rows.push(VisRow { seg, lay: lay.clone(), line, y, line_no: if line == 0 { line_no } else { None } });
                y += cx.style.row_h;
                if rows.len() >= n {
                    break 'outer;
                }
            }
            if Self::is_last(&seg, len) {
                break;
            }
            seg = self.segment_at(cx.doc, seg.next_start());
            row = 0;
        }
        if !cx.style.wrap {
            for r in &rows {
                let w = r.lay.width();
                if w > self.max_w {
                    self.max_w = w;
                }
            }
        }
        // (the scrollbar's thumb one size once the lines are counted)
        let bytes = rows.last().map(|r| r.seg.end + r.seg.eol as u64).unwrap_or(0).saturating_sub(self.top);
        self.rows = rows;
        self.bar = cx.doc.line_count().filter(|&n| n > 0 && !cx.style.thumb_by_text).map(|n| {
            let per_row = if cx.style.wrap { (cx.width / cx.style.char_w.max(1.0)).max(1.0) as u64 } else { SEG };
            (edit::thumb_share(cx.doc.len(), Some(n), cx.visible_rows(), per_row, bytes), self.last_top(cx))
        });
    }

    /// The top as far down as it goes, in bytes (`max_top`), kept while the text and the view's size are the same.
    fn last_top(&mut self, cx: &Ctx) -> u64 {
        let key = (cx.doc.version, cx.doc.len(), cx.width.to_bits(), cx.height.to_bits(), cx.style.wrap, cx.style.font_key);
        if let Some((k, v)) = self.last_top {
            if k == key {
                return v;
            }
        }
        let v = self.max_top(cx).0;
        self.last_top = Some((key, v));
        v
    }

    /// The row after (segment, row) (None at the end).
    fn next_row(&mut self, cx: &Ctx, seg: Seg, row: usize) -> Option<(Seg, usize)> {
        let lay = self.layout_of(cx, &seg);
        if row + 1 < lay.lines() {
            return Some((seg, row + 1));
        }
        if Self::is_last(&seg, cx.doc.len()) {
            return None;
        }
        Some((self.segment_at(cx.doc, seg.next_start()), 0))
    }

    /// The row before (segment, row) (None at the start).
    fn prev_row(&mut self, cx: &Ctx, seg: Seg, row: usize) -> Option<(Seg, usize)> {
        if row > 0 {
            return Some((seg, row - 1));
        }
        let prev = self.prev_segment(cx.doc, &seg)?;
        let lay = self.layout_of(cx, &prev);
        Some((prev, lay.lines() - 1))
    }

    /// The top as far down as it goes: the last page's first row.
    fn max_top(&mut self, cx: &Ctx) -> (u64, usize) {
        let len = cx.doc.len();
        let mut seg = self.segment_at(cx.doc, len);
        let lay = self.layout_of(cx, &seg);
        let mut row = lay.lines() - 1;
        for _ in 1..cx.visible_rows() {
            match self.prev_row(cx, seg, row) {
                Some((s, r)) => (seg, row) = (s, r),
                None => break,
            }
        }
        (seg.start, row)
    }

    fn clamp_top(&mut self, cx: &Ctx) {
        let (mt, mr) = self.max_top(cx);
        if (self.top, self.top_row) > (mt, mr) {
            (self.top, self.top_row) = (mt, mr);
        }
    }

    /// Scrolls by `n` rows (down when positive).
    pub fn scroll_rows(&mut self, cx: &Ctx, n: i64) {
        let mut seg = self.segment_at(cx.doc, self.top);
        let mut row = self.top_row;
        for _ in 0..n.unsigned_abs() {
            let next = if n > 0 { self.next_row(cx, seg, row) } else { self.prev_row(cx, seg, row) };
            match next {
                Some((s, r)) => (seg, row) = (s, r),
                None => break,
            }
        }
        self.top = seg.start;
        self.top_row = row;
        if n > 0 {
            self.clamp_top(cx);
        }
    }

    /// Puts the top at the segment holding `off` (the scrollbar was dragged there).
    pub fn scroll_to_offset(&mut self, cx: &Ctx, off: u64) {
        let seg = self.segment_at(cx.doc, off);
        self.top = seg.start;
        self.top_row = 0;
        self.clamp_top(cx);
    }

    /// Where the caret is: its segment, layout, line and x in the layout.
    pub fn caret_place(&mut self, cx: &Ctx, pos: u64) -> (Seg, Rc<Lay>, usize, f64) {
        let seg = self.segment_at(cx.doc, pos);
        let lay = self.layout_of(cx, &seg);
        let i = lay.disp(pos.saturating_sub(seg.start));
        let line = lay.line_of(i, false);
        let x = lay.x_of(i);
        (seg, lay, line, x)
    }

    /// The words worth spell checking in the rows on screen (`crate::spell::words_in`): where, and what.
    pub fn spell_words(&mut self, cx: &Ctx) -> Vec<(u64, u64, String)> {
        let mut segs: Vec<Seg> = self.rows.iter().map(|r| r.seg).collect();
        segs.dedup_by_key(|s| s.start);
        let mut spans = std::mem::take(&mut self.spans);
        let mut out = Vec::new();
        for seg in segs {
            let st = self.hl_state(cx, &seg);
            let bytes = cx.doc.read(seg.start, seg.end);
            for (a, b) in crate::spell::words_in(cx.lang, &bytes, st, &mut spans) {
                if let Ok(w) = std::str::from_utf8(&bytes[a..b]) {
                    out.push((seg.start + a as u64, seg.start + b as u64, w.to_string()));
                }
            }
        }
        self.spans = spans;
        out
    }

    /// The words worth spell checking in the segment at `pos` (`crate::spell::words_in`), and where the next segment
    /// starts: F7's search (`spell::next_wrong`), which goes past the rows on screen.
    pub fn words_at(&mut self, cx: &Ctx, pos: u64) -> (u64, Vec<(u64, u64, String)>) {
        let seg = self.segment_at(cx.doc, pos);
        let st = self.hl_state(cx, &seg);
        let bytes = cx.doc.read(seg.start, seg.end);
        let mut spans = std::mem::take(&mut self.spans);
        let mut out = Vec::new();
        for (a, b) in crate::spell::words_in(cx.lang, &bytes, st, &mut spans) {
            if let Ok(w) = std::str::from_utf8(&bytes[a..b]) {
                out.push((seg.start + a as u64, seg.start + b as u64, w.to_string()));
            }
        }
        self.spans = spans;
        (seg.next_start().max(pos + 1), out)
    }

    /// The text an input method composes at the caret (None: it's done).
    pub fn set_composing(&mut self, c: Option<edit::Composing>) {
        if self.composing != c {
            self.composing = c;
            self.composed = None;
        }
    }

    /// Where byte `b` of the composition is in the text area: (x, the row's y), if that row is shown.
    pub fn composing_point(&mut self, cx: &Ctx, b: usize) -> Option<(f64, f64)> {
        self.composing.as_ref()?;
        let seg = self.segment_at(cx.doc, self.sel.caret);
        let lay = self.layout_of(cx, &seg);
        let i = lay.composing? + b as i32;
        let line = lay.line_of(i, false);
        let r = self.rows.iter().find(|r| r.seg.start == seg.start && r.line == line)?;
        Some((lay.x_of(i) - self.scroll_x, r.y))
    }

    /// The caret's rectangle in the text area (None when it isn't on screen): for an input method, under the clause
    /// it's converting while it composes.
    pub fn caret_rect(&mut self, cx: &Ctx) -> Option<(f64, f64, f64, f64)> {
        if let Some(b) = self.composing.as_ref().map(|c| c.anchor()) {
            return self.composing_point(cx, b).map(|(x, y)| (x, y, 2.0, cx.style.row_h));
        }
        let pos = self.sel.caret;
        let (seg, _, line, x) = self.caret_place(cx, pos);
        let r = self.rows.iter().find(|r| r.seg.start == seg.start && r.line == line)?;
        Some((x - self.scroll_x, r.y, 2.0, cx.style.row_h))
    }

    /// The document offset at (x, y) of the text area.
    pub fn pos_at(&mut self, cx: &Ctx, x: f64, y: f64) -> u64 {
        if self.rows.is_empty() {
            self.layout_rows(cx);
        }
        let Some(last) = self.rows.last().cloned() else { return 0 };
        let row = if y < 0.0 {
            self.rows[0].clone()
        } else {
            let k = (y / cx.style.row_h) as usize;
            self.rows.get(k).cloned().unwrap_or(last)
        };
        let i = row.lay.index_at(row.line, x + self.scroll_x);
        row.seg.start + row.lay.rel(i).min(row.seg.end - row.seg.start)
    }

    /// Scrolls so the caret is on screen (`center`: in the middle, when it's far).
    pub fn reveal(&mut self, cx: &Ctx, center: bool) {
        let pos = self.sel.caret;
        let (seg, lay, line, x) = self.caret_place(cx, pos);
        let caret = (seg.start, line);
        let above = caret < (self.top, self.top_row);
        let visible = cx.visible_rows();
        // where the last full row is
        let mut bottom = (self.top, self.top_row);
        let mut s = self.segment_at(cx.doc, self.top);
        let mut r = self.top_row;
        let mut far = true;
        for _ in 1..visible {
            match self.next_row(cx, s, r) {
                Some((ns, nr)) => {
                    (s, r) = (ns, nr);
                    bottom = (s.start, r);
                }
                None => break,
            }
            if (s.start, r) == caret {
                far = false;
            }
        }
        if (self.top, self.top_row) == caret {
            far = false;
        }
        if above || caret > bottom {
            // back from the caret: one row (it goes at the top), a page minus one (at the bottom), or half
            let back = if center && far { visible / 2 } else if above { 0 } else { visible - 1 };
            let (mut s, mut r) = (seg, line);
            for _ in 0..back {
                match self.prev_row(cx, s, r) {
                    Some((ps, pr)) => (s, r) = (ps, pr),
                    None => break,
                }
            }
            self.top = s.start;
            self.top_row = r;
            self.clamp_top(cx);
        }
        // sideways (no word wrap)
        if !cx.style.wrap {
            let margin = cx.style.char_w * 4.0;
            if x < self.scroll_x + margin {
                self.scroll_x = (x - margin).max(0.0);
            } else if x > self.scroll_x + cx.width - margin {
                self.scroll_x = x - cx.width + margin;
            }
        } else {
            self.scroll_x = 0.0;
        }
        let _ = lay;
    }

    // ---- caret movement ----

    pub fn set_caret(&mut self, pos: u64, extend: bool) {
        if extend {
            self.sel.caret = pos;
        } else {
            self.sel = Sel::at(pos);
        }
    }

    /// Moves the caret `n` rows down (up when negative), keeping its x.
    pub fn move_rows(&mut self, cx: &Ctx, n: i64, extend: bool) {
        let (seg, lay, line, x) = self.caret_place(cx, self.sel.caret);
        let want = *self.want_x.get_or_insert(x);
        let (mut s, mut r) = (seg, line);
        let mut moved = 0;
        for _ in 0..n.unsigned_abs() {
            let next = if n > 0 { self.next_row(cx, s, r) } else { self.prev_row(cx, s, r) };
            match next {
                Some((ns, nr)) => {
                    (s, r) = (ns, nr);
                    moved += 1;
                }
                None => break,
            }
        }
        let pos = if moved == 0 {
            // at the first or last row: to the start or the end
            if n < 0 { 0 } else { cx.doc.len() }
        } else {
            let l = self.layout_of(cx, &s);
            let i = l.index_at(r, want);
            s.start + l.rel(i).min(s.end - s.start)
        };
        let _ = lay;
        self.set_caret(pos, extend);
    }

    /// Page Up / Page Down: the caret and the view move by a page.
    pub fn page(&mut self, cx: &Ctx, down: bool, extend: bool) {
        let n = cx.visible_rows().saturating_sub(1).max(1) as i64;
        self.scroll_rows(cx, if down { n } else { -n });
        self.move_rows(cx, if down { n } else { -n }, extend);
    }

    /// Home: to the first character that isn't a space, then to the start of the line (of the row, with wrap).
    pub fn home(&mut self, cx: &Ctx, extend: bool) {
        let pos = self.sel.caret;
        let (seg, lay, line, _) = self.caret_place(cx, pos);
        let row_start = seg.start + lay.rel(lay.line_range(line).0);
        let line_start = cx.doc.line_start_of(pos);
        let head = cx.doc.read(line_start, (line_start + 4096).min(cx.doc.len()));
        let ws = head.iter().take_while(|&&b| b == b' ' || b == b'\t').count() as u64;
        let text_start = line_start + ws;
        let target = if row_start > line_start && pos != row_start {
            row_start
        } else if pos != text_start && text_start < cx.doc.line_end_of(pos).max(line_start) + 1 {
            text_start
        } else {
            line_start
        };
        self.set_caret(target, extend);
    }

    /// End: to the end of the row (with wrap), then of the line.
    pub fn end(&mut self, cx: &Ctx, extend: bool) {
        let pos = self.sel.caret;
        let (seg, lay, line, _) = self.caret_place(cx, pos);
        let (_, b) = lay.line_range(line);
        let mut row_end = seg.start + lay.rel(b);
        // (a wrapped row ends at a space, which belongs to it: stop before it)
        if line + 1 < lay.lines() && row_end > seg.start {
            row_end -= 1;
        }
        let line_end = cx.doc.line_end_of(pos);
        let target = if row_end < line_end && pos != row_end { row_end } else { line_end };
        self.set_caret(target, extend);
    }

    // ---- painting ----

    /// Draws the rows: the current line, the selection, find matches, the text, the caret. `ox`: where the text
    /// starts (after the gutter).
    #[allow(clippy::too_many_arguments)]
    /// `wrong`: words spelled wrong, underlined with a wavy line.
    #[allow(clippy::too_many_arguments)]
    /// The bracket next to the caret and the one it pairs with (`edit::matching_bracket`), worked out once per caret
    /// place and text.
    fn brackets_at(&mut self, doc: &Document, caret: u64) -> Option<(u64, u64)> {
        let key = (doc.version, caret);
        if let Some((k, v)) = self.bracket {
            if k == key {
                return v;
            }
        }
        let v = edit::matching_bracket(doc, caret);
        self.bracket = Some((key, v));
        v
    }

    /// Faint dots for spaces, arrows for tabs, a mark for spaces that only look like spaces (non-breaking and the
    /// like: `text::is_odd_space`), and after each line a mark for its line break (↵ CRLF, ↓ LF), on the rows on
    /// screen; of a long row without word wrap, only the part in view.
    fn paint_whitespace(&self, cx: &Ctx, cr: &cairo::Context, rows: &[VisRow], x0: f64) {
        let row_h = cx.style.row_h;
        let dot = (cx.style.char_w * 0.16).clamp(1.5, 3.0);
        let pad = cx.style.char_w * 2.0;
        let (vx0, vx1) = (self.scroll_x - pad, self.scroll_x + cx.width + pad);
        set_color(cr, cx.theme.whitespace);
        cr.set_line_width(1.0);
        let mark = |s: &str| {
            let l = pango::Layout::new(cx.pango);
            l.set_font_description(Some(&cx.style.font));
            l.set_text(s);
            l
        };
        let (crlf, lf) = (mark("\u{21B5}"), mark("\u{2193}"));
        for r in rows {
            let lay = &r.lay;
            let (la, lb) = lay.line_range(r.line);
            let (a, b) = if cx.style.wrap { (la, lb) } else { (lay.index_at(r.line, vx0).max(la), lay.index_at(r.line, vx1).min(lb)) };
            let text = lay.layout.text();
            let s = text.as_bytes();
            // (the layout's text starts at display index `base`: `Lay::cols`)
            let base = lay.base() as usize;
            let mid = r.y + row_h / 2.0;
            let mut i = (a.max(0) as usize).max(base);
            while i < (b as usize).min(base + s.len()) {
                let (c, n) = text::decode_char(&s[i - base..]);
                if c == ' ' || c == '\t' || text::is_odd_space(c) {
                    let x = lay.x_of(i as i32);
                    let w = lay.x_of((i + n) as i32) - x;
                    let x = x0 + x;
                    if c == ' ' {
                        cr.arc(x + w / 2.0, mid, dot / 2.0, 0.0, std::f64::consts::TAU);
                        let _ = cr.fill();
                    } else if c == '\t' && w > 4.0 {
                        let (a, b) = (x + 2.0, x + w - 2.0);
                        let head = (row_h * 0.18).min((b - a) / 2.0);
                        cr.move_to(a, mid);
                        cr.line_to(b, mid);
                        cr.move_to(b - head, mid - head);
                        cr.line_to(b, mid);
                        cr.line_to(b - head, mid + head);
                        let _ = cr.stroke();
                    } else if w > 3.0 {
                        let (a, b) = (x + w * 0.2, x + w * 0.8);
                        let (y, up) = (mid + row_h * 0.16, row_h * 0.12);
                        cr.move_to(a, y - up);
                        cr.line_to(a, y);
                        cr.line_to(b, y);
                        cr.line_to(b, y - up);
                        let _ = cr.stroke();
                    }
                }
                i += n.max(1);
            }
            // after the line: its line break
            if r.line + 1 == lay.lines() && r.seg.line_end && r.seg.eol > 0 {
                let x = lay.x_of(lb);
                if x >= vx0 && x <= vx1 {
                    cr.move_to(x0 + x + 1.0, r.y + 1.0);
                    pangocairo::functions::show_layout(cr, if r.seg.eol == 2 { &crlf } else { &lf });
                }
            }
        }
    }

    pub fn paint(&mut self, cx: &Ctx, cr: &cairo::Context, ox: f64, focused: bool, caret_on: bool, matches: &[(u64, u64)], marks: &[(u64, u64, u32)], wrong: &[(u64, u64)], overtype: bool) {
        self.layout_rows(cx);
        let t = cx.theme;
        let row_h = cx.style.row_h;
        let caret = self.sel.caret;
        let (sa, sb) = (self.sel.start(), self.sel.end());
        cr.save().ok();
        cr.rectangle(ox, 0.0, cx.width, cx.height);
        cr.clip();
        let rows = std::mem::take(&mut self.rows);
        let x0 = ox - self.scroll_x;
        // the line the caret is on
        if self.sel.is_empty() {
            for r in rows.iter() {
                let (a, b) = (r.seg.start, r.seg.end + r.seg.eol as u64);
                if caret >= a && (caret < b || (caret == b && r.seg.eol == 0)) {
                    set_color(cr, t.current_line);
                    cr.rectangle(ox, r.y, cx.width, row_h);
                    let _ = cr.fill();
                }
            }
        }
        let fill = |cr: &cairo::Context, r: &VisRow, a: u64, b: u64, color: u32, eol: bool| {
            let (la, lb) = r.lay.line_range(r.line);
            let sa = r.seg.start + r.lay.rel(la);
            let sb = r.seg.start + r.lay.rel(lb);
            let (a, b) = (a.max(sa), b.min(sb));
            if b < a || (b == a && !eol) {
                return;
            }
            let (ia, ib) = (r.lay.disp(a - r.seg.start), r.lay.disp(b - r.seg.start));
            set_color(cr, color);
            for (xa, xb) in r.lay.x_ranges(r.line, ia, ib) {
                cr.rectangle(x0 + xa, r.y, (xb - xa).max(1.0), row_h);
            }
            if eol {
                // the line break, selected: a little more than a space
                let x = r.lay.x_of(ib);
                cr.rectangle(x0 + x, r.y, cx.style.char_w * 0.6, row_h);
            }
            let _ = cr.fill();
        };
        if let Some((a, b)) = self.scope {
            for r in rows.iter() {
                fill(cr, r, a, b, t.hover, false);
            }
        }
        // the highlighted searches, then this one's matches
        for (a, b, color) in marks {
            for r in rows.iter() {
                fill(cr, r, *a, *b, *color, false);
            }
        }
        for (a, b) in matches {
            for r in rows.iter() {
                fill(cr, r, *a, *b, t.match_bg, false);
            }
        }
        // a column selection: each line's part
        if let Some(b) = self.block.filter(|b| b.cols().0 < b.cols().1) {
            let ((first, last), (l, r)) = (b.lines(), b.cols());
            let c = if focused { t.selection } else { t.selection_inactive };
            for row in rows.iter() {
                let (la, _) = row.lay.line_range(row.line);
                let Some(line) = cx.doc.line_of(row.seg.start + row.lay.rel(la)) else { continue };
                if (first..=last).contains(&line) {
                    let (a, e) = (edit::pos_at_col(cx.doc, line, l, cx.style.tab_size), edit::pos_at_col(cx.doc, line, r, cx.style.tab_size));
                    fill(cr, row, a, e, c, false);
                }
            }
        }
        if sb > sa {
            let color = if focused { t.selection } else { t.selection_inactive };
            for r in rows.iter() {
                let last_row = r.line + 1 == r.lay.lines();
                let line_end = r.seg.end;
                let eol = last_row && r.seg.eol > 0 && sa <= line_end && sb > line_end;
                fill(cr, r, sa, sb, color, eol);
            }
        }
        // multiple cursors: the others' selections, those on screen
        let (top, bottom) = (rows.first().map_or(0, |r| r.seg.start), rows.last().map_or(0, |r| r.seg.end));
        let more: Vec<Sel> = self.carets.more.iter().copied().filter(|s| s.end() >= top && s.start() <= bottom).collect();
        for s in more.iter().filter(|s| !s.is_empty()) {
            let color = if focused { t.selection } else { t.selection_inactive };
            for r in rows.iter() {
                fill(cr, r, s.start(), s.end(), color, false);
            }
        }
        // the bracket next to the caret and the one it pairs with
        if self.sel.is_empty() {
            if let Some((a, b)) = self.brackets_at(cx.doc, caret) {
                for p in [a, b] {
                    for r in rows.iter() {
                        let (la, lb) = r.lay.line_range(r.line);
                        let (sa, sb) = (r.seg.start + r.lay.rel(la), r.seg.start + r.lay.rel(lb));
                        if p < sa || p >= sb {
                            continue;
                        }
                        let x = r.lay.x_of(r.lay.disp(p - r.seg.start));
                        let w = (r.lay.x_of(r.lay.disp(p + 1 - r.seg.start)) - x).max(2.0);
                        let (x, y) = (x0 + x + 0.5, r.y + 0.5);
                        set_color(cr, t.bracket_bg);
                        cr.rectangle(x, y, w - 1.0, row_h - 1.0);
                        let _ = cr.fill_preserve();
                        set_color(cr, t.bracket_border);
                        cr.set_line_width(1.0);
                        let _ = cr.stroke();
                    }
                }
            }
        }
        // the text
        set_color(cr, t.text);
        for r in rows.iter() {
            let Some(line) = r.lay.layout.line_readonly(r.line as i32) else { continue };
            // (the line's own x in the layout: an indent, a wrapped row hanging under the indentation)
            let lx = r.lay.row_x(r.line);
            draw_row(cr, &r.lay, &line, x0 + lx, r.y + cx.style.baseline, ox, ox + cx.width, t.text);
        }
        // high contrast: the selected text drawn again over the selection in the highlight's own text color (black
        // on its blue was 3.3:1), as on Windows
        if t.hc && focused && sb > sa {
            for r in rows.iter() {
                let (la, lb) = r.lay.line_range(r.line);
                let (ra, rb) = (r.seg.start + r.lay.rel(la), r.seg.start + r.lay.rel(lb));
                let (a, b) = (sa.max(ra), sb.min(rb));
                if b <= a {
                    continue;
                }
                let Some(line) = r.lay.layout.line_readonly(r.line as i32) else { continue };
                let (ia, ib) = (r.lay.disp(a - r.seg.start), r.lay.disp(b - r.seg.start));
                let _ = cr.save();
                for (xa, xb) in r.lay.x_ranges(r.line, ia, ib) {
                    cr.rectangle(x0 + xa, r.y, (xb - xa).max(1.0), row_h);
                }
                cr.clip();
                set_color(cr, t.selection_text);
                let lx = r.lay.row_x(r.line);
                draw_row(cr, &r.lay, &line, x0 + lx, r.y + cx.style.baseline, ox, ox + cx.width, t.selection_text);
                let _ = cr.restore();
            }
        }
        if cx.style.show_whitespace {
            self.paint_whitespace(cx, cr, &rows, x0);
        }
        // a column selection's carets (one on each line when it has no width)
        if let Some(b) = self.block.filter(|b| focused && b.cols().0 == b.cols().1) {
            let ((first, last), (l, _)) = (b.lines(), b.cols());
            for row in rows.iter() {
                let (la, _) = row.lay.line_range(row.line);
                let Some(line) = cx.doc.line_of(row.seg.start + row.lay.rel(la)) else { continue };
                if line < first || line > last {
                    continue;
                }
                let a = edit::pos_at_col(cx.doc, line, l, cx.style.tab_size);
                {
                    let (ra, rb) = row.lay.line_range(row.line);
                    let (sa, sb) = (row.seg.start + row.lay.rel(ra), row.seg.start + row.lay.rel(rb));
                    if a >= sa && (a < sb || (a == sb && row.line + 1 == row.lay.lines())) {
                        let x = row.lay.x_of(row.lay.disp(a - row.seg.start));
                        set_color(cr, t.caret);
                        cr.rectangle((x0 + x).round(), row.y, 1.0, row_h);
                        let _ = cr.fill();
                    }
                }
            }
        }
        // multiple cursors: the others' carets
        if focused && caret_on {
            for s in &more {
                let a = s.caret;
                for row in rows.iter() {
                    let (ra, rb) = row.lay.line_range(row.line);
                    let (sa, sb) = (row.seg.start + row.lay.rel(ra), row.seg.start + row.lay.rel(rb));
                    if a >= sa && (a < sb || (a == sb && row.line + 1 == row.lay.lines())) {
                        let x = row.lay.x_of(row.lay.disp(a - row.seg.start));
                        set_color(cr, t.caret);
                        cr.rectangle((x0 + x).round(), row.y, 2.0, row_h);
                        let _ = cr.fill();
                        break;
                    }
                }
            }
        }
        // where dragged text would go: a caret in the accent color
        if let Some(p) = self.drop_at {
            for r in rows.iter() {
                let (la, lb) = r.lay.line_range(r.line);
                let (a, b) = (r.seg.start + r.lay.rel(la), r.seg.start + r.lay.rel(lb));
                if p >= a && (p < b || (p == b && r.line + 1 == r.lay.lines())) {
                    let x = r.lay.x_of(r.lay.disp(p - r.seg.start));
                    set_color(cr, t.accent);
                    cr.rectangle((x0 + x).round() - 1.0, r.y, 2.0, row_h);
                    let _ = cr.fill();
                    break;
                }
            }
        }
        // words spelled wrong: a wavy line under each
        if !wrong.is_empty() {
            set_color(cr, t.error);
            cr.set_line_width(1.0);
            for r in rows.iter() {
                let (la, lb) = r.lay.line_range(r.line);
                let (sa, sb) = (r.seg.start + r.lay.rel(la), r.seg.start + r.lay.rel(lb));
                for &(a, b) in wrong.iter().filter(|&&(a, b)| b > sa && a < sb) {
                    let (ia, ib) = (r.lay.disp(a.max(sa) - r.seg.start), r.lay.disp(b.min(sb) - r.seg.start));
                    for (xa, xb) in r.lay.x_ranges(r.line, ia, ib) {
                        let (xa, xb) = (x0 + xa, x0 + xb);
                        let y = r.y + row_h - 1.0;
                        let (mut x, mut up) = (xa, true);
                        cr.move_to(x, y);
                        while x < xb - 0.5 {
                            x = (x + 2.0).min(xb);
                            cr.line_to(x, if up { y - 1.5 } else { y });
                            up = !up;
                        }
                    }
                }
            }
            let _ = cr.stroke();
        }
        // text an input method is composing: its clauses underlined, the one being converted thicker; the caret at
        // its cursor
        if let Some(c) = self.composing.clone() {
            set_color(cr, t.text);
            for r in rows.iter() {
                let (Some(k), Some(line)) = (r.lay.composing, r.lay.layout.line_readonly(r.line as i32)) else { continue };
                let (la, lb) = r.lay.line_range(r.line);
                for &(a, b, target) in &c.clauses {
                    let (s, e) = ((k + a as i32).max(la), (k + b as i32).min(lb));
                    if s >= e {
                        continue;
                    }
                    let h = if target { (row_h * 0.08).round().max(2.0) } else { 1.0 };
                    for p in line.x_ranges(s, e).chunks(2) {
                        let (xa, xb) = (p[0] as f64 / pango::SCALE as f64, p[1] as f64 / pango::SCALE as f64);
                        cr.rectangle(x0 + xa + 1.0, r.y + row_h - h - 1.0, (xb - xa - 2.0).max(1.0), h);
                    }
                }
                let _ = cr.fill();
                let i = k + c.cursor as i32;
                if focused && caret_on && r.lay.line_of(i, false) == r.line {
                    set_color(cr, t.caret);
                    cr.rectangle((x0 + r.lay.x_of(i)).round(), r.y, 2.0, row_h);
                    let _ = cr.fill();
                    set_color(cr, t.text);
                }
            }
        }
        // the caret
        if focused && caret_on && self.composing.is_none() {
            for r in rows.iter() {
                let (la, lb) = r.lay.line_range(r.line);
                let (a, b) = (r.seg.start + r.lay.rel(la), r.seg.start + r.lay.rel(lb));
                let last = r.line + 1 == r.lay.lines();
                if caret >= a && (caret < b || (caret == b && last)) {
                    let i = r.lay.disp(caret - r.seg.start);
                    let x = r.lay.x_of(i);
                    set_color(cr, t.caret);
                    if overtype {
                        // a bar under the character typing replaces (as wide as a character at a line's end)
                        let next = r.lay.next_index(i);
                        let w = if next > i { r.lay.x_of(next) - x } else { cx.style.char_w };
                        let h = (row_h * 0.14).max(2.0);
                        cr.rectangle(x0 + x, r.y + row_h - h, w.max(2.0), h);
                    } else {
                        cr.rectangle((x0 + x).round(), r.y, 2.0, row_h);
                    }
                    let _ = cr.fill();
                    break;
                }
            }
        }
        cr.restore().ok();
        self.rows = rows;
    }
}

const GLYPH_EMPTY: u32 = 0x0FFF_FFFF;
const GLYPH_UNKNOWN: u32 = 0x1000_0000;

/// Draws the glyphs of `line` (from x `x`, on baseline `y`) that are between `a` and `b`, each in the color of its
/// byte (`text`: the text's own color). Runs without a font of cairo's (glyphs no font has, which Pango draws as
/// boxes) are drawn by Pango, in their first byte's color.
#[allow(clippy::too_many_arguments)]
fn draw_row(cr: &cairo::Context, lay: &Lay, line: &pango::LayoutLine, x: f64, y: f64, a: f64, b: f64, text: u32) {
    use pangocairo::prelude::PangoCairoFontExt;
    let scale = pango::SCALE as f64;
    let mut rx = x;
    let mut batch: Vec<cairo::Glyph> = Vec::new();
    let flush = |batch: &mut Vec<cairo::Glyph>, color: Option<u32>| {
        if let (Some(c), false) = (color, batch.is_empty()) {
            set_color(cr, c);
            let _ = cr.show_glyphs(batch);
        }
        batch.clear();
    };
    for mut run in line.runs() {
        let gs = run.glyph_string();
        let w = gs.width() as f64 / scale;
        if rx + w < a {
            rx += w;
            continue;
        }
        if rx > b {
            break;
        }
        let item = run.item();
        let offset = item.offset() as u32;
        let infos = gs.glyph_info();
        let clusters = gs.log_clusters();
        let sf = item.analysis().font().dynamic_cast::<pangocairo::Font>().ok().and_then(|f| f.scaled_font());
        let unknown = infos.iter().any(|g| g.glyph() & GLYPH_UNKNOWN != 0);
        match sf {
            Some(sf) if !unknown => {
                cr.set_scaled_font(&sf);
                let mut gx = rx;
                let mut color = None;
                for (k, g) in infos.iter().enumerate() {
                    let geo = g.geometry();
                    let gw = geo.width() as f64 / scale;
                    if gx + gw >= a && g.glyph() != GLYPH_EMPTY {
                        let c = lay.color_at(lay.base() + offset + clusters.get(k).copied().unwrap_or(0) as u32).unwrap_or(text);
                        if Some(c) != color {
                            flush(&mut batch, color);
                            color = Some(c);
                        }
                        let gy = y + geo.y_offset() as f64 / scale;
                        batch.push(cairo::Glyph::new(g.glyph() as _, gx + geo.x_offset() as f64 / scale, gy));
                    }
                    gx += gw;
                    if gx > b {
                        break;
                    }
                }
                flush(&mut batch, color);
            }
            _ => {
                set_color(cr, lay.color_at(lay.base() + offset).unwrap_or(text));
                cr.move_to(rx, y);
                let t = lay.layout.text();
                pangocairo::functions::show_glyph_item(cr, t.as_str(), &mut run);
            }
        }
        rx += w;
    }
}

/// How far into its line a layout line's first character is drawn (its x in the layout is what `index_to_pos`
/// gives; the line itself is drawn from its start).
fn line_x_from_start(lay: &Lay, line: usize) -> f64 {
    let Some(l) = lay.layout.line_readonly(line as i32) else { return 0.0 };
    // x of the line's first index within the line
    l.index_to_x(l.start_index(), false) as f64 / pango::SCALE as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_show_as_symbols_and_bad_bytes_as_replacements() {
        let (text, map) = display_text(b"a\tb\x01c\xFFd\xC3\xA9");
        assert_eq!(text, "a\tb\u{2401}c\u{FFFD}d\u{E9}");
        // every display byte knows its byte, and one more for the end
        assert_eq!(map.len(), text.len() + 1);
        assert_eq!(*map.last().unwrap(), 9);
        let i = text.find('d').unwrap();
        assert_eq!(map[i], 6);
    }

    #[test]
    fn preedit_attributes_become_clauses() {
        // an underline over all of it, a background on the clause being converted
        let attrs = pango::AttrList::new();
        let mut u = pango::AttrInt::new_underline(pango::Underline::Single);
        u.set_start_index(0);
        u.set_end_index(12);
        attrs.insert(u);
        let mut b = pango::AttrColor::new_background(0, 0, 0);
        b.set_start_index(6);
        b.set_end_index(12);
        attrs.insert(b);
        let c = composing_of("にほんご", &attrs, 2);
        assert_eq!((c.clauses, c.cursor), (vec![(0, 6, false), (6, 12, true)], 6));
        // no attributes: one clause; a cursor past the end is at the end
        let c = composing_of("ab", &pango::AttrList::new(), 9);
        assert_eq!((c.clauses, c.cursor), (vec![(0, 2, false)], 2));
    }

    #[test]
    fn a_long_row_of_ascii_without_wrap_is_laid_out_around_the_view() {
        use pango::prelude::FontMapExt;
        let pango = pangocairo::FontMap::new().create_context();
        let style = Style::new(&pango, "Monospace", 11.0, 4, false, true);
        // (the font the tests run with, DejaVu Sans Mono: all of ASCII one width)
        let cw = style.ascii_w.expect("a monospaced font");
        let theme = Theme::light(0xFF0078D4);
        let text = br#"{"id":12,"name":"item 12","tags":["a","bb"],"price":42.5,"ok":true},"#.repeat(60);
        let doc = Document::from_text(&text);
        let cx = Ctx { doc: &doc, lang: Lang::Json, style: &style, theme: &theme, pango: &pango, width: 300.0, height: 400.0 };
        let mut v = View::new();
        let seg = v.segment_at(&doc, 0);
        let lay = v.layout_of(&cx, &seg);
        let c = lay.cols.expect("laid out in part");
        assert_eq!((c.a, c.n), (0, text.len() as i32));
        // where a whole layout has every place, and back
        let whole = v.build(&cx, &text, HlState::START, true, None, None);
        assert!(whole.cols.is_none());
        for i in [0, 1, 17, 150, 255, 256, 2000] {
            assert!((lay.x_of(i) - whole.x_of(i)).abs() < 0.01, "{i}");
            assert_eq!(lay.index_at(0, lay.x_of(i) + cw * 0.3), whole.index_at(0, whole.x_of(i) + cw * 0.3), "{i}");
        }
        assert!((lay.width() - whole.width()).abs() <= 1.0);
        assert_eq!(lay.x_ranges(0, 10, 20), vec![(10.0 * cw, 20.0 * cw)]);
        // scrolled far right: the columns there
        v.scroll_x = 2000.0 * cw;
        let c = v.layout_of(&cx, &seg).cols.unwrap();
        assert!(c.a <= 2000 && c.a >= 1700, "{c:?}");
        // not with another character in the row, nor with word wrap
        let mut other = br#"{"note":"ring twice ok"},"#.repeat(60);
        other.extend("✓".as_bytes());
        let doc = Document::from_text(&other);
        let cx = Ctx { doc: &doc, ..cx };
        let mut v = View::new();
        let seg = v.segment_at(&doc, 0);
        assert!(v.layout_of(&cx, &seg).cols.is_none());
        let wrapped = Style::new(&pango, "Monospace", 11.0, 4, true, true);
        let doc = Document::from_text(&text);
        let cx = Ctx { doc: &doc, style: &wrapped, ..cx };
        let mut v = View::new();
        let seg = v.segment_at(&doc, 0);
        assert!(v.layout_of(&cx, &seg).cols.is_none());
    }

    #[test]
    fn indentation_columns_count_tabs_to_their_stops() {
        assert_eq!(indent_cols(b"    x", 4), 4);
        assert_eq!(indent_cols(b"\t  x", 4), 6);
        assert_eq!(indent_cols(b"  \tx", 4), 4);
        assert_eq!(indent_cols(b"x", 4), 0);
    }
}
