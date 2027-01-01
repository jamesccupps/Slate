//! View → Split on Windows (discussion #27; what both apps share is `crate::split`). The view with the keyboard is
//! the tab shown's own view in `r_edit`, as without a split; the other view shows `Split::other` in `r_other`: another
//! tab's view, or the tab shown's second view (`Tab::view2`). A split put aside (`App::split_asides`) keeps its tabs'
//! views as they were, a tab in both views its second one too. Two files side by side have a tab bar each
//! (`Split::bars`): each tab is in one (`Tab::side`), the tabs of bar 0 first in `tabs`.

use super::app::App;
use super::editor::{Ctx, View};
use crate::split::{Aside, Close, Dir, Look, Show, Split};

impl App {
    /// View → Split right / Split down: the tab shown in two views, the keyboard in the new one (right or below).
    /// Split already: the views go that way; split that way already (the menu item checked, Ctrl+\ again): the other
    /// view closes. With two panes, neither: it says how (two files are shown; a split is one file twice).
    pub fn split_view(&mut self, dir: Dir) {
        if self.bars() {
            return self.flash(crate::split::SPLIT_IN_PANES, false);
        }
        match self.split.as_mut() {
            Some(s) if s.dir == dir => return self.close_other_view(),
            Some(s) => s.dir = dir,
            None => {
                let tab = &mut self.tabs[self.active];
                tab.view.drag = None;
                tab.view2 = Some(tab.view.twin());
                self.split = Some(Split::new(dir, tab.id, Look::of(&self.settings)));
            }
        }
        self.views_changed();
    }

    fn views_changed(&mut self) {
        self.layout();
        self.reveal_active_tab();
        self.restart_caret();
        self.session_dirty = true;
        self.invalidate();
    }

    /// A tab bar for each view (two files side by side: `Split::bars`).
    pub fn bars(&self) -> bool {
        self.split.is_some_and(|s| s.bars)
    }

    /// The tabs of tab bar `side` (0: the first view's, left or top): all of them without a tab bar for each view,
    /// in bar 0. The tabs of bar 0 come first.
    pub fn bar_tabs(&self, side: usize) -> std::ops::Range<usize> {
        let n = self.tabs.len();
        let first = if self.bars() { self.tabs.iter().take_while(|t| t.side == 0).count() } else { n };
        if side == 0 { 0..first } else { first..n }
    }

    /// The tab tab bar `side`'s view shows: the active tab (the view with the keyboard), or the other view's.
    pub fn bar_shown(&self, side: usize) -> Option<usize> {
        match self.split.filter(|s| s.bars) {
            Some(s) if s.side() as usize != side => self.tabs.iter().position(|t| t.id == s.other),
            _ if side == 0 || self.bars() => Some(self.active),
            _ => None,
        }
    }

    /// The bar a new tab goes into: the one with the keyboard (0 without a tab bar for each view).
    pub fn new_tab_side(&self) -> u8 {
        self.split.filter(|s| s.bars).map_or(0, |s| s.side())
    }

    /// Where a new tab of bar `side` goes in `tabs`: at the end of its bar.
    pub fn new_tab_at(&self, side: u8) -> usize {
        if side == 0 { self.bar_tabs(0).end } else { self.tabs.len() }
    }

    /// The tab bars are one again (the split ended, or became one file in both views): every tab in bar 0.
    pub fn bars_end(&mut self) {
        for t in &mut self.tabs {
            t.side = 0;
        }
    }

    /// The two panes `s`, the one with the keyboard showing `shown`, are about to close: what they showed and where
    /// every tab was is kept, for `open_panes`.
    fn keep_panes(&mut self, s: &Split, shown: u64) {
        if !s.bars {
            return;
        }
        for t in &mut self.tabs {
            t.pane = Some(t.side);
        }
        self.panes_kept = Some(Aside { split: Split { back: None, ..*s }, shown, place: None });
    }

    /// The two panes are open: nothing kept from when they closed counts any more.
    fn forget_panes(&mut self) {
        self.panes_kept = None;
        for t in &mut self.tabs {
            t.pane = None;
        }
    }

    /// View → Split view → Two panes (Ctrl+Shift+\): open, as they were when they closed, or closed (all the tabs in one
    /// bar again, the tab shown staying).
    pub fn two_panes(&mut self) {
        if self.bars() { self.close_other_view() } else { self.open_panes(None) }
    }

    /// View → Split view → Side by side, One above the other: the panes that way, opened if they aren't.
    pub fn panes_way(&mut self, dir: Dir) {
        match self.split.as_mut().filter(|s| s.bars) {
            Some(s) => {
                s.dir = dir;
                self.views_changed();
            }
            None => self.open_panes(Some(dir)),
        }
    }

    /// The two panes open: as they were when they closed, the tab shown keeping the keyboard
    /// (`crate::split::panes_open`); with nothing to put back, every tab stays in the first and an empty one opens in
    /// the second, with the keyboard (`panes_beside`; it goes once its pane shows another tab: `tidy_blank`). One file
    /// split in two gives way to them (the panes its size, if they were never open).
    fn open_panes(&mut self, dir: Option<Dir>) {
        let look = Look::of(&self.settings);
        let had = self.split;
        self.close_other_view();
        self.asides_end();
        self.tab_mut().view.drag = None;
        let mut now = self.tab().id;
        let tabs: Vec<(u64, Option<u8>)> = self.tabs.iter().map(|t| (t.id, t.pane)).collect();
        let (sides, mut s) = match self.panes_kept.and_then(|k| crate::split::panes_open(&tabs, now, k)) {
            Some(back) => back,
            None => {
                let s = crate::split::panes_beside(now, self.panes_kept.map(|k| k.split).or(had), look);
                self.new_untitled();
                now = self.tab().id;
                self.split_blank = Some(now);
                (self.tabs.iter().map(|t| (t.id == now) as u8).collect(), s)
            }
        };
        s.dir = dir.unwrap_or(s.dir);
        for (t, side) in self.tabs.iter_mut().zip(sides) {
            t.side = side;
        }
        // (the tabs in their bars' order, bar 0's first, each bar's as they were)
        self.tabs.sort_by_key(|t| t.side);
        self.active = self.tabs.iter().position(|t| t.id == now).unwrap_or(0);
        self.split = Some(s);
        self.forget_panes();
        self.flash = None;
        self.views_changed();
    }

    /// Which way two panes lie, or would: as they or the split do, or did last.
    pub fn panes_dir(&self) -> Dir {
        self.split.or(self.panes_kept.map(|k| k.split)).map_or(Dir::Right, |s| s.dir)
    }

    /// The empty tab two panes opened with, untouched: it goes once its pane shows another tab (read: one still being
    /// opened may yet fail), or once the panes are closed. After everything else a message did (`drain_pending`), as
    /// the places of the tabs after it change.
    pub fn tidy_blank(&mut self) {
        let Some(id) = self.split_blank else { return };
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else {
            self.split_blank = None;
            return;
        };
        if !self.tabs[i].is_blank() {
            // (typed in, or given a file: a tab like any other; still empty and busy for a moment, a search in it: later)
            if !self.tabs[i].busy() {
                self.split_blank = None;
            }
            return;
        }
        let shown = if self.bars() { self.bar_shown(self.tabs[i].side as usize) } else { Some(self.active) };
        if shown == Some(i) || self.tab_drag.is_some() || shown.is_some_and(|k| self.tabs[k].load_job.is_some()) {
            // (closed with the keyboard in it: it's the user's from now on)
            if !self.bars() {
                self.split_blank = None;
            }
            return;
        }
        self.split_blank = None;
        let said = self.flash.take();
        self.remove_tab(i);
        self.flash = said;
    }

    /// The panes about to close with the keyboard in the empty tab they opened with: it goes to the other one's first,
    /// so that the file there stays shown, and the empty one goes.
    fn leave_blank(&mut self) {
        if self.bars() && self.split_blank == Some(self.tab().id) && self.tab().is_blank() {
            self.focus_other_view();
        }
    }

    /// A tab dragged and let go: into the other pane, or onto a half of the text, two panes opening with it there and
    /// the tab shown before in the other.
    pub fn drop_tab(&mut self, i: usize, d: crate::split::TabDrop) {
        let (bars, from) = (self.bars(), self.tab_from.take());
        self.move_tab(i, d.at, from);
        // (they open with the tab moved in the second)
        if !bars && d.to == 0 && self.bars() {
            self.swap_panes();
        }
    }

    /// View → Split view → Swap sides: each pane on the other side, with its tabs, size, word wrap and zoom.
    pub fn swap_panes(&mut self) {
        let Some(s) = self.split.as_mut().filter(|s| s.bars) else {
            return self.flash(crate::split::ONE_PANE, false);
        };
        s.swap_sides();
        let now = self.tab().id;
        for t in &mut self.tabs {
            t.side = 1 - t.side.min(1);
        }
        self.tabs.sort_by_key(|t| t.side);
        self.active = self.tabs.iter().position(|t| t.id == now).unwrap_or(0);
        self.tab_scrolls.swap(0, 1);
        self.views_changed();
    }

    /// The pane a tab of results or matching lines made from tab `i` goes into (`crate::split::results_side`).
    pub fn results_side(&self, i: usize) -> u8 {
        let t = &self.tabs[i];
        let listed = t.results.is_some() || t.filter.is_some();
        crate::split::results_side(t.side, self.bars() && self.settings.results_other_pane, listed)
    }

    /// A tab's menu → Move to the other pane (or a tab dragged into the other bar, at `at` there: None, at its end):
    /// tab `i` into the other tab bar, shown in that view with the keyboard; the view it was in shows its neighbor.
    /// Without a tab bar for each view, they start: the tab in one of its own over a second view (right, or as the
    /// split was), the others in the first. The last tab of a bar moved: the bars end, all in one again.
    pub fn move_to_other_view(&mut self, i: usize, at: Option<usize>) {
        self.move_tab(i, at, None);
    }

    /// `move_to_other_view`; `from`: the tab the view it leaves shows then, if it's there (else its neighbor).
    fn move_tab(&mut self, i: usize, at: Option<usize>, from: Option<u64>) {
        if i >= self.tabs.len() || self.tabs.len() < 2 {
            return;
        }
        let id = self.tabs[i].id;
        let from_tab = |order: &[(u64, u8)], side: u8| from.filter(|&f| f != id && order.contains(&(f, side)));
        let Some(s) = self.split.filter(|s| s.bars) else {
            // (the bars start: the view with the keyboard keeps its tab, or shows the neighbor of the one moving; a
            // split's views keep their sizes, word wrap and zoom)
            let had = self.split;
            let stays = if i == self.active {
                let order: Vec<(u64, u8)> = self.tabs.iter().map(|t| (t.id, 0)).collect();
                from_tab(&order, 0).or_else(|| crate::split::neighbor(order, 0, id))
            } else {
                Some(self.tabs[self.active].id)
            };
            let Some(stays) = stays else { return };
            let dir = self.panes_dir();
            self.split_place_now();
            self.close_other_view();
            self.asides_end();
            self.tabs[self.active].view.drag = None;
            let tab = self.tabs.remove(i);
            self.tabs.push(tab);
            self.bars_end();
            if let Some(t) = self.tabs.last_mut() {
                t.side = 1;
            }
            self.active = self.tabs.iter().position(|t| t.id == stays).unwrap_or(0);
            self.forget_panes();
            let new = Split::bars(dir, id, Look::of(&self.settings));
            self.split = Some(had.map_or(new, |s| Split { share: s.share, looks: s.looks, ..new }));
            self.focus_other_view();
            return;
        };
        let side = self.tabs[i].side;
        let to = 1 - side;
        let order: Vec<(u64, u8)> = self.tabs.iter().map(|t| (t.id, t.side)).collect();
        let shown = self.tabs[self.active].id;
        // (what each view shows then: the one it moves into, this tab; the one it leaves, its neighbor if it showed it)
        let (mut kb, mut other) = (shown, s.other);
        let Some(next) = from_tab(&order, side).or_else(|| crate::split::neighbor(order, side, id)) else {
            // (the last of its bar: one bar again, this tab shown)
            self.keep_panes(&s, shown);
            self.split = None;
            self.split_place = None;
            self.bars_end();
            if let Some(k) = self.tabs.iter().position(|t| t.id == id) {
                self.show_tab(k);
            }
            self.views_changed();
            return;
        };
        if kb == id {
            kb = next;
        }
        if other == id {
            other = next;
        }
        if s.side() == side {
            // (the keyboard goes along: the view it leaves is the other one then)
            other = kb;
        }
        let mut tab = self.tabs.remove(i);
        tab.view.drag = None;
        tab.side = to;
        // (dragged into the other bar: where it was let go, counted before it left its own; else at its end)
        let range = self.bar_tabs(to as usize);
        let at = at.map(|a| if a > i { a - 1 } else { a }).map_or(range.end, |a| a.clamp(range.start, range.end));
        self.tabs.insert(at, tab);
        if let Some(sp) = self.split.as_mut() {
            sp.second = to == 1;
            sp.other = other;
        }
        self.active = at;
        self.flash = None;
        self.views_changed();
    }

    /// The tabs in `ids` have no second view any more (their split ended).
    fn drop_views(&mut self, ids: &[u64]) {
        for t in self.tabs.iter_mut().filter(|t| ids.contains(&t.id)) {
            t.view2 = None;
        }
    }

    /// A tab bar for each view starts: every tab is in one of them from then on, so the splits put aside end.
    fn asides_end(&mut self) {
        for a in std::mem::take(&mut self.split_asides) {
            self.drop_views(&Self::split_tabs(&a.split, a.shown));
        }
    }

    /// The tabs a split shows (`shown` with the keyboard), and the one a tab of results stands in for.
    fn split_tabs(s: &Split, shown: u64) -> [u64; 3] {
        [shown, s.other, s.back.map_or(shown, |b| b.was)]
    }

    /// F6, or a press in the other view: the keyboard goes there (its tab bar's tabs with it, with a tab bar for each
    /// view: new tabs go there).
    pub fn focus_other_view(&mut self) {
        if self.split.is_none() {
            return;
        }
        // (an input method's composition is typed where it was, as a click does, before the keyboard leaves)
        if self.ime_finish() {
            super::ime::cancel(self.hwnd);
        }
        // (a place kept for the second view: there now if its text is, else forgotten, as the views change places)
        self.split_place_now();
        self.split_place = None;
        let shown = self.tabs[self.active].id;
        let Some(now) = self.split.as_mut().map(|s| s.swap(shown)) else { return };
        if now == shown {
            let tab = &mut self.tabs[self.active];
            tab.view.drag = None;
            tab.swap_views();
        } else if let Some(i) = self.tabs.iter().position(|t| t.id == now) {
            self.show_tab(i);
        }
        self.views_changed();
    }

    /// View → Split → Close this view (Ctrl+W while both views show the tab): the view with the keyboard closes, the
    /// other one has it then. Its tab stays open. View → Panes → Close this pane: all the tabs in one bar, the other
    /// pane's shown.
    pub fn close_view(&mut self) {
        self.split_place_now();
        self.split_place = None;
        let Some(s) = self.split.take() else { return };
        let shown = self.tabs[self.active].id;
        self.keep_panes(&s, shown);
        if s.other == shown {
            self.tabs[self.active].keep_view2();
        } else if let Some(i) = self.tabs.iter().position(|t| t.id == s.other) {
            self.show_tab(i);
        }
        self.drop_views(&Self::split_tabs(&s, shown));
        self.bars_end();
        self.views_changed();
    }

    /// What Ctrl+W (File → Close tab) does now: close the view with the keyboard, when both views show its tab.
    pub fn ctrl_w_closes_view(&self) -> bool {
        self.split.is_some_and(|s| s.closes_view(self.tabs[self.active].id))
    }

    /// Tab `old` gave way to `new` (a fresh window's blank tab, a file opened into it): the split shows `new`.
    pub fn split_replaced(&mut self, old: u64, new: u64) {
        if let Some(s) = self.split.as_mut() {
            s.replaced(old, new);
        }
    }

    /// View → Split → Close the other view: only the view with the keyboard stays. View → Panes → Close the other pane:
    /// one bar again, with all their tabs.
    pub fn close_other_view(&mut self) {
        self.leave_blank();
        self.split_place = None;
        if let Some(s) = self.split.take() {
            let shown = self.tabs[self.active].id;
            self.keep_panes(&s, shown);
            self.drop_views(&Self::split_tabs(&s, shown));
            self.bars_end();
            self.views_changed();
        }
    }

    /// View → Split → Make this view bigger / smaller.
    pub fn grow_view(&mut self, bigger: bool) {
        if let Some(s) = self.split.as_mut() {
            s.grow(bigger);
            self.views_changed();
        }
    }

    /// A tab's menu → Show beside → a tab: the tab shown (the one the menu is for), with the keyboard, beside tab
    /// `beside`, each in a tab bar of its own (`Split::bars`): `beside` moves into the other bar (or a new one, over a
    /// second view) unless it's there already, and that view shows it.
    pub fn show_beside(&mut self, beside: u64) {
        let shown = self.tabs[self.active].id;
        let Some(b) = self.tabs.iter().position(|t| t.id == beside) else { return };
        if beside == shown || self.split.is_some_and(|s| s.bars && s.other == beside) {
            return;
        }
        if self.bars() && self.tabs[b].side != self.tabs[self.active].side {
            // (in the other bar already: shown in its view)
            if let Some(s) = self.split.as_mut() {
                s.other = beside;
            }
            self.views_changed();
            return;
        }
        // (into the other bar, the keyboard staying with the tab shown)
        self.move_to_other_view(b, None);
        self.focus_other_view();
    }

    /// Tab `i` is shown in the view with the keyboard instead (a tab clicked, Ctrl+Tab, a file opened): the split
    /// waits aside (`crate::split::Show::Aside`), unless a tab of results goes into the view (`Into`); a tab the
    /// other view shows gets the keyboard there instead; a tab of a split put aside brings that split back. False:
    /// `show_tab(i)` follows (true: `i` is shown already).
    pub fn split_before_showing(&mut self, i: usize) -> bool {
        if i >= self.tabs.len() {
            return false;
        }
        let Some(s) = self.split else {
            self.split_bring_back(i);
            return false;
        };
        let (before, now) = (self.tabs[self.active].id, self.tabs[i].id);
        if s.bars {
            // (a tab bar for each view: shown in its bar's view, the split staying; the other bar's takes the keyboard
            // there)
            return match s.on_show_bars(before, now, self.tabs[i].side != s.side()) {
                Show::ToOther => {
                    self.focus_other_view();
                    if let Some(k) = self.tabs.iter().position(|t| t.id == now).filter(|&k| k != self.active) {
                        self.show_tab(k);
                    }
                    self.views_changed();
                    true
                }
                _ => false,
            };
        }
        let results = self.tabs[i].results.is_some() || self.tabs[i].filter.is_some();
        match s.on_show(before, now, results) {
            Show::Same | Show::Here => false,
            Show::ToOther => {
                self.focus_other_view();
                true
            }
            Show::Into { park } => {
                if park {
                    // (it showed this tab twice: the other view keeps it in its first view, and this view's place
                    // waits in its second for the tab of results to close)
                    self.split_place_now();
                    self.split_place = None;
                    self.tabs[self.active].view.drag = None;
                    self.tabs[self.active].swap_views();
                }
                if let Some(s) = self.split.as_mut() {
                    s.results_in(before, now);
                }
                false
            }
            Show::Aside => {
                // (a second view's place the session brought back, still waiting for its text: it waits aside too)
                self.split_place_now();
                let place = self.split_place.take().filter(|p| p.0 == s.other).map(|(_, a, c, t)| (a, c, t));
                self.tabs[self.active].view.drag = None;
                self.split = None;
                self.split_asides.push(Aside { split: s, shown: before, place });
                self.split_bring_back(i);
                self.views_changed();
                false
            }
        }
    }

    /// Tab `i` about to be shown, with no split shown: its split, if it waits aside, comes back.
    fn split_bring_back(&mut self, i: usize) {
        let id = self.tabs[i].id;
        let Some(k) = crate::split::aside_of(&self.split_asides, id) else { return };
        let a = self.split_asides.remove(k);
        self.split = Some(a.back_with(id));
        if let (Some((anchor, caret, top)), Some(t)) = (a.place, a.twin()) {
            self.split_place = Some((t, anchor, caret, top));
        }
        self.views_changed();
    }

    /// Tab `i` is about to close: the view showing it goes with it (when both show it, so does the split), unless it's
    /// a tab of results standing in for another, which that view shows again. The tab to show then, when it isn't the
    /// usual one, and whether to show it as it is (`show_tab`) rather than by the split's rules (`activate`).
    pub fn split_before_closing(&mut self, i: usize) -> Option<(u64, bool)> {
        let id = self.tabs[i].id;
        self.asides_closing(id);
        let s = self.split?;
        let shown = self.tabs[self.active].id;
        if s.bars {
            // (a tab bar for each view: its view shows its neighbor in that bar; the last of a bar ends the bars)
            let order: Vec<(u64, u8)> = self.tabs.iter().map(|t| (t.id, t.side)).collect();
            let next = crate::split::neighbor(order, self.tabs[i].side, id);
            let then = match s.on_close_bars(shown, id, next) {
                Close::Shows { keyboard: true, next } => return Some((next, true)),
                Close::Shows { keyboard: false, next } => {
                    if let Some(sp) = self.split.as_mut() {
                        sp.other = next;
                    }
                    return None;
                }
                Close::EndsShowing(other) => Some((other, true)),
                Close::Ends => None,
                _ => return None,
            };
            self.keep_panes(&s, shown);
            self.split = None;
            self.split_place = None;
            self.bars_end();
            return then;
        }
        let exists = |t: u64| self.tabs.iter().any(|x| x.id == t);
        let then = match s.on_close(shown, id, exists) {
            Close::Stays | Close::Shows { .. } => return None,
            Close::Ends => None,
            Close::EndsShowing(id) => Some((id, false)),
            Close::Back { was, keyboard, twin } => {
                self.split_place = None;
                self.views_back(was, keyboard, twin);
                if let Some(s) = self.split.as_mut() {
                    s.closed_back(was, keyboard);
                }
                return keyboard.then_some((was, true));
            }
        };
        self.split = None;
        self.split_place = None;
        self.drop_views(&Self::split_tabs(&s, shown));
        then
    }

    /// `Close::Back`: tab `was` shown again where a tab of results stood in for it; in both views again (`twin`), its
    /// place in that view is in its second view, kept there meanwhile (into the first when that's the view with the
    /// keyboard's).
    fn views_back(&mut self, was: u64, keyboard: bool, twin: bool) {
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == was) else { return };
        if !twin {
            t.view2 = None;
        } else if t.view2.is_none() {
            t.view2 = Some(t.view.twin());
        } else if keyboard {
            t.view.drag = None;
            t.swap_views();
        }
    }

    /// Tab `id` closing: the splits put aside that show it end, or show again the tab it stood in for.
    fn asides_closing(&mut self, id: u64) {
        let mut k = 0;
        while k < self.split_asides.len() {
            let a = self.split_asides[k];
            let exists = |t: u64| self.tabs.iter().any(|x| x.id == t);
            match a.on_close(id, exists) {
                Close::Stays | Close::Shows { .. } => k += 1,
                Close::Back { was, keyboard, twin } => {
                    self.views_back(was, keyboard, twin);
                    self.split_asides[k].closed_back(was, keyboard);
                    k += 1;
                }
                Close::Ends | Close::EndsShowing(_) => {
                    self.split_asides.remove(k);
                    self.drop_views(&Self::split_tabs(&a.split, a.shown));
                }
            }
        }
    }

    /// The split ends if the tab the other view showed is gone (closed some way that didn't ask
    /// `split_before_closing`); so do splits put aside whose tabs are.
    pub fn split_tidy(&mut self) {
        if let Some(s) = self.split {
            // (a tab bar for each view: also when either bar has none left, or a view shows a tab of the other)
            let bars_wrong = s.bars && {
                let side = |id: u64| self.tabs.iter().find(|t| t.id == id).map(|t| t.side);
                let shown = self.tabs.get(self.active).map(|t| t.side);
                shown != Some(s.side()) || side(s.other) != Some(1 - s.side()) || self.bar_tabs(0).is_empty()
            };
            if !self.tabs.iter().any(|t| t.id == s.other) || bars_wrong {
                let shown = self.tabs.get(self.active).map_or(s.other, |t| t.id);
                self.split = None;
                self.split_place = None;
                self.drop_views(&Self::split_tabs(&s, shown));
                self.bars_end();
            }
        }
        let gone = |a: &Aside, tabs: &[super::app::Tab]| {
            [a.shown, a.split.other].iter().any(|&id| !tabs.iter().any(|t| t.id == id))
        };
        while let Some(k) = self.split_asides.iter().position(|a| gone(a, &self.tabs)) {
            let a = self.split_asides.remove(k);
            self.drop_views(&Self::split_tabs(&a.split, a.shown));
        }
    }

    /// `f` with the other view and its geometry (the wheel over it scrolls it without giving it the keyboard).
    pub fn with_other_view<R>(&mut self, f: impl FnOnce(&mut View, &Ctx) -> R) -> Option<R> {
        let s = self.split?;
        let i = self.tabs.iter().position(|t| t.id == s.other)?;
        let twin = i == self.active;
        let tab = &mut self.tabs[i];
        let lines = tab.filter.as_ref().map(|f| f.map.last_source() + 1);
        let style = self.style2.as_ref().unwrap_or(&self.style);
        let geom = View::geometry(&tab.doc, style, self.r_other, lines, tab.lang);
        let line_map = tab.filter.as_ref().map(|f| &*f.map);
        let cx = Ctx { doc: &tab.doc, g: &self.g, style, theme: &self.theme, lang: tab.lang, geom, line_map };
        let view = if twin { tab.view2.as_mut()? } else { &mut tab.view };
        Some(f(view, &cx))
    }

    /// The split the session had (`split_kept`), back with the tabs; when both views showed one tab, its second view
    /// goes where it was once the text is there (`split_place`). The splits put aside come back with it.
    pub fn split_restore(&mut self) {
        self.split_asides = std::mem::take(&mut self.split_asides_kept);
        let Some((s, k)) = self.split_kept.take().filter(|(s, _)| self.tabs.iter().any(|t| t.id == s.other)) else {
            self.bars_end();
            // (the tab shown is alone: a split of its own waits no more)
            let shown = self.tabs[self.active].id;
            self.split_asides.retain(|a| !a.has(shown));
            return;
        };
        let shown = self.tabs[self.active].id;
        // (two files side by side since 0.25, which had one tab bar: a tab bar each now)
        let s = match s.pair_to_bars(shown) {
            Some((s, second)) => {
                for t in &mut self.tabs {
                    t.side = (t.id == second) as u8;
                }
                s
            }
            None => s,
        };
        if s.bars {
            // (the tabs in their bars' order, bar 0's first, as they were)
            self.tabs.sort_by_key(|t| t.side);
            self.active = self.tabs.iter().position(|t| t.id == shown).unwrap_or(0);
            self.forget_panes();
        } else {
            self.bars_end();
        }
        // (a tab is in one split at most; none waits aside with a tab bar for each view)
        self.split_asides.retain(|a| !s.bars && !a.has(shown) && !a.has(s.other));
        // (a tab bar for each view: the tabs' bars came back with them; the view with the keyboard on its tab's)
        let s = if s.bars { Split { second: self.tabs[self.active].side == 1, ..s } } else { s };
        if s.other == shown {
            self.split_place = Some((s.other, k.anchor, k.caret, k.top));
        }
        self.split = Some(s);
        self.layout();
    }

    /// The second view of the tab both views show, where the session had it, once that tab's text is there.
    pub fn split_place_now(&mut self) {
        let Some((id, anchor, caret, top)) = self.split_place else { return };
        // (no second view without a split)
        if self.split.is_none_or(|s| s.other != id) {
            self.split_place = None;
            return;
        }
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) else {
            self.split_place = None;
            return;
        };
        if t.text_coming().is_some() || t.load_job.is_some() || t.restore.is_some() || !t.doc.is_ready() {
            return;
        }
        self.split_place = None;
        let len = t.doc.len();
        if t.view2.is_none() {
            t.view2 = Some(t.view.twin());
        }
        // (the file may have changed since: never inside a character or a line break)
        let snap = |p: u64| crate::edit::char_start(&t.doc, p.min(len));
        let (anchor, caret, top) = (snap(anchor), snap(caret), crate::edit::top_kept(&t.doc, top));
        if let Some(v) = t.view2.as_mut() {
            v.sel = crate::core::document::Sel::new(anchor, caret);
            v.top = top;
        }
    }

    /// A press on the bar between the views: it's dragged; a double-click puts it in the middle.
    pub fn viewbar_down(&mut self, clicks: u32) {
        if clicks == 2 {
            if let Some(s) = self.split.as_mut() {
                s.share = 0.5;
            }
            self.views_changed();
        } else {
            self.viewbar_drag = true;
        }
    }

    /// The bar between the views dragged to (`x`, `y`).
    pub fn viewbar_drag_to(&mut self, x: f32, y: f32) {
        let Some(s) = self.split.as_mut() else { return };
        // (the room the two views and the bar share)
        let (a, b) = (self.r_edit, self.r_other);
        let (l, t) = (a.x.min(b.x), a.y.min(b.y));
        let room = (l as f64, t as f64, (a.right().max(b.right()) - l) as f64, (a.bottom().max(b.bottom()) - t) as f64);
        s.share = s.share_at(room, if s.dir == Dir::Right { x as f64 } else { y as f64 });
        self.layout();
        self.invalidate();
    }
}

impl App {
    /// View → Split this tab's items.
    pub fn split_items(&self) -> Vec<super::commands::Item> {
        use super::commands::{Cmd, Item, check, enabled};
        // (one file twice; two files are View → Split view: `pane_items`)
        let dir = self.split.filter(|s| !s.bars).map(|s| s.dir);
        let on = dir.is_some();
        vec![
            check(Cmd::Split(Dir::Right), "Split &right (side by side)", "Ctrl+\\", dir == Some(Dir::Right)),
            check(Cmd::Split(Dir::Down), "Split &down (one above the other)", "", dir == Some(Dir::Down)),
            Item::Sep,
            enabled(Cmd::OtherView, "&Switch to the other view", "F6", on),
            enabled(Cmd::GrowView(true), "Make this view &bigger", "Alt+=", on),
            enabled(Cmd::GrowView(false), "Make this view s&maller", "Alt+-", on),
            Item::Sep,
            enabled(Cmd::CloseView, "&Close this view", "Ctrl+W", on),
            enabled(Cmd::CloseOtherView, "Close the &other view", "", on),
        ]
    }

    /// View → Split view's items.
    pub fn pane_items(&self) -> Vec<super::commands::Item> {
        use super::commands::{Cmd, Item, check, enabled};
        let dir = self.split.filter(|s| s.bars).map(|s| s.dir);
        let on = dir.is_some();
        vec![
            check(Cmd::TwoPanes, "&Two panes", "Ctrl+Shift+\\", on),
            Item::Sep,
            check(Cmd::Panes(Dir::Right), "&Side by side", "", dir == Some(Dir::Right)),
            check(Cmd::Panes(Dir::Down), "One &above the other", "", dir == Some(Dir::Down)),
            enabled(Cmd::SwapPanes, "S&wap sides", "", on),
            Item::Sep,
            enabled(Cmd::OtherView, "Switch to the other &pane", "F6", on),
            enabled(Cmd::MoveToOtherView, "&Move this tab to the other pane", "", self.tabs.len() > 1),
            enabled(Cmd::GrowView(true), "Make this pane &bigger", "Alt+=", on),
            enabled(Cmd::GrowView(false), "Make this pane sma&ller", "Alt+-", on),
            Item::Sep,
            enabled(Cmd::CloseView, "&Close this pane", "", on),
            enabled(Cmd::CloseOtherView, "Close the &other pane", "", on),
        ]
    }
}
