//! View → Split (discussion #27): the text shown twice, side by side or one above the other. The two views show one
//! tab (each with its own caret and scrolling; an edit in one shows in both, and the other doesn't scroll for it)
//! or two tabs (a tab's menu → Show beside). Each app keeps the view with the keyboard as it always was: the tab
//! shown (`active`) and its view. This says what the other view shows, and where both go.
//!
//! A split belongs to its tabs (since 0.25, Gavin's follow-up on #27): showing any other tab shows it alone, and the
//! split waits (`Aside`) until one of its tabs is shown again. A tab of results or matching lines made from a view goes
//! into that view instead, and closing it shows what the view had before (`Back`).
//!
//! Each of its two views has its own word wrap and zoom (since 0.26, issue #32: `Look`), kept with the split.
//!
//! Two files side by side have a tab bar each (since 0.26, Gavin on #27: `Split::bars`): every tab is on one side
//! (the app's `Tab::side`), shown in that side's view; picking a tab in the bar you're in shows it in your view and the
//! split stays (`Show::Here`), one in the other bar takes the keyboard there; closing a view's tab shows its neighbor
//! in that bar (`Close::Shows`), and the bars end with the last tab of one. The splits put aside end as they start
//! (every tab is in a bar then). One file in both views keeps one tab, in one bar (the split as before).
//!
//! The menus tell those two things apart (since 0.26, Gavin on #27): **View → Split view**, two files, a tab bar each
//! (`bars`, "panes" here); **View → Split this tab**, one file twice. Splitting a tab never ends the panes. Closing them
//! keeps where every tab was (each tab's `Tab::pane`, and the panes themselves as an `Aside`), so opening them again
//! puts all of it back (`panes_open`).

/// The bar between the two views (DIPs on Windows, pixels on Linux).
pub const BAR: f64 = 6.0;
/// The first view's share of the room is kept between this and 1 minus it.
pub const MIN_SHARE: f64 = 0.1;
/// How much View → Split → Make this view bigger / smaller moves the bar.
pub const STEP: f64 = 0.05;

/// View → Split this tab, or Ctrl+\, with two panes open.
pub const SPLIT_IN_PANES: &str = "The split view is open: close it (View → Split view) to show this one file twice.";
/// View → Split view → Swap sides, without it.
pub const ONE_PANE: &str = "The split view isn't open: View → Split view → Two panes opens it.";
/// F6 with one view.
pub const ONE_VIEW: &str = "There's one view: View → Split view shows two files, View → Split this tab one file twice.";

/// A tab being dragged, and where it goes when it's let go: into the pane `to` (0 the first, 1 the second), before tab
/// `at` of its bar (None: at the bar's end). `text`: the pointer is over that pane's text rather than its bar; without
/// two panes, over that half of the text, and they open with the tab there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabDrop {
    pub to: usize,
    pub at: Option<usize>,
    pub text: bool,
}

/// How far into the text a tab has to be dragged to open two panes (DIPs on Windows, pixels on Linux): one dragged along
/// its bar by a hand that isn't steady doesn't.
pub const DROP_DEPTH: f64 = 30.0;

/// Which half of `r` the point is in, the halves beside each other or one above the other.
pub fn half_at(r: Area, dir: Dir, x: f64, y: f64) -> usize {
    match dir {
        Dir::Right => (x >= r.0 + r.2 / 2.0) as usize,
        Dir::Down => (y >= r.1 + r.3 / 2.0) as usize,
    }
}

/// That half.
pub fn half(r: Area, dir: Dir, k: usize) -> Area {
    let (x, y, w, h) = r;
    match dir {
        Dir::Right => (x + w / 2.0 * k as f64, y, w / 2.0, h),
        Dir::Down => (x, y + h / 2.0 * k as f64, w, h / 2.0),
    }
}

/// Where the second view goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// Side by side (View → Split right).
    Right,
    /// One above the other (View → Split down).
    Down,
}

/// How a view of the split shows its text (issue #32, Gavin): word wrap and zoom. One view alone shows the settings';
/// a split's two views start with them, and each keeps its own while the split lasts (put aside too): View → Word wrap
/// and the zoom change the view with the keyboard's then (the wheel with Ctrl, the view under the pointer's), the
/// settings staying as they were.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Look {
    pub wrap: bool,
    pub zoom: f32,
}

impl Look {
    /// The settings' (what one view shows, and what a split's views start with).
    pub fn of(s: &crate::settings::Settings) -> Look {
        Look { wrap: s.wrap, zoom: s.zoom }
    }

    /// One a session kept, made sense of (the zoom between the settings' limits).
    fn clamped(self) -> Look {
        let zoom = if self.zoom.is_finite() { self.zoom.clamp(0.5, 5.0) } else { 1.0 };
        Look { zoom, ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Split {
    pub dir: Dir,
    /// The first view's (left or top) share of the room.
    pub share: f64,
    /// The tab the other view shows (the one without the keyboard). When it's the tab shown, that tab is in both
    /// views: its second view (`view2`) is the other one.
    pub other: u64,
    /// The keyboard is in the second view (right or bottom).
    pub second: bool,
    /// A tab of results or matching lines shown in one of the views in place of the tab that view showed.
    pub back: Option<Back>,
    /// Each view's word wrap and zoom: the first's (left or top), the second's (right or bottom). They stay with their
    /// views when the keyboard moves (`second` changes, not these).
    pub looks: [Look; 2],
    /// A tab bar for each view (two files side by side): the tabs of side 0 over the first view, of side 1 over the
    /// second; each view shows a tab of its own side. Never put aside.
    pub bars: bool,
}

/// A tab of results (Find in all tabs, Find in files) or matching lines shown in a view in place of another: closing
/// it shows that one there again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Back {
    /// The tab of results.
    pub tab: u64,
    /// The tab its view showed before.
    pub was: u64,
}

/// A rectangle: x, y, width, height.
pub type Area = (f64, f64, f64, f64);

/// What showing another tab in the view with the keyboard does to the split (a tab clicked, Ctrl+Tab, a file opened,
/// a result followed). Both apps follow these rules: Windows as the tab is shown, Linux once it is (`split_follow`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    /// That tab was shown already.
    Same,
    /// The other view shows it: the keyboard goes there instead (`Split::swap`).
    ToOther,
    /// A tab of results or matching lines goes into the view with the keyboard, in place of the tab it showed, which
    /// comes back there when it closes (`Split::results_in`, `Back`). `park`: that tab was in both views; the other
    /// view keeps it, and its place in this view waits in its second view (`view2`, the two swapped) until then.
    Into { park: bool },
    /// Any other tab is shown alone: the split waits with its tabs (`Aside`) until one of them is shown again.
    Aside,
    /// A tab bar for each view: a tab of the bar with the keyboard is shown in its view, the split staying as it is.
    Here,
}

/// What a tab closing does to the split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Close {
    /// Neither view shows it.
    Stays,
    /// The split ends: the other view's tab closed, or the one tab both views showed.
    Ends,
    /// The split ends and this tab, the other view's, is shown: the view with the keyboard's tab closed.
    EndsShowing(u64),
    /// A tab of results shown in place of `was` closed (`Back`): its view shows `was` again and the split stays.
    /// `keyboard`: it was in the view with the keyboard. `twin`: the other view shows `was`, so both views show it
    /// again (its second view: the place it had there, kept in `view2` meanwhile).
    Back { was: u64, keyboard: bool, twin: bool },
    /// A tab bar for each view: the view that showed it shows `next` (its neighbor in that bar) and the split stays.
    /// `keyboard`: the view with the keyboard.
    Shows { keyboard: bool, next: u64 },
}

impl Split {
    /// The tab `tab` in both views, the keyboard in the new one (right or below), as editors do. Both views show
    /// `look` (the settings').
    pub fn new(dir: Dir, tab: u64, look: Look) -> Split {
        Split { dir, share: 0.5, other: tab, second: true, back: None, looks: [look; 2], bars: false }
    }

    /// Two tab bars (a tab's menu → Move to the other view, Show beside): tab `other` alone in a bar of its own over
    /// the second view (right or below), the tab shown with the keyboard in the first (the app swaps to give the
    /// keyboard to `other`). Both views show `look` (the settings').
    pub fn bars(dir: Dir, other: u64, look: Look) -> Split {
        Split { second: false, bars: true, ..Split::new(dir, other, look) }
    }

    /// Two files side by side in one tab bar, as 0.25 kept them in the session (`shown`: the keyboard view's tab): the
    /// same with a tab bar for each view, and the tab that goes into the second's. None for any other split.
    pub fn pair_to_bars(self, shown: u64) -> Option<(Split, u64)> {
        let second = if self.second { shown } else { self.other };
        (!self.bars && self.other != shown).then_some((Split { bars: true, ..self }, second))
    }

    /// The side of the view with the keyboard (0 the first, left or top; 1 the second).
    pub fn side(&self) -> u8 {
        self.second as u8
    }

    /// The word wrap and zoom of the view with the keyboard (`other`: of the other view).
    pub fn look(&self, other: bool) -> Look {
        self.looks[(self.second != other) as usize]
    }

    /// The view with the keyboard's word wrap and zoom, to change (`other`: the other view's).
    pub fn look_mut(&mut self, other: bool) -> &mut Look {
        &mut self.looks[(self.second != other) as usize]
    }

    /// Where things go in `r`: the view with the keyboard, the other view, and the bar between them. `snap` puts an
    /// edge on a device pixel.
    pub fn areas(&self, r: Area, snap: impl Fn(f64) -> f64) -> (Area, Area, Area) {
        let (x, y, w, h) = r;
        let (first, bar, second) = match self.dir {
            Dir::Right => {
                let room = (w - BAR).max(0.0);
                let a = snap(x + room * self.share).clamp(x, x + room);
                let b = snap(a + BAR).min(x + w);
                ((x, y, a - x, h), (a, y, b - a, h), (b, y, (x + w - b).max(0.0), h))
            }
            Dir::Down => {
                let room = (h - BAR).max(0.0);
                let a = snap(y + room * self.share).clamp(y, y + room);
                let b = snap(a + BAR).min(y + h);
                ((x, y, w, a - y), (x, a, w, b - a), (x, b, w, (y + h - b).max(0.0)))
            }
        };
        if self.second { (second, first, bar) } else { (first, second, bar) }
    }

    /// The first view's share with the bar dragged to `at` (x or y; the pointer at the bar's middle) in `r`.
    pub fn share_at(&self, r: Area, at: f64) -> f64 {
        let (start, len) = match self.dir {
            Dir::Right => (r.0, r.2),
            Dir::Down => (r.1, r.3),
        };
        let room = (len - BAR).max(1.0);
        ((at - BAR / 2.0 - start) / room).clamp(MIN_SHARE, 1.0 - MIN_SHARE)
    }

    /// Whether it shows tab `id`, the view with the keyboard showing `shown`.
    pub fn has(&self, shown: u64, id: u64) -> bool {
        id == shown || id == self.other
    }

    /// Showing tab `now` in the view with the keyboard, which showed `before`. `results`: `now` is a tab of results or
    /// matching lines.
    pub fn on_show(&self, before: u64, now: u64, results: bool) -> Show {
        if now == before {
            Show::Same
        } else if now == self.other {
            Show::ToOther
        } else if results {
            Show::Into { park: self.other == before }
        } else {
            Show::Aside
        }
    }

    /// A tab bar for each view: showing tab `now` (on the other view's side: `other_side`) in place of `before`. Its
    /// view shows it, the split staying: the view with the keyboard (`Here`), or the other one (`ToOther`: the
    /// keyboard goes there, and the app shows `now` there if that view showed another tab).
    pub fn on_show_bars(&self, before: u64, now: u64, other_side: bool) -> Show {
        if now == before {
            Show::Same
        } else if now == self.other || other_side {
            Show::ToOther
        } else {
            Show::Here
        }
    }

    /// A tab bar for each view: tab `id` closing, the view with the keyboard showing `shown`; `next`: the tab its view
    /// shows then (its neighbor in its bar), None if it's the last one there (the bars end: the other bar's tabs are
    /// all there is).
    pub fn on_close_bars(&self, shown: u64, id: u64, next: Option<u64>) -> Close {
        if id != shown && id != self.other {
            return Close::Stays;
        }
        match (next, id == shown) {
            (Some(next), keyboard) => Close::Shows { keyboard, next },
            (None, true) => Close::EndsShowing(self.other),
            (None, false) => Close::Ends,
        }
    }

    /// `Show::Into`: tab `now` in the view with the keyboard in place of `before`, which comes back when it closes (the
    /// one before that, when `before` was a tab of results in place of another itself).
    pub fn results_in(&mut self, before: u64, now: u64) {
        let was = match self.back {
            Some(b) if b.tab == before => b.was,
            _ => before,
        };
        self.back = Some(Back { tab: now, was });
    }

    /// Tab `id` closing, the view with the keyboard showing `shown`. `exists`: whether a tab is still open (the one a
    /// tab of results stood in for may have closed meanwhile).
    pub fn on_close(&self, shown: u64, id: u64, exists: impl Fn(u64) -> bool) -> Close {
        // (a tab of results in one of the views, standing in for a tab still open: that one comes back there)
        if let Some(b) = self.back.filter(|b| b.tab == id && b.was != id && (id == shown) != (id == self.other)) {
            if exists(b.was) {
                return if id == shown {
                    Close::Back { was: b.was, keyboard: true, twin: b.was == self.other }
                } else {
                    Close::Back { was: b.was, keyboard: false, twin: b.was == shown }
                };
            }
        }
        if id != self.other && id != shown {
            Close::Stays
        } else if id == shown && self.other != shown {
            Close::EndsShowing(self.other)
        } else {
            Close::Ends
        }
    }

    /// After `Close::Back`: the view that showed the tab of results shows `was` (the view with the keyboard's:
    /// `keyboard`, shown by the app).
    pub fn closed_back(&mut self, was: u64, keyboard: bool) {
        if !keyboard {
            self.other = was;
        }
        self.back = None;
    }

    /// The keyboard goes to the other view (F6, a click in it, its tab picked), the view with it showing `shown`.
    /// Returns the tab the view with the keyboard shows then: the same one when it's in both views (they change
    /// places), else the other view's, which shows `shown` from then on.
    pub fn swap(&mut self, shown: u64) -> u64 {
        self.second = !self.second;
        if self.other == shown { shown } else { std::mem::replace(&mut self.other, shown) }
    }

    /// Tab `old` gave way to `new` (the blank tab of a fresh window, a file opened into it): what showed `old` shows
    /// `new`.
    pub fn replaced(&mut self, old: u64, new: u64) {
        if self.other == old {
            self.other = new;
        }
        if let Some(b) = self.back.as_mut() {
            if b.was == old {
                b.was = new;
            }
        }
    }

    /// Whether Ctrl+W closes the view with the keyboard rather than its tab: only when both views show that tab
    /// (with two different tabs, it closes the tab, as everywhere else).
    pub fn closes_view(&self, shown: u64) -> bool {
        self.other == shown && !self.bars
    }

    /// View → Panes → Swap sides: each pane goes to the other side with its tabs, its size, word wrap and zoom (the app
    /// moves the tabs: each one's side the other way round).
    pub fn swap_sides(&mut self) {
        self.second = !self.second;
        self.share = 1.0 - self.share;
        self.looks.swap(0, 1);
    }

    /// The view with the keyboard made bigger (or smaller) by `STEP`.
    pub fn grow(&mut self, bigger: bool) {
        let d = if bigger == self.second { -STEP } else { STEP };
        self.share = (self.share + d).clamp(MIN_SHARE, 1.0 - MIN_SHARE);
    }
}

/// A split put aside while a tab it doesn't show is shown alone: it comes back as it was when one of its tabs is shown
/// again. Each split tab has its own (a tab is in one split at most: showing it brings its split back).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aside {
    pub split: Split,
    /// The tab the view with the keyboard showed.
    pub shown: u64,
    /// Both views showing one tab, brought back by the session: its second view's place (anchor, caret, top), for
    /// when the split is shown (and the text is there).
    pub place: Option<(u64, u64, u64)>,
}

impl Aside {
    pub fn has(&self, id: u64) -> bool {
        self.split.has(self.shown, id)
    }

    /// The tab each of its views shows that isn't `id` (when both show one tab, that one).
    pub fn twin(&self) -> Option<u64> {
        (self.shown == self.split.other).then_some(self.shown)
    }

    /// Back in the window with tab `now`, one of its tabs, shown with the keyboard: as it was, or with the keyboard
    /// in the other view (`now` the other view's tab).
    pub fn back_with(self, now: u64) -> Split {
        let mut s = self.split;
        if now != self.shown {
            s.swap(self.shown);
        }
        s
    }

    /// Tab `id` closing: what that does to it (`Close`), as to a split shown with the keyboard on `shown`.
    pub fn on_close(&self, id: u64, exists: impl Fn(u64) -> bool) -> Close {
        self.split.on_close(self.shown, id, exists)
    }

    /// After `Close::Back`: the view that showed the tab of results shows `was`.
    pub fn closed_back(&mut self, was: u64, keyboard: bool) {
        if keyboard {
            self.shown = was;
        }
        self.split.closed_back(was, keyboard);
    }
}

/// The split a tab is in, put aside: its place in `asides`.
pub fn aside_of(asides: &[Aside], id: u64) -> Option<usize> {
    asides.iter().position(|a| a.has(id))
}

/// Two tab bars side by side in a strip from `x`, `w` wide: where they meet. That's where the views do (`at`), but a
/// narrow view's bar keeps the room it needs (`need`, each bar's: a tab and its buttons, and the window's own), so
/// it's wider than its view then; with room for neither, they share what there is in proportion.
pub fn bars_meet(x: f64, w: f64, at: f64, need: [f64; 2]) -> f64 {
    let both = need[0] + need[1];
    if both <= w { at.clamp(x + need[0], x + w - need[1]) } else { x + w * need[0] / both }
}

/// The least width of a view (at 100% interface text size) the find bar goes over (a tab bar for each view): in a
/// narrower one its boxes and buttons would be cut off, so it's across the window then, as without them. (Windows'
/// bar, which gives way as it gets narrower; Linux asks GTK what its needs: `place_find`.)
pub const FIND_MIN_W: f64 = 360.0;

/// A tab bar for each view: the tab its view shows when tab `id` goes from bar `side` (closed, or moved to the other
/// bar), of `tabs` (each tab's id and side, in the strip's order): the one after it in that bar, else the one before.
pub fn neighbor(tabs: impl IntoIterator<Item = (u64, u8)>, side: u8, id: u64) -> Option<u64> {
    let mine: Vec<u64> = tabs.into_iter().filter(|&(_, s)| s == side).map(|(t, _)| t).collect();
    let k = mine.iter().position(|&t| t == id)?;
    mine.get(k + 1).or(k.checked_sub(1).and_then(|j| mine.get(j))).copied()
}

/// The two panes opened again (View → Split view → Two panes) as they were when they closed (`kept`), over `tabs`, each
/// tab's id and the pane it was in then (None: new since), in the strip's order; `now`: the tab shown, which keeps the
/// keyboard. Every tab goes back to its side, a new one to the side that had the keyboard, and each pane shows the tab
/// it showed. Each tab's side, and the split. None with all the tabs on one side by now: the other one would be empty
/// (`panes_beside`).
pub fn panes_open(tabs: &[(u64, Option<u8>)], now: u64, kept: Aside) -> Option<(Vec<u8>, Split)> {
    let was = kept.split;
    let sides: Vec<u8> = tabs.iter().map(|t| t.1.map_or(was.side(), |s| s.min(1))).collect();
    let me = sides[tabs.iter().position(|t| t.0 == now)?];
    let there = |id: u64| tabs.iter().zip(&sides).any(|(t, &s)| t.0 == id && s != me);
    // (the tab the other pane showed, if it's still there; else the first one there)
    let showed = if was.side() == me { was.other } else { kept.shown };
    let other = Some(showed).filter(|&id| there(id)).or_else(|| tabs.iter().map(|t| t.0).find(|&id| there(id)))?;
    Some((sides, Split { other, second: me == 1, back: None, bars: true, ..was }))
}

/// The two panes opened with nothing to put back: every tab stays, in the first pane, `now` shown there, and an empty
/// one opens in the second, with the keyboard, for what's opened or dragged there. `was`: the direction, sizes, word
/// wrap and zoom they take (the panes', open before, or a split tab's).
pub fn panes_beside(now: u64, was: Option<Split>, look: Look) -> Split {
    let was = was.unwrap_or(Split::new(Dir::Right, now, look));
    Split { other: now, second: true, back: None, bars: true, ..was }
}

/// What a session keeps of the panes closed (`panes_open`'s `kept`): the tab each of them showed, or the first kept of
/// its tabs when that one isn't (closed since, results). `tabs`: each tab's id and the pane it was in, in the strip's
/// order; `ids`: the tabs kept. None if a pane would have no tab.
pub fn kept_panes(k: &Aside, tabs: &[(u64, u8)], ids: &[u64]) -> Option<Kept> {
    let me = k.split.side();
    let on = |id: u64, side: u8| tabs.contains(&(id, side)) && ids.contains(&id);
    let first = |side: u8| tabs.iter().map(|t| t.0).find(|&id| on(id, side));
    let shown = Some(k.shown).filter(|&id| on(id, me)).or_else(|| first(me))?;
    let other = Some(k.split.other).filter(|&id| on(id, 1 - me)).or_else(|| first(1 - me))?;
    Kept::of_aside(&Aside { split: Split { other, back: None, ..k.split }, shown, place: None }, ids, None)
}

/// The pane a tab of results (Find in all tabs, Find in files) or matching lines goes into, made from a tab on side
/// `from`: that one's; with Settings → Open results in the other pane, and two panes, the other one (`across`), unless
/// it's made from such a tab itself (`listed`), which is there already.
pub fn results_side(from: u8, across: bool, listed: bool) -> u8 {
    if across && !listed { 1 - from.min(1) } else { from }
}

/// What a session keeps of a split, the view with the keyboard showing `shown`, when a view shows a tab the session
/// doesn't keep (results, matching lines, an empty new tab): that view shows the tab it stood in for (`Back`) or, with
/// a tab bar for each view, its nearest neighbor kept in that bar. The split so, and the tab shown with the keyboard.
/// `tabs`: each tab's id and side, in the strip's order; `ids`: the tabs kept. None: a view would have nothing to show.
pub fn kept_views(s: &Split, shown: u64, tabs: &[(u64, u8)], ids: &[u64]) -> Option<(Split, u64)> {
    let view = |id: u64| {
        if ids.contains(&id) {
            return Some(id);
        }
        if let Some(b) = s.back.filter(|b| b.tab == id && ids.contains(&b.was)) {
            return Some(b.was);
        }
        let k = tabs.iter().position(|t| t.0 == id).filter(|_| s.bars)?;
        let mine = |t: &&(u64, u8)| t.1 == tabs[k].1 && ids.contains(&t.0);
        tabs[k..].iter().find(mine).or_else(|| tabs[..k].iter().rev().find(mine)).map(|t| t.0)
    };
    let (now, other) = (view(shown)?, view(s.other)?);
    // (the tab results stood in for is in the other view too: its place in this view waits in its second view, so the
    // keyboard is in the other one, where its first is: `Show::Into`)
    let second = if now == other && shown != now { !s.second } else { s.second };
    Some((Split { other, second, back: None, ..*s }, now))
}

/// What a session keeps of the split (both apps): its kind, where the bar is, which tab the other view shows (by its
/// place among the tabs kept), which view has the keyboard, and the second view's place when both show one tab. A
/// split put aside also keeps the tab the view with the keyboard showed (`shown`).
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Kept {
    /// Each view's word wrap and zoom (since 0.26; read leniently: without them, or ones that can't be read, both views
    /// show the settings').
    #[serde(default, deserialize_with = "looks_or_none", skip_serializing_if = "Option::is_none")]
    pub looks: Option<[Look; 2]>,
    pub down: bool,
    pub share: f64,
    pub other: usize,
    pub second: bool,
    #[serde(default)]
    pub anchor: u64,
    #[serde(default)]
    pub caret: u64,
    #[serde(default)]
    pub top: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<usize>,
    /// A tab bar for each view (since 0.26; which tab is in which bar: each tab's own `side` in the session).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bars: bool,
}

impl Kept {
    /// What a session keeps of `s`: the other view's tab by its place among the tabs kept (`ids`, their ids), and its
    /// second view (`view2`: its selection and top) when both show one tab. None if that tab isn't kept.
    pub fn of(s: &Split, ids: &[u64], view2: Option<(u64, u64, u64)>) -> Option<Kept> {
        let other = ids.iter().position(|&id| id == s.other)?;
        let (anchor, caret, top) = view2.unwrap_or_default();
        let down = s.dir == Dir::Down;
        let looks = Some(s.looks);
        Some(Kept { looks, down, share: s.share, other, second: s.second, anchor, caret, top, shown: None, bars: s.bars })
    }

    /// What a session keeps of a split put aside: as `of`, with the tab the view with the keyboard showed. None if
    /// either tab isn't kept.
    pub fn of_aside(a: &Aside, ids: &[u64], view2: Option<(u64, u64, u64)>) -> Option<Kept> {
        let shown = ids.iter().position(|&id| id == a.shown)?;
        Kept::of(&a.split, ids, view2.or(a.place)).map(|k| Kept { shown: Some(shown), ..k })
    }

    /// The split as it was, if it still makes sense: `id_of` the id of the tab that came back for each one kept.
    /// `look`: the settings' word wrap and zoom, for a split kept without its own (0.25's).
    pub fn split(&self, id_of: impl Fn(usize) -> Option<u64>, look: Look) -> Option<Split> {
        let other = id_of(self.other)?;
        self.share.is_finite().then(|| Split {
            dir: if self.down { Dir::Down } else { Dir::Right },
            share: self.share.clamp(MIN_SHARE, 1.0 - MIN_SHARE),
            other,
            second: self.second,
            back: None,
            looks: self.looks.map_or([look; 2], |l| l.map(Look::clamped)),
            bars: self.bars,
        })
    }

    /// The two panes as they were when they closed (`of_aside` with `Split::bars`), if the tabs they showed came back.
    pub fn panes(&self, id_of: impl Fn(usize) -> Option<u64>, look: Look) -> Option<Aside> {
        let split = self.split(&id_of, look).filter(|s| s.bars)?;
        let shown = id_of(self.shown?).filter(|&id| id != split.other)?;
        Some(Aside { split, shown, place: None })
    }

    /// A split put aside, as it was, if both its tabs came back (and aren't in another one already).
    pub fn aside(&self, id_of: impl Fn(usize) -> Option<u64>, taken: &[Aside], look: Look) -> Option<Aside> {
        let split = self.split(&id_of, look).filter(|s| !s.bars)?;
        let shown = id_of(self.shown?)?;
        if aside_of(taken, shown).is_some() || aside_of(taken, split.other).is_some() {
            return None;
        }
        let place = (shown == split.other).then_some((self.anchor, self.caret, self.top));
        Some(Aside { split, shown, place })
    }
}

/// `Kept::looks`: what can't be read is as if they weren't there (the split still comes back).
fn looks_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<[Look; 2]>, D::Error> {
    use serde::Deserialize;
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOK: Look = Look { wrap: false, zoom: 1.0 };

    #[test]
    fn the_views_share_the_room() {
        let mut s = Split::new(Dir::Right, 7, LOOK);
        let round = |v: f64| v.round();
        // the keyboard in the right one; the bar in the middle
        let (me, other, bar) = s.areas((0.0, 10.0, 206.0, 50.0), round);
        assert_eq!((other, bar, me), ((0.0, 10.0, 100.0, 50.0), (100.0, 10.0, 6.0, 50.0), (106.0, 10.0, 100.0, 50.0)));
        s.second = false;
        s.dir = Dir::Down;
        let (me, other, bar) = s.areas((0.0, 0.0, 80.0, 106.0), round);
        assert_eq!((me, bar, other), ((0.0, 0.0, 80.0, 50.0), (0.0, 50.0, 80.0, 6.0), (0.0, 56.0, 80.0, 50.0)));
        // dragging the bar: kept off the edges
        assert_eq!(s.share_at((0.0, 0.0, 80.0, 106.0), 28.0), 0.25);
        assert_eq!(s.share_at((0.0, 0.0, 80.0, 106.0), 0.0), MIN_SHARE);
        assert_eq!(s.share_at((0.0, 0.0, 80.0, 106.0), 500.0), 1.0 - MIN_SHARE);
        // no room at all: nothing goes past the edges
        let (me, other, bar) = s.areas((0.0, 0.0, 80.0, 3.0), round);
        assert!(me.3 >= 0.0 && other.3 >= 0.0 && bar.1 + bar.3 <= 3.0, "{me:?} {other:?} {bar:?}");
    }

    #[test]
    fn a_tab_bar_for_each_view() {
        // tab 7 moved into a bar of its own over the second view; the keyboard in the first, on tab 3
        let mut s = Split::bars(Dir::Right, 7, LOOK);
        assert!(s.bars && !s.second && s.other == 7 && s.side() == 0 && s.back.is_none());
        // a tab of the bar with the keyboard: shown there, the split staying; one of the other bar: the keyboard goes
        assert_eq!(s.on_show_bars(3, 3, false), Show::Same);
        assert_eq!(s.on_show_bars(3, 4, false), Show::Here);
        assert_eq!(s.on_show_bars(3, 7, true), Show::ToOther);
        assert_eq!(s.on_show_bars(3, 8, true), Show::ToOther);
        // (the keyboard there: the views keep their tabs)
        assert_eq!(s.swap(3), 7);
        assert_eq!((s.other, s.side()), (3, 1));
        // closing a view's tab: its neighbor in that bar; the last of a bar: the bars end
        assert_eq!(s.on_close_bars(7, 7, Some(8)), Close::Shows { keyboard: true, next: 8 });
        assert_eq!(s.on_close_bars(7, 3, Some(4)), Close::Shows { keyboard: false, next: 4 });
        assert_eq!(s.on_close_bars(7, 7, None), Close::EndsShowing(3));
        assert_eq!(s.on_close_bars(7, 3, None), Close::Ends);
        assert_eq!(s.on_close_bars(7, 5, None), Close::Stays);
        // Ctrl+W closes the tab: there's never one tab in both
        assert!(!s.closes_view(3));
        // the neighbor: the next in its bar, else the one before; none for the only one
        let tabs = [(1, 0), (2, 0), (3, 1), (4, 0), (5, 1)];
        assert_eq!(neighbor(tabs, 0, 2), Some(4));
        assert_eq!(neighbor(tabs, 0, 4), Some(2));
        assert_eq!(neighbor(tabs, 1, 5), Some(3));
        assert_eq!(neighbor([(1, 0), (3, 1)], 1, 3), None);
        assert_eq!(neighbor(tabs, 1, 9), None);
        // the session keeps it; never put aside
        let k = Kept::of(&s, &[3, 7], None).unwrap();
        assert!(k.bars);
        let back: Kept = serde_json::from_str(&serde_json::to_string(&k).unwrap()).unwrap();
        assert!(back.split(|i| [Some(30), Some(70)].get(i).copied().flatten(), LOOK).unwrap().bars);
        let ids = |i: usize| [Some(30), Some(70)].get(i).copied().flatten();
        assert_eq!(Kept { shown: Some(1), ..k }.aside(ids, &[], LOOK), None);
        let one = Kept::of(&Split::new(Dir::Right, 7, LOOK), &[3, 7], None).unwrap();
        assert!(!serde_json::to_string(&one).unwrap().contains("bars"));
    }

    #[test]
    fn the_panes_open_as_they_were() {
        let id = |v: &[(u64, u8)]| v.iter().map(|&(i, s)| (i, Some(s))).collect::<Vec<_>>();
        // never open before: the tab shown stays in the first pane, the keyboard goes to the second (an empty tab)
        let s = panes_beside(3, None, LOOK);
        assert_eq!((s.other, s.second, s.bars, s.dir, s.share), (3, true, true, Dir::Right, 0.5));
        // closed with the keyboard on 4, in the second pane, 2 in the first: all of it back, whichever tab is shown now
        let wide = Look { wrap: true, zoom: 1.5 };
        let split = Split { dir: Dir::Down, share: 0.3, second: true, looks: [LOOK, wide], ..Split::bars(Dir::Right, 2, LOOK) };
        let was = Aside { split, shown: 4, place: None };
        let kept = Some(was);
        let tabs = id(&[(1, 0), (2, 0), (3, 1), (4, 1)]);
        let (sides, s) = panes_open(&tabs, 4, was).unwrap();
        assert_eq!((sides, s), (vec![0, 0, 1, 1], split));
        // (3 shown since: its pane shows it; the other one what it showed)
        let (_, s) = panes_open(&tabs, 3, was).unwrap();
        assert_eq!((s.other, s.second), (2, true));
        let (_, s) = panes_open(&tabs, 1, was).unwrap();
        assert_eq!((s.other, s.second, s.share, s.looks), (4, false, 0.3, [LOOK, wide]));
        // a new tab: in the pane that had the keyboard; what the other pane showed closed since: its first tab
        let (sides, s) = panes_open(&[(1, Some(0)), (3, Some(1)), (9, None)], 9, was).unwrap();
        assert_eq!((sides, s.other, s.second), (vec![0, 1, 1], 1, true));
        // all on one side by now: an empty tab in the other, as if never open, but their direction and sizes
        assert!(panes_open(&id(&[(3, 1), (4, 1)]), 4, was).is_none() && panes_open(&id(&[(3, 0)]), 3, was).is_none());
        let s = panes_beside(4, Some(split), LOOK);
        assert_eq!((s.other, s.second, s.bars, s.dir, s.share), (4, true, true, Dir::Down, 0.3));
        // a tab dragged onto a half of the text
        let r = (10.0, 20.0, 200.0, 100.0);
        assert_eq!([(20.0, 119.0), (109.0, 21.0), (110.0, 21.0)].map(|(x, y)| half_at(r, Dir::Right, x, y)), [0, 0, 1]);
        assert_eq!([(20.0, 119.0), (209.0, 21.0)].map(|(x, y)| half_at(r, Dir::Down, x, y)), [1, 0]);
        assert_eq!((half(r, Dir::Right, 1), half(r, Dir::Down, 1)), ((110.0, 20.0, 100.0, 100.0), (10.0, 70.0, 200.0, 50.0)));
        // swapping the sides, twice: as it was
        let mut s = split;
        s.swap_sides();
        assert_eq!((s.second, s.share, s.looks, s.other), (false, 0.7, [wide, LOOK], 2));
        s.swap_sides();
        assert!(s.second && (s.share - 0.3).abs() < 1e-9 && s.looks == split.looks);
        // the session keeps them: the two tabs they showed, and that they're two panes
        let k = Kept::of_aside(&was, &[1, 2, 3, 4], None).unwrap();
        let k: Kept = serde_json::from_str(&serde_json::to_string(&k).unwrap()).unwrap();
        let ids = |i: usize| [1, 2, 3, 4].get(i).copied();
        assert_eq!(k.panes(ids, LOOK), kept);
        assert_eq!(k.aside(ids, &[], LOOK), None);
        assert_eq!(k.panes(|i| (i != 3).then_some(1 + i as u64), LOOK), None);
        // (a tab they showed closed since, or one the session doesn't keep: the first one there stands in)
        let order = [(1, 0), (2, 0), (3, 1), (4, 1)];
        assert_eq!(kept_panes(&was, &order, &[1, 2, 3, 4]).unwrap().panes(ids, LOOK), kept);
        let k = kept_panes(&was, &order[..3], &[1, 3]).unwrap();
        assert_eq!((k.shown, k.other, k.bars), (Some(1), 0, true));
        assert!(kept_panes(&was, &order, &[1, 2]).is_none());
        // results beside where the search was made, or not
        assert_eq!([(0, false, false), (0, true, false), (1, true, false), (1, true, true)].map(|(f, a, l)| results_side(f, a, l)), [0, 1, 0, 1]);
    }

    #[test]
    fn showing_closing_and_swapping_tabs() {
        let all = |_| true;
        // tab 1 in both views, the keyboard in the second
        let mut s = Split::new(Dir::Right, 1, LOOK);
        assert_eq!(s.on_show(1, 1, false), Show::Same);
        // another tab: shown alone, the split waits; a tab of results goes into the view, tab 1 kept for later
        assert_eq!(s.on_show(1, 2, false), Show::Aside);
        assert_eq!(s.on_show(1, 2, true), Show::Into { park: true });
        s.results_in(1, 2);
        assert_eq!(s.back, Some(Back { tab: 2, was: 1 }));
        // (tab 2 shown with the keyboard; the other view keeps tab 1)
        assert_eq!(s.on_show(2, 3, false), Show::Aside);
        assert_eq!(s.on_show(2, 3, true), Show::Into { park: false });
        assert_eq!(s.on_show(2, 1, false), Show::ToOther);
        // closing the tab of results: tab 1 in both views again, the split stays
        assert_eq!(s.on_close(2, 2, all), Close::Back { was: 1, keyboard: true, twin: true });
        // (unless tab 1 closed meanwhile: then as without it)
        assert_eq!(s.on_close(2, 2, |id| id != 1), Close::EndsShowing(1));
        // results in place of results: the first tab comes back
        let mut r = s;
        r.results_in(2, 5);
        assert_eq!(r.back, Some(Back { tab: 5, was: 1 }));
        // the keyboard goes to the other view: the tab of results is there, and still stands in for tab 1
        assert_eq!(s.swap(2), 1);
        assert_eq!((s.other, s.second), (2, false));
        assert_eq!(s.on_close(1, 2, all), Close::Back { was: 1, keyboard: false, twin: true });
        let mut c = s;
        c.closed_back(1, false);
        assert_eq!((c.other, c.back), (1, None));
        // the one tab in both views: they change places
        let mut t = Split::new(Dir::Down, 4, LOOK);
        assert_eq!(t.swap(4), 4);
        assert_eq!((t.other, t.second), (4, false));
        // closing: a tab neither view shows; the other view's; the keyboard view's; the one in both
        s.back = None;
        assert_eq!(s.on_close(1, 7, all), Close::Stays);
        assert_eq!(s.on_close(1, 2, all), Close::Ends);
        assert_eq!(s.on_close(1, 1, all), Close::EndsShowing(2));
        assert_eq!(t.on_close(4, 4, all), Close::Ends);
        // Ctrl+W closes the view only when both show the tab
        assert!(t.closes_view(4) && !s.closes_view(1));
        // a fresh window's blank tab gave way to a file: the split shows the file
        let mut u = Split::new(Dir::Right, 9, LOOK);
        u.replaced(9, 10);
        assert_eq!(u.other, 10);
        u.replaced(9, 11);
        assert_eq!(u.other, 10);
    }

    #[test]
    fn a_split_waits_aside_for_its_tabs() {
        // tabs 1 (the keyboard's) and 2 side by side, put aside while tab 3 is shown
        let mut s = Split::new(Dir::Right, 2, LOOK);
        s.second = false;
        let a = Aside { split: s, shown: 1, place: None };
        let asides = [Aside { split: Split::new(Dir::Down, 8, LOOK), shown: 8, place: None }, a];
        assert_eq!(aside_of(&asides, 3), None);
        assert_eq!(aside_of(&asides, 2), Some(1));
        assert_eq!(asides[0].twin(), Some(8));
        assert_eq!(a.twin(), None);
        // tab 1 shown again: as it was; tab 2: the keyboard in its view
        assert_eq!(a.back_with(1), s);
        let b = a.back_with(2);
        assert_eq!((b.other, b.second), (1, true));
        // closing one of its tabs while it waits
        let all = |_| true;
        assert_eq!(a.on_close(2, all), Close::Ends);
        assert_eq!(a.on_close(1, all), Close::EndsShowing(2));
        assert_eq!(a.on_close(5, all), Close::Stays);
        let mut r = a;
        r.split.results_in(1, 6);
        r.shown = 6;
        assert_eq!(r.on_close(6, all), Close::Back { was: 1, keyboard: true, twin: false });
        r.closed_back(1, true);
        assert_eq!((r.shown, r.split.back), (1, None));
    }

    #[test]
    fn a_session_keeps_the_views_whose_tabs_it_does_not() {
        // tab bars 1, 2, 3 | 4, 5; the keyboard on 2 (results), the other view on 5 (matching lines): their neighbors
        let tabs = [(1, 0), (2, 0), (3, 0), (4, 1), (5, 1)];
        let s = Split::bars(Dir::Right, 5, LOOK);
        let (k, shown) = kept_views(&s, 2, &tabs, &[1, 3, 4]).unwrap();
        assert_eq!((k.other, k.second, k.bars, shown), (4, false, true, 3));
        // (both kept: as it is; a bar with none kept: no split)
        assert_eq!(kept_views(&s, 2, &tabs, &[1, 2, 5]), Some((s, 2)));
        assert_eq!(kept_views(&s, 2, &tabs, &[1, 2, 3]), None);
        // results in the keyboard's view in place of tab 1, beside tab 7: tab 1 again
        let mut s = Split::new(Dir::Right, 7, LOOK);
        s.results_in(1, 9);
        let tabs = [(1, 0), (7, 0), (9, 0)];
        assert_eq!(kept_views(&s, 9, &tabs, &[1, 7]).map(|(k, t)| (k.other, k.second, t)), Some((7, true, 1)));
        // in place of the tab both views showed: both show it, the keyboard where its first view is (the other one)
        let mut s = Split::new(Dir::Right, 1, LOOK);
        s.results_in(1, 9);
        assert_eq!(kept_views(&s, 9, &tabs, &[1, 7]).map(|(k, t)| (k.other, k.second, t)), Some((1, false, 1)));
        // (in the other view, the keyboard on the tab they stood in for: as it is)
        s.swap(9);
        assert_eq!(kept_views(&s, 1, &tabs, &[1, 7]).map(|(k, t)| (k.other, k.second, t)), Some((1, false, 1)));
        // (nothing to go back to, one tab bar: no split)
        assert_eq!(kept_views(&Split::new(Dir::Right, 7, LOOK), 9, &tabs, &[1, 7]), None);
    }

    #[test]
    fn a_pair_from_0_25_gets_a_bar_each() {
        // the keyboard in the second view on tab 3, tab 7 in the first: 3 goes into the second bar
        let s = Split { share: 0.3, ..Split::new(Dir::Down, 7, LOOK) };
        assert_eq!(s.pair_to_bars(3), Some((Split { bars: true, ..s }, 3)));
        // ... in the first: tab 7 does
        let s = Split { second: false, ..s };
        assert_eq!(s.pair_to_bars(3), Some((Split { bars: true, ..s }, 7)));
        // (one file in both views, or bars already: as they are)
        assert_eq!(s.pair_to_bars(7), None);
        assert_eq!(Split::bars(Dir::Right, 7, LOOK).pair_to_bars(3), None);
    }

    #[test]
    fn two_bars_meet_where_the_views_do() {
        assert_eq!(bars_meet(0.0, 1000.0, 503.0, [150.0, 330.0]), 503.0);
        // a narrow view: its bar keeps what it needs
        assert_eq!(bars_meet(0.0, 1000.0, 103.0, [150.0, 330.0]), 150.0);
        assert_eq!(bars_meet(10.0, 1000.0, 903.0, [150.0, 330.0]), 680.0);
        // no room for both
        assert_eq!(bars_meet(0.0, 400.0, 50.0, [200.0, 300.0]), 160.0);
    }

    #[test]
    fn bigger_is_the_view_with_the_keyboard() {
        let mut s = Split::new(Dir::Right, 1, LOOK);
        s.grow(true);
        assert!((s.share - 0.45).abs() < 1e-9);
        s.second = false;
        s.grow(true);
        s.grow(true);
        assert!((s.share - 0.55).abs() < 1e-9);
        for _ in 0..20 {
            s.grow(false);
        }
        assert_eq!(s.share, MIN_SHARE);
    }

    #[test]
    fn a_kept_split_comes_back_only_when_it_can() {
        let (anchor, caret, top, shown) = (0, 0, 0, None);
        let k = Kept { looks: None, down: true, share: 2.0, other: 1, second: false, anchor, caret, top, shown, bars: false };
        let s = k.split(|i| [Some(10), Some(11)].get(i).copied().flatten(), LOOK).unwrap();
        assert_eq!((s.dir, s.share, s.other, s.second), (Dir::Down, 1.0 - MIN_SHARE, 11, false));
        // (its tab didn't come back)
        assert_eq!(k.split(|i| [Some(10), None].get(i).copied().flatten(), LOOK), None);
        let k: Kept = serde_json::from_str(r#"{"down":false,"share":0.3,"other":0,"second":true}"#).unwrap();
        assert_eq!(k.split(|_| Some(5), LOOK).map(|s| (s.dir, s.other)), Some((Dir::Right, 5)));
        // kept by the other view's tab's place among the tabs kept, with its second view's place
        let s = Split { dir: Dir::Right, share: 0.4, other: 7, second: true, back: None, looks: [LOOK; 2], bars: false };
        assert_eq!(Kept::of(&s, &[3, 7], Some((1, 2, 3))).map(|k| (k.other, k.caret, k.top)), Some((1, 2, 3)));
        assert_eq!(Kept::of(&s, &[3], None), None);
        // (a split shown keeps no `shown`: 0.24 reads the file as it always did)
        let json = serde_json::to_string(&Kept::of(&s, &[3, 7], None).unwrap()).unwrap();
        assert!(!json.contains("shown"), "{json}");
        // put aside: both tabs by their places; one in both views brings its second view's place
        let a = Aside { split: Split::new(Dir::Down, 7, LOOK), shown: 7, place: None };
        let k = Kept::of_aside(&a, &[3, 7], Some((4, 5, 6))).unwrap();
        assert_eq!((k.other, k.shown, k.caret), (1, Some(1), 5));
        let back = k.aside(|i| [Some(30), Some(70)].get(i).copied().flatten(), &[], LOOK).unwrap();
        assert_eq!((back.shown, back.split.other, back.place), (70, 70, Some((4, 5, 6))));
        // (not when a tab is in another split already, nor without `shown`)
        assert_eq!(k.aside(|i| [Some(30), Some(70)].get(i).copied().flatten(), &[back], LOOK), None);
        assert_eq!(Kept { shown: None, ..k }.aside(|_| Some(1), &[], LOOK), None);
    }

    #[test]
    fn each_view_keeps_its_wrap_and_zoom() {
        // both views start with the settings'; the one with the keyboard (the second, right) is the one changed
        let mut s = Split::new(Dir::Right, 1, LOOK);
        assert_eq!((s.look(false), s.look(true)), (LOOK, LOOK));
        s.look_mut(false).wrap = true;
        s.look_mut(true).zoom = 0.6;
        assert_eq!(s.looks, [Look { wrap: false, zoom: 0.6 }, Look { wrap: true, zoom: 1.0 }]);
        // the keyboard goes to the other view: each view keeps its own
        s.swap(1);
        assert_eq!((s.look(false), s.look(true)), (Look { wrap: false, zoom: 0.6 }, Look { wrap: true, zoom: 1.0 }));
        // put aside and back with the other tab: still each view's
        let mut t = Split::new(Dir::Down, 2, LOOK);
        t.looks[1].wrap = true;
        let a = Aside { split: t, shown: 1, place: None };
        let b = a.back_with(2);
        // (the keyboard in the first view now: the second, wrapped, is the other one)
        assert!(!b.second && !b.look(false).wrap && b.look(true).wrap);
        // two tab bars: both the settings'
        let w = Look { wrap: true, zoom: 1.5 };
        assert_eq!(Split::bars(Dir::Right, 7, w).looks, [w; 2]);
        // the session keeps them; a split kept without them (0.25) or with ones that can't be read shows the settings'
        let k = Kept::of(&s, &[1], None).unwrap();
        let back: Kept = serde_json::from_str(&serde_json::to_string(&k).unwrap()).unwrap();
        assert_eq!(back.split(|_| Some(1), LOOK).unwrap().looks, s.looks);
        let old: Kept = serde_json::from_str(r#"{"down":false,"share":0.3,"other":0,"second":true}"#).unwrap();
        assert_eq!(old.split(|_| Some(5), w).unwrap().looks, [w; 2]);
        let bad: Kept = serde_json::from_str(r#"{"looks":[1,"x"],"down":false,"share":0.3,"other":0,"second":true}"#).unwrap();
        assert_eq!(bad.split(|_| Some(5), w).unwrap().looks, [w; 2]);
        // (a zoom past the limits is brought back between them)
        let far = r#"{"looks":[{"wrap":true,"zoom":40.0},{"wrap":false,"zoom":0.01}],"down":false,"share":0.3,"other":0,"second":true}"#;
        let far: Kept = serde_json::from_str(far).unwrap();
        let l = far.split(|_| Some(5), LOOK).unwrap().looks;
        assert_eq!((l[0].zoom, l[1].zoom, l[0].wrap), (5.0, 0.5, true));
    }
}
