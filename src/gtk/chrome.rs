//! The tab strip and the status bar, drawn like Slate's on Windows (cairo and Pango), with what's where for
//! clicks and hovering.

use gtk4::cairo;
use gtk4::pango;

use super::app::App;
use super::view::set_color;

pub const TAB_H: f64 = 36.0;
pub const STATUS_H: f64 = 26.0;
const TAB_MIN_W: f64 = 96.0;
const TAB_MAX_W: f64 = 240.0;
const PLUS_W: f64 = 36.0;
const CLOSE_W: f64 = 22.0;

/// What's under the pointer in the tab strip. The buttons are a tab bar's (`TabStrip::side`: 1 over the second view
/// with a tab bar for each view).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TabPart {
    Tab(usize),
    Close(usize),
    Plus(usize),
    /// The arrows to scroll tabs that don't fit, and the list of them all.
    Left(usize),
    Right(usize),
    List(usize),
}

/// Where a tab bar's tabs are drawn in its widget: (tab, x, width), the "+" button's x, and whether there are more
/// than fit; the bar from `x0`, `width` wide. One widget can have two (views side by side: `Split::bars`).
#[derive(Default, Clone)]
pub struct TabStrip {
    pub tabs: Vec<(usize, f64, f64)>,
    pub plus: f64,
    pub arrows: bool,
    pub width: f64,
    pub x0: f64,
    /// The tab bar it is (0 without a tab bar for each view).
    pub side: usize,
}

/// A tab being dragged (`Ui::tab_drag_update`), for drawing: which, once it has moved, and where it goes, let go.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Dragged {
    pub tab: Option<usize>,
    pub drop: Option<crate::split::TabDrop>,
    /// Two panes are open (without them, a tab dragged over the text opens them: no mark in the bar).
    pub bars: bool,
}

impl Dragged {
    /// Where the mark goes in `strip`: its x, between the tabs it goes between. None: another bar.
    pub fn mark(&self, strip: &TabStrip) -> Option<f64> {
        let d = self.drop.filter(|d| self.bars && d.to == strip.side)?;
        let tab = d.at.and_then(|i| strip.tabs.iter().find(|t| t.0 == i));
        let x = tab.map(|t| t.1).or_else(|| strip.tabs.last().map(|t| t.1 + t.2))?;
        Some((x - 1.5).max(strip.x0 + 1.0))
    }
}

/// Settings → Interface text size (issue #8): Slate's own tab strip and status bar this many times their size. (The
/// desktop's text scaling reaches their text already, through Pango, as it does GTK's own parts.)
pub fn ui_k(s: &crate::settings::Settings) -> f64 {
    if s.ui_size >= 100 { s.ui_size.min(200) as f64 / 100.0 } else { 1.0 }
}

/// A font of `points` at the interface size.
fn ui_font(points: f64, app: &App) -> pango::FontDescription {
    let mut font = pango::FontDescription::from_string("Sans");
    font.set_size((points * ui_k(&app.settings) * pango::SCALE as f64) as i32);
    font
}

/// What the tab strip shows, as a hash (`extra`: its size, the first tab shown, what's under the pointer, the
/// context's serial): drawn again only when it changes (`Ui::queue_all`), not on every key.
pub fn strip_key(app: &App, extra: impl std::hash::Hash) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    extra.hash(&mut h);
    let split = app.split.map(|s| (s.other, s.bars, s.second, s.dir == crate::split::Dir::Down));
    (app.active, app.tabs.len(), split, ui_k(&app.settings).to_bits()).hash(&mut h);
    let t = &app.theme;
    (t.dark, t.hc, t.frame, t.surface, t.text, t.text_dim, t.hover, t.border, t.accent).hash(&mut h);
    for tab in &app.tabs {
        (tab.id, tab.title(), tab.doc.is_dirty(), tab.filter.is_some(), tab.read_only, tab.side).hash(&mut h);
    }
    // (which tabs are split, waiting for theirs to be shown)
    for a in &app.split_asides {
        (a.twin(), a.split.dir == crate::split::Dir::Down).hash(&mut h);
    }
    h.finish()
}

/// The least width tab bar `side` works in, with a tab bar for each view side by side: a tab, the "+", and the arrows and
/// the list (more than one tab).
pub fn bar_needs(app: &App, side: usize) -> f64 {
    let arrows = if app.bar_tabs(side).len() > 1 { 3.0 * 28.0 } else { 0.0 };
    TAB_MIN_W * ui_k(&app.settings) + PLUS_W + 8.0 + arrows
}

/// How tab bar `side`'s tabs (all of them without a tab bar for each view) are laid out from `x0`, `width` wide,
/// starting at its tab `first` (when they don't all fit; counted in the bar).
pub fn tab_strip(app: &App, x0: f64, width: f64, first: &mut usize, side: usize) -> TabStrip {
    let k = ui_k(&app.settings);
    let (min_w, max_w) = (TAB_MIN_W * k, TAB_MAX_W * k);
    let bar = app.bar_tabs(side);
    let n = bar.len().max(1);
    let arrows_w = 3.0 * 28.0;
    let avail = (width - PLUS_W - 8.0).max(min_w);
    let w = (avail / n as f64).clamp(min_w, max_w);
    let mut strip = TabStrip { width, x0, side, ..Default::default() };
    // (whether they all fit, not by dividing back: avail / (avail / 7) can come out as 6.999…, and then as many tabs
    // as fit with the arrows could be more than there are)
    if n as f64 * min_w <= avail {
        *first = 0;
        for (k, i) in bar.clone().enumerate() {
            strip.tabs.push((i, x0 + k as f64 * w, w));
        }
        strip.plus = x0 + bar.len() as f64 * w;
        return strip;
    }
    // more than fit: arrows at the right, and the tab its view shows always among those shown
    let fit = (((avail - arrows_w) / min_w).floor() as usize).clamp(1, n);
    let w = ((avail - arrows_w) / fit as f64).min(max_w);
    let shown = app.bar_shown(side).map_or(0, |i| i.saturating_sub(bar.start));
    if shown < *first {
        *first = shown;
    } else if shown >= *first + fit {
        *first = shown + 1 - fit;
    }
    *first = (*first).min(n - fit);
    for (k, i) in (bar.start + *first..bar.start + *first + fit).enumerate() {
        strip.tabs.push((i, x0 + k as f64 * w, w));
    }
    strip.plus = x0 + fit as f64 * w;
    strip.arrows = true;
    strip
}

/// What's at `x` in a widget's tab bars.
pub fn tab_part_at(strips: &[TabStrip], x: f64) -> Option<TabPart> {
    let strip = strips.iter().rev().find(|s| x >= s.x0)?;
    let side = strip.side;
    for &(i, tx, w) in &strip.tabs {
        if x >= tx && x < tx + w {
            let close = tx + w - CLOSE_W - 6.0;
            return Some(if x >= close && x < close + CLOSE_W { TabPart::Close(i) } else { TabPart::Tab(i) });
        }
    }
    if x >= strip.plus && x < strip.plus + PLUS_W {
        return Some(TabPart::Plus(side));
    }
    if strip.arrows {
        // [<] [>] [v] at the end
        let list = strip.x0 + strip.width - 28.0;
        if x >= list - 56.0 && x < list - 28.0 {
            return Some(TabPart::Left(side));
        }
        if x >= list - 28.0 && x < list {
            return Some(TabPart::Right(side));
        }
        if x >= list && x < strip.x0 + strip.width {
            return Some(TabPart::List(side));
        }
    }
    None
}

pub fn text_layout(ctx: &pango::Context, font: &pango::FontDescription, text: &str, max_w: f64) -> pango::Layout {
    let l = pango::Layout::new(ctx);
    l.set_font_description(Some(font));
    l.set_text(text);
    l.set_width((max_w.max(1.0) * pango::SCALE as f64) as i32);
    l.set_ellipsize(pango::EllipsizeMode::End);
    l.set_single_paragraph_mode(true);
    l
}

/// `text_layout`, kept for the frames after: the status bar's and the tab strip's texts mostly stay as they were from
/// one key to the next, and laying them out was most of what drawing them cost (about 14 layouts for the status bar).
/// By the context (and its serial: a new font setting or scale; a kept layout holds its context, so the address
/// isn't another's), font, width and text, hashed (the text compared on a hit, nothing allocated for it); past 1,024
/// (two tall views' line numbers fit) all go, and the next frames lay out again what they show.
pub fn text_layout_kept(ctx: &pango::Context, font: &pango::FontDescription, text: &str, max_w: f64) -> pango::Layout {
    use gtk4::glib::prelude::ObjectType;
    use std::hash::{Hash, Hasher};
    thread_local! {
        static KEPT: std::cell::RefCell<std::collections::HashMap<u64, (String, pango::Layout)>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    let width = (max_w.max(1.0) * pango::SCALE as f64) as i32;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (ctx.as_ptr() as usize, ctx.serial(), width, text).hash(&mut h);
    font.hash(&mut h);
    let key = h.finish();
    KEPT.with(|kept| {
        let mut kept = kept.borrow_mut();
        if let Some((t, l)) = kept.get(&key) {
            if t == text {
                return l.clone();
            }
        }
        if kept.len() >= 1024 {
            kept.clear();
        }
        let l = text_layout(ctx, font, text, max_w);
        kept.insert(key, (text.to_string(), l.clone()));
        l
    })
}

pub fn draw_text(cr: &cairo::Context, l: &pango::Layout, x: f64, y_center: f64, color: u32) {
    let (_, h) = l.pixel_size();
    set_color(cr, color);
    cr.move_to(x, (y_center - h as f64 / 2.0).round());
    pangocairo::functions::show_layout(cr, l);
}

pub fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(x + r, y + r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();
}

/// A small padlock, 9 pixels wide, from `x` and centered on `y` (in the color set).
fn lock(cr: &cairo::Context, x: f64, y: f64) {
    cr.set_line_width(1.5);
    cr.new_sub_path();
    cr.arc(x + 4.5, y - 1.5, 2.6, std::f64::consts::PI, 0.0);
    let _ = cr.stroke();
    cr.rectangle(x + 0.5, y - 1.0, 8.0, 6.0);
    let _ = cr.fill();
}

/// A small funnel (a filter), 9 pixels wide, from `x` and centered on `y`.
fn funnel(cr: &cairo::Context, x: f64, y: f64) {
    cr.move_to(x, y - 4.0);
    cr.line_to(x + 9.0, y - 4.0);
    cr.line_to(x + 5.5, y + 0.5);
    cr.line_to(x + 5.5, y + 4.5);
    cr.line_to(x + 3.5, y + 3.5);
    cr.line_to(x + 3.5, y + 0.5);
    cr.close_path();
    let _ = cr.fill();
}

/// A small box in two halves (a split tab), 11 pixels wide, from `x` and centered on `y`; `down`: one above the other.
fn halves(cr: &cairo::Context, x: f64, y: f64, down: bool) {
    let (x, y) = (x.round() + 0.5, y.round() - 4.5);
    cr.set_line_width(1.0);
    cr.rectangle(x, y, 11.0, 9.0);
    if down {
        cr.move_to(x, y + 4.0);
        cr.line_to(x + 11.0, y + 4.0);
    } else {
        cr.move_to(x + 5.0, y);
        cr.line_to(x + 5.0, y + 9.0);
    }
    let _ = cr.stroke();
}

/// Draws a widget's tab bars (two side by side, with a line between them, for views side by side: `Split::bars`).
pub fn paint_tabs(cr: &cairo::Context, ctx: &pango::Context, app: &App, strips: &[TabStrip], height: f64, hover: Option<TabPart>, drag: Dragged) {
    let t = &app.theme;
    set_color(cr, t.frame);
    cr.paint().ok();
    for (k, strip) in strips.iter().enumerate() {
        if k > 0 {
            set_color(cr, t.border);
            cr.rectangle(strip.x0.round(), 8.0, 1.0, height - 16.0);
            let _ = cr.fill();
        }
        paint_bar(cr, ctx, app, strip, height, hover);
        set_color(cr, t.accent);
        // (the tab being dragged, outlined; over the other pane, a mark where it goes)
        if let Some(&(_, x, w)) = strip.tabs.iter().find(|s| Some(s.0) == drag.tab) {
            cr.set_line_width(1.5);
            rounded(cr, x + 3.0, 7.0, w - 6.0, height - 11.0, 7.0);
            let _ = cr.stroke();
        }
        if let Some(x) = drag.mark(strip) {
            rounded(cr, x, 6.0, 3.0, height - 11.0, 1.5);
            let _ = cr.fill();
        }
    }
}

/// One tab bar.
fn paint_bar(cr: &cairo::Context, ctx: &pango::Context, app: &App, strip: &TabStrip, height: f64, hover: Option<TabPart>) {
    let t = &app.theme;
    let side = strip.side;
    let shown = app.bar_shown(side);
    let end = app.bar_tabs(side).end;
    let mut font = ui_font(10.0, app);
    if let Some(f) = ctx.font_description() {
        font.set_family(&f.family().unwrap_or_else(|| "Sans".into()));
    }
    for &(i, x, w) in &strip.tabs {
        let tab = &app.tabs[i];
        // (a tab bar for each view: the tab each bar's view shows is drawn as the one shown)
        let active = Some(i) == shown;
        // (View → Split: the tab the other view shows, marked as shown too; the one with the keyboard underlined in the
        // accent color, the other view dimmed)
        let in_other = !active && app.split.is_some_and(|s| s.other == tab.id);
        let top = 6.0;
        if active {
            set_color(cr, t.surface);
            rounded(cr, x + 2.0, top, w - 4.0, height - top + 8.0, 8.0);
            let _ = cr.fill();
            if t.hc {
                // (high contrast: the tab and the strip are one color, so its outline shows which tab it is; the
                // bottom edge lies below the strip)
                set_color(cr, t.border);
                cr.set_line_width(1.5);
                rounded(cr, x + 2.75, top + 0.75, w - 5.5, height - top + 8.0, 8.0);
                let _ = cr.stroke();
            }
            if app.split.is_some() && i == app.active {
                set_color(cr, t.accent);
                cr.rectangle(x + 14.0, height - 7.0, w - 28.0, 2.0);
                let _ = cr.fill();
            }
        } else if in_other || matches!(hover, Some(TabPart::Tab(j)) | Some(TabPart::Close(j)) if j == i) {
            set_color(cr, t.hover);
            rounded(cr, x + 2.0, top + 2.0, w - 4.0, height - top - 6.0, 6.0);
            let _ = cr.fill();
        } else if Some(i + 1) != shown && i + 1 < end {
            // a thin line between two tabs that aren't the active one
            set_color(cr, t.border);
            cr.rectangle((x + w - 1.0).round(), top + 8.0, 1.0, height - top - 16.0);
            let _ = cr.fill();
        }
        let mut title = tab.title();
        if tab.doc.is_dirty() {
            title = format!("• {title}");
        }
        // a funnel (matching lines), a lock (read only) or two halves (View → Split this tab) before the title
        let mid = top + (height - top) / 2.0;
        let split = app.split_mark(i);
        let lead = if tab.filter.is_some() || tab.read_only || split.is_some() {
            set_color(cr, t.text_dim);
            if tab.filter.is_some() {
                funnel(cr, x + 14.0, mid);
            } else if tab.read_only {
                lock(cr, x + 14.0, mid);
            } else {
                halves(cr, x + 13.0, mid, split == Some(crate::split::Dir::Down));
            }
            if split.is_some() && !tab.read_only && tab.filter.is_none() { 17.0 } else { 14.0 }
        } else {
            0.0
        };
        let text_w = w - 14.0 - CLOSE_W - 10.0 - lead;
        let l = text_layout_kept(ctx, &font, &title, text_w);
        let color = if active || in_other { t.text } else { t.text_dim };
        draw_text(cr, &l, x + 14.0 + lead, mid, color);
        // close button: on the active tab and the one under the pointer
        let cx = x + w - CLOSE_W - 6.0;
        let cy = top + (height - top - CLOSE_W) / 2.0;
        if hover == Some(TabPart::Close(i)) {
            set_color(cr, t.hover);
            rounded(cr, cx, cy, CLOSE_W, CLOSE_W, 4.0);
            let _ = cr.fill();
        }
        if active || matches!(hover, Some(TabPart::Tab(j)) | Some(TabPart::Close(j)) if j == i) {
            set_color(cr, t.text_dim);
            cr.set_line_width(1.2);
            let (mx, my, s) = (cx + CLOSE_W / 2.0, cy + CLOSE_W / 2.0, 4.0);
            cr.move_to(mx - s, my - s);
            cr.line_to(mx + s, my + s);
            cr.move_to(mx + s, my - s);
            cr.line_to(mx - s, my + s);
            let _ = cr.stroke();
        }
    }
    // the "+" button
    let (px, py) = (strip.plus + 4.0, 6.0 + (height - 6.0 - 28.0) / 2.0);
    if hover == Some(TabPart::Plus(side)) {
        set_color(cr, t.hover);
        rounded(cr, px, py, 28.0, 28.0, 6.0);
        let _ = cr.fill();
    }
    set_color(cr, t.text_dim);
    cr.set_line_width(1.2);
    let (mx, my) = (px + 14.0, py + 14.0);
    cr.move_to(mx - 6.0, my);
    cr.line_to(mx + 6.0, my);
    cr.move_to(mx, my - 6.0);
    cr.line_to(mx, my + 6.0);
    let _ = cr.stroke();
    if strip.arrows {
        let list = strip.x0 + strip.width - 28.0;
        let my = 6.0 + (height - 6.0) / 2.0;
        for (part, x) in [(TabPart::Left(side), list - 56.0), (TabPart::Right(side), list - 28.0), (TabPart::List(side), list)] {
            if hover == Some(part) {
                set_color(cr, t.hover);
                rounded(cr, x + 2.0, my - 12.0, 24.0, 24.0, 5.0);
                let _ = cr.fill();
            }
            set_color(cr, t.text_dim);
            let mx = x + 14.0;
            match part {
                TabPart::List(_) => {
                    cr.move_to(mx - 5.0, my - 2.0);
                    cr.line_to(mx, my + 3.0);
                    cr.line_to(mx + 5.0, my - 2.0);
                }
                _ => {
                    let d = if part == TabPart::Left(side) { -1.0 } else { 1.0 };
                    cr.move_to(mx - 2.0 * d, my - 5.0);
                    cr.line_to(mx + 3.0 * d, my);
                    cr.line_to(mx - 2.0 * d, my + 5.0);
                }
            }
            let _ = cr.stroke();
        }
    }
}

/// A status bar item at the right (what a click on it does: `Ui::status_pressed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusItem {
    /// "OVR" while typing replaces characters (Insert); a click turns it off.
    Overtype,
    /// "Read only" for a tab that is; a click makes it editable.
    ReadOnly,
    /// How the document is indented: the indentation menu.
    Indent,
    Lang,
    Eol,
    Encoding,
    /// The document's words and characters (when counted) and its size, at the end.
    Size,
}

/// The status bar's texts: what's at the left (where the caret is, or a message), and the items at the right.
pub fn status_texts(app: &App) -> (String, Vec<(StatusItem, String)>, bool) {
    let tab = app.tab();
    let doc = &tab.doc;
    let mut bad = false;
    let left = if let Some((msg, b)) = app.status_message() {
        bad = b;
        msg
    } else if tab.loading() {
        "Opening…".into()
    } else if let Some((done, total)) = doc.index_progress() {
        format!("Reading lines… {}%", (done * 100).checked_div(total).unwrap_or(0))
    } else if tab.saving() {
        "Saving…".into()
    } else {
        let sel = tab.view.sel;
        let pos = sel.caret;
        // (a tab of matching lines: the line in the file they came from)
        let line = doc.line_of(pos).map(|l| tab.filter.as_ref().and_then(|f| f.map.source(l)).unwrap_or(l) + 1);
        let ls = doc.line_start_of(pos);
        // Characters, counted once per caret place and text (the status bar is drawn after every key, and the caret
        // can be megabytes into a line).
        let chars = |a: u64, b: u64| {
            let mut n = 0u64;
            doc.chunks(a, b, &mut |c| {
                n += bytecount::num_chars(c) as u64;
                true
            });
            n
        };
        let col = match app.col_cache.get() {
            Some((v, p, c)) if (v, p) == (doc.version, pos) => c,
            _ => {
                let c = if pos - ls <= 4 << 20 { chars(ls, pos) + 1 } else { pos - ls + 1 };
                app.col_cache.set(Some((doc.version, pos, c)));
                c
            }
        };
        let mut s = match line {
            Some(l) => format!("Ln {}, Col {}", crate::edit::group(l), crate::edit::group(col)),
            None => format!("Col {}", crate::edit::group(col)),
        };
        // CSV and TSV: the caret's field, worked out once per caret place
        let key = (tab.id, doc.version, pos);
        let cached = app.field_cache.borrow().as_ref().filter(|(k, _)| *k == key).map(|(_, f)| f.clone());
        let field = cached.unwrap_or_else(|| {
            let f = tab.field_text();
            *app.field_cache.borrow_mut() = Some((key, f.clone()));
            f
        });
        if let Some(f) = field {
            s.push_str(&format!("  ·  {f}"));
        }
        if !tab.view.carets.is_empty() {
            s.push_str(&format!("  ({} cursors)", crate::edit::group(tab.view.carets.count() as u64)));
        }
        if !sel.is_empty() {
            let n = sel.end() - sel.start();
            if n <= 4 << 20 {
                let c = match app.sel_cache.get() {
                    Some((v, a, b, c)) if (v, a, b) == (doc.version, sel.start(), sel.end()) => c,
                    _ => {
                        let c = crate::edit::count(&doc.read(sel.start(), sel.end()));
                        app.sel_cache.set(Some((doc.version, sel.start(), sel.end(), c)));
                        c
                    }
                };
                // (lines: from the start's line to the end's)
                let lines = match (doc.line_of(sel.start()), doc.line_of(sel.end())) {
                    (Some(a), Some(b)) => b - a + 1,
                    _ => 1,
                };
                let words = crate::edit::plural(c.words, "word", "words");
                let chars = crate::edit::group(c.chars);
                if lines > 1 {
                    s.push_str(&format!("  ({chars} selected, {words}, {} lines)", crate::edit::group(lines)));
                } else {
                    s.push_str(&format!("  ({chars} selected, {words})"));
                }
            } else {
                s.push_str(&format!("  ({} selected)", size_text(n)));
            }
        }
        s
    };
    let indent = match tab.indent {
        crate::edit::Indent::Tabs => format!("Tab size: {}", app.settings.tab_size),
        crate::edit::Indent::Spaces(n) => format!("Spaces: {n}"),
    };
    let mut right = Vec::new();
    if app.overtype {
        right.push((StatusItem::Overtype, "OVR".to_string()));
    }
    if tab.read_only || tab.filter.is_some() {
        right.push((StatusItem::ReadOnly, "Read only".into()));
    }
    right.push((StatusItem::Indent, indent));
    right.push((StatusItem::Lang, tab.lang.label().to_string()));
    right.push((StatusItem::Eol, doc.eol.short().to_string()));
    right.push((StatusItem::Encoding, doc.encoding.label()));
    let size = size_text(doc.len());
    let counts = app.counts_shown().filter(|c| c.chars > 0 && !tab.loading()).map(|c| {
        format!("{}, {}  ·  {size}", crate::edit::plural(c.words, "word", "words"), crate::edit::plural(c.chars, "character", "characters"))
    });
    right.push((StatusItem::Size, counts.unwrap_or(size)));
    (left, right, bad)
}

pub fn size_text(n: u64) -> String {
    match n {
        0..1024 => format!("{n} bytes"),
        1024..1_048_576 => format!("{:.1} KB", n as f64 / 1024.0),
        1_048_576..1_073_741_824 => format!("{:.1} MB", n as f64 / 1_048_576.0),
        _ => format!("{:.2} GB", n as f64 / 1_073_741_824.0),
    }
}

/// What's in the status bar where: (item index, x, width) for the items at the right.
pub fn paint_status(cr: &cairo::Context, ctx: &pango::Context, app: &App, width: f64, height: f64) -> Vec<(StatusItem, f64, f64)> {
    let t = &app.theme;
    set_color(cr, t.frame);
    cr.paint().ok();
    set_color(cr, t.border);
    cr.rectangle(0.0, 0.0, width, 1.0);
    let _ = cr.fill();
    let font = ui_font(9.0, app);
    let (left, mut right, bad) = status_texts(app);
    // In a narrow window things give way, the least needed first (as on Windows): the counts, the indentation, the
    // line endings, the language. The caret's place keeps its room (a message gets as much).
    let keep = (text_layout_kept(ctx, &font, &left, 4000.0).pixel_size().0 as f64).min(180.0);
    let fits = |right: &[(StatusItem, String)]| {
        let used: f64 = right.iter().map(|(_, s)| text_layout_kept(ctx, &font, s, 4000.0).pixel_size().0 as f64 + 24.0).sum();
        keep <= width - 12.0 - used - 16.0
    };
    if !fits(&right) {
        if let Some(last) = right.last_mut() {
            last.1 = size_text(app.tab().doc.len());
        }
    }
    for less in [StatusItem::Indent, StatusItem::Eol, StatusItem::Lang] {
        if fits(&right) {
            break;
        }
        right.retain(|(k, _)| *k != less);
    }
    let mut items = Vec::new();
    let mut x = width - 12.0;
    for (k, s) in right.iter().rev() {
        let l = text_layout_kept(ctx, &font, s, 400.0);
        let w = l.pixel_size().0 as f64;
        x -= w;
        let color = if matches!(k, StatusItem::Overtype | StatusItem::ReadOnly) { t.text } else { t.text_dim };
        draw_text(cr, &l, x, height / 2.0, color);
        items.push((*k, x - 8.0, w + 16.0));
        x -= 24.0;
    }
    let l = text_layout_kept(ctx, &font, &left, (x - 16.0).max(40.0));
    draw_text(cr, &l, 12.0, height / 2.0, if bad { t.error } else { t.text_dim });
    items
}
