//! View → Split on Linux (discussion #27; what both apps share is `crate::split`). The view with the keyboard is the
//! tab shown's own view, as without a split; the other view shows `Split::other`: another tab's view, or the tab
//! shown's second view (`Tab::view2`). Each view is a text area of its own (`Ui::area`), with its own scrollbars.
//! Many places show a tab by setting `active`: `split_follow` works out afterwards what that does to the split. A split
//! put aside (`App::split_asides`) keeps its tabs' views as they were, a tab in both views its second one too.

use super::app::App;
use super::view::{Ctx, Geom, View};
use crate::split::{Aside, Close, Dir, Look, Show, Split};

impl App {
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
    pub fn forget_panes(&mut self) {
        self.panes_kept = None;
        for t in &mut self.tabs {
            t.pane = None;
        }
    }

    /// View → Split view → Two panes (Ctrl+Shift+\): open, as they were when they closed, or closed (all the tabs in one
    /// bar again, the tab shown staying).
    pub fn two_panes(&mut self) {
        self.split_follow();
        if self.bars() { self.close_other_view() } else { self.open_panes(None) }
    }

    /// View → Split view → Side by side, One above the other: the panes that way, opened if they aren't.
    pub fn panes_way(&mut self, dir: Dir) {
        self.split_follow();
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
        self.split_place_now();
        self.close_other_view();
        self.asides_end();
        self.tabs[self.active].view.drag = None;
        let mut now = self.tabs[self.active].id;
        let tabs: Vec<(u64, Option<u8>)> = self.tabs.iter().map(|t| (t.id, t.pane)).collect();
        let (sides, mut s) = match self.panes_kept.and_then(|k| crate::split::panes_open(&tabs, now, k)) {
            Some(back) => back,
            None => {
                let s = crate::split::panes_beside(now, self.panes_kept.map(|k| k.split).or(had), look);
                self.new_untitled();
                now = self.tabs[self.active].id;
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
        self.split_shown = now;
        self.forget_panes();
        self.flash = None;
        self.views_changed();
    }

    /// Which way two panes lie, or would: as they or the split do, or did last.
    pub fn panes_dir(&self) -> Dir {
        self.split.or(self.panes_kept.map(|k| k.split)).map_or(Dir::Right, |s| s.dir)
    }

    /// Tab `i` is split (View → Split this tab: both views show it), now or when it's shown: which way.
    pub fn split_mark(&self, i: usize) -> Option<Dir> {
        let id = self.tabs.get(i)?.id;
        let now = self.split.filter(|s| !s.bars && s.other == id && self.tabs.get(self.active).is_some_and(|t| t.id == id));
        now.or_else(|| self.split_asides.iter().find(|a| a.twin() == Some(id)).map(|a| a.split)).map(|s| s.dir)
    }

    /// The empty tab two panes opened with, untouched: it goes once its pane shows another tab (read: one still being
    /// opened may yet fail), or once the panes are closed. From `Ui::refresh`, after everything else a change did, as
    /// the places of the tabs after it change.
    pub fn tidy_blank(&mut self) {
        let Some(id) = self.split_blank else { return };
        self.split_follow();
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
        if shown == Some(i) || shown.is_some_and(|k| self.tabs[k].loading()) {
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
        let tab = &self.tabs[self.active];
        if self.bars() && self.split_blank == Some(tab.id) && tab.is_blank() {
            self.focus_other_view();
        }
    }

    /// A tab dragged and let go: into the other pane, or onto a half of the text, two panes opening with it there and
    /// the tab shown before in the other.
    pub fn drop_tab(&mut self, i: usize, d: crate::split::TabDrop) {
        self.split_follow();
        let (bars, from) = (self.bars(), self.tab_from.take());
        self.move_tab(i, d.at, from);
        // (they open with the tab moved in the second)
        if !bars && d.to == 0 && self.bars() {
            self.swap_panes();
        }
    }

    /// View → Split view → Swap sides: each pane on the other side, with its tabs, size, word wrap and zoom.
    pub fn swap_panes(&mut self) {
        self.split_follow();
        let Some(s) = self.split.as_mut().filter(|s| s.bars) else {
            return self.flash(crate::split::ONE_PANE, false);
        };
        s.swap_sides();
        let now = self.tabs[self.active].id;
        for t in &mut self.tabs {
            t.side = 1 - t.side.min(1);
        }
        self.tabs.sort_by_key(|t| t.side);
        self.active = self.tabs.iter().position(|t| t.id == now).unwrap_or(0);
        self.views_changed();
    }

    /// The pane a tab of results or matching lines made from tab `i` goes into (`crate::split::results_side`).
    pub fn results_side(&self, i: usize) -> u8 {
        let t = &self.tabs[i];
        let listed = t.results.is_some() || t.filter.is_some();
        crate::split::results_side(t.side, self.bars() && self.settings.results_other_pane, listed)
    }

    /// Tab `i` is about to close, with a tab bar for each view: its view shows its neighbor in that bar, or the bars
    /// end with the last tab of one. The tab to show with the keyboard then, if another.
    pub fn bars_closing(&mut self, i: usize) -> Option<u64> {
        self.split_follow();
        let s = self.split.filter(|s| s.bars)?;
        let (id, shown) = (self.tabs.get(i)?.id, self.tabs[self.active].id);
        let order: Vec<(u64, u8)> = self.tabs.iter().map(|t| (t.id, t.side)).collect();
        let next = crate::split::neighbor(order, self.tabs[i].side, id);
        match s.on_close_bars(shown, id, next) {
            Close::Shows { keyboard: true, next } => {
                self.split_shown = next;
                Some(next)
            }
            Close::Shows { keyboard: false, next } => {
                if let Some(sp) = self.split.as_mut() {
                    sp.other = next;
                }
                None
            }
            Close::EndsShowing(other) => {
                self.keep_panes(&s, shown);
                (self.split, self.split_place) = (None, None);
                self.bars_end();
                self.split_shown = other;
                self.views_changed();
                Some(other)
            }
            Close::Ends => {
                self.keep_panes(&s, shown);
                (self.split, self.split_place) = (None, None);
                self.bars_end();
                self.views_changed();
                None
            }
            _ => None,
        }
    }

    /// Tab `i` is about to go without being closed (its file couldn't be opened, or another tab has it): as
    /// `bars_closing` with a tab bar for each view; otherwise the split follows the tab shown then, as always.
    pub fn bars_losing(&mut self, i: usize) -> Option<u64> {
        if self.bars() { self.bars_closing(i) } else { None }
    }

    /// A tab's menu → Move to the other pane: tab `i` into the other tab bar, shown in that view with the keyboard;
    /// the view it was in shows its neighbor. Without a tab bar for each view, they start: the tab in one of its own
    /// over a second view (right, or as the split was), the others in the first. The last tab of a bar moved: the
    /// bars end, all in one again. A tab dragged into the other bar: there, before tab `at` (None: at its end).
    pub fn move_to_other_view(&mut self, i: usize, at: Option<usize>) {
        self.move_tab(i, at, None);
    }

    /// `move_to_other_view`; `from`: the tab the view it leaves shows then, if it's there (else its neighbor).
    fn move_tab(&mut self, i: usize, at: Option<usize>, from: Option<u64>) {
        self.split_follow();
        if i >= self.tabs.len() || self.tabs.len() < 2 {
            return;
        }
        let id = self.tabs[i].id;
        let from_tab = |order: &[(u64, u8)], side: u8| from.filter(|&f| f != id && order.contains(&(f, side)));
        let Some(s) = self.split.filter(|s| s.bars) else {
            // (the bars start: the first view keeps the tab shown, or shows the neighbor of the one moving; a split's
            // views keep their sizes, word wrap and zoom)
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
            self.forget_panes();
            let new = Split::bars(dir, stays, Look::of(&self.settings));
            let (share, looks) = had.map_or((new.share, new.looks), |s| (s.share, s.looks));
            self.split = Some(Split { second: true, share, looks, ..new });
            self.active = self.tabs.len() - 1;
            self.split_shown = id;
            self.flash = None;
            self.views_changed();
            return;
        };
        let side = self.tabs[i].side;
        let to = 1 - side;
        let order: Vec<(u64, u8)> = self.tabs.iter().map(|t| (t.id, t.side)).collect();
        let shown = self.tabs[self.active].id;
        let (mut kb, mut other) = (shown, s.other);
        let Some(next) = from_tab(&order, side).or_else(|| crate::split::neighbor(order, side, id)) else {
            // (the last of its bar: one bar again, this tab shown)
            self.keep_panes(&s, shown);
            (self.split, self.split_place) = (None, None);
            self.bars_end();
            if let Some(k) = self.tabs.iter().position(|t| t.id == id) {
                self.active = k;
            }
            self.split_shown = id;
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
            other = kb;
        }
        let mut tab = self.tabs.remove(i);
        tab.view.drag = None;
        tab.side = to;
        // (dragged into the other bar: where it was let go; else at its end)
        let range = self.bar_tabs(to as usize);
        let at = at.map(|a| if a > i { a - 1 } else { a }).map_or(range.end, |a| a.clamp(range.start, range.end));
        self.tabs.insert(at, tab);
        if let Some(sp) = self.split.as_mut() {
            sp.second = to == 1;
            sp.other = other;
        }
        self.active = at;
        self.split_shown = id;
        self.flash = None;
        self.views_changed();
    }

    /// View → Split right / Split down: the tab shown in two views, the keyboard in the new one (right or below).
    /// Split already: the views go that way; split that way already (the menu item checked, Ctrl+\ again): the other
    /// view closes. With two panes, neither: it says how (two files are shown; a split is one file twice).
    pub fn split_view(&mut self, dir: Dir) {
        self.split_follow();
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
                self.split_shown = tab.id;
            }
        }
        self.views_changed();
    }

    fn views_changed(&mut self) {
        self.session_dirty = true;
        self.dirty_view = true;
        self.dirty_title = true;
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

    /// F6, or a click in the other view: the keyboard goes there.
    pub fn focus_other_view(&mut self) {
        self.split_follow();
        // (a place kept for the second view: there now if its text is, else forgotten, as the views change places)
        self.split_place_now();
        self.split_place = None;
        let shown = self.tabs[self.active].id;
        let Some(now) = self.split.as_mut().map(|s| s.swap(shown)) else { return };
        if now == shown {
            let tab = &mut self.tabs[self.active];
            tab.view.drag = None;
            tab.view.set_composing(None);
            tab.swap_views();
        } else if let Some(i) = self.tabs.iter().position(|t| t.id == now) {
            self.active = i;
            self.flash = None;
            self.find.found = None;
        }
        self.split_shown = now;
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
        if self.split_shown == old {
            self.split_shown = new;
        }
    }

    /// View → Split → Close this view (Ctrl+W while both views show the tab): the view with the keyboard closes, the
    /// other one has it then. Its tab stays open. View → Panes → Close this pane: all the tabs in one bar, the other
    /// pane's shown.
    pub fn close_view(&mut self) {
        self.split_follow();
        self.split_place_now();
        self.split_place = None;
        let Some(s) = self.split.take() else { return };
        let shown = self.tabs[self.active].id;
        self.keep_panes(&s, shown);
        if s.other == shown {
            self.tabs[self.active].keep_view2();
        } else if let Some(i) = self.tabs.iter().position(|t| t.id == s.other) {
            self.active = i;
            self.flash = None;
            self.find.found = None;
            self.split_shown = s.other;
        }
        self.drop_views(&Self::split_tabs(&s, shown));
        self.bars_end();
        self.views_changed();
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

    /// A tab's menu → Show beside → a tab: the tab shown (the one the menu is for), with the keyboard, beside tab
    /// `beside`, each in a tab bar of its own (`Split::bars`): `beside` moves into the other bar (or a new one, over a
    /// second view) unless it's there already, and that view shows it.
    pub fn show_beside(&mut self, beside: u64) {
        self.split_follow();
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

    /// View → Split → Make this view bigger / smaller.
    pub fn grow_view(&mut self, bigger: bool) {
        if let Some(s) = self.split.as_mut() {
            s.grow(bigger);
            self.views_changed();
        }
    }

    /// What showing another tab (`active` set: a tab clicked, Ctrl+Tab, a file opened, a result followed…) does to the
    /// split, as on Windows: the split waits aside, unless a tab of results goes into the view with the keyboard; the
    /// tab the other view shows gets the keyboard there instead; a tab of a split put aside brings that split back. A
    /// tab either view showed closing ends the split (the keyboard view's closing: the other view's tab is shown),
    /// unless it was a tab of results standing in for another, which its view shows again. Called before the split
    /// is drawn or used.
    pub fn split_follow(&mut self) {
        self.asides_tidy();
        let now = self.tabs[self.active].id;
        let Some(s) = self.split else {
            self.split_bring_back(now);
            return;
        };
        if s.bars {
            return self.bars_follow(s, now);
        }
        let at = |a: &App, id: u64| a.tabs.iter().position(|t| t.id == id);
        // (a tab it showed closed: the rules for closing, as Windows applies them when it closes)
        if let Some(gone) = [self.split_shown, s.other].into_iter().find(|&id| at(self, id).is_none()) {
            let exists = |id: u64| self.tabs.iter().any(|t| t.id == id);
            let then = match s.on_close(self.split_shown, gone, exists) {
                Close::Back { was, keyboard, twin } => {
                    // (a tab of results closed: the tab it stood in for is in its view again, the split as it was)
                    self.split_place = None;
                    self.views_back(was, keyboard, twin);
                    if let Some(s) = self.split.as_mut() {
                        s.closed_back(was, keyboard);
                    }
                    if let Some(j) = at(self, was).filter(|_| keyboard) {
                        self.active = j;
                        self.flash = None;
                        self.find.found = None;
                        self.split_shown = was;
                    }
                    self.views_changed();
                    return;
                }
                Close::EndsShowing(id) => at(self, id),
                _ => None,
            };
            self.split = None;
            self.split_place = None;
            self.drop_views(&Self::split_tabs(&s, self.split_shown));
            if let Some(j) = then {
                // (the keyboard view's tab closed: the other view's is shown, alone)
                self.active = j;
                self.flash = None;
                self.find.found = None;
            }
            self.views_changed();
            return;
        }
        let results = self.tabs[self.active].results.is_some() || self.tabs[self.active].filter.is_some();
        match s.on_show(self.split_shown, now, results) {
            Show::Same | Show::Here => return,
            Show::ToOther => {
                // (the tab the other view shows: the keyboard goes there; the view that had it shows its tab)
                if let Some(s) = self.split.as_mut() {
                    s.swap(self.split_shown);
                }
            }
            Show::Into { park } => {
                if let Some(h) = at(self, self.split_shown).filter(|_| park) {
                    // (it showed that tab twice: the other view keeps it in its first view, and this view's place waits
                    // in its second for the tab of results to close)
                    self.split_place_now();
                    self.split_place = None;
                    self.tabs[h].view.drag = None;
                    self.tabs[h].view.set_composing(None);
                    self.tabs[h].swap_views();
                }
                if let Some(s) = self.split.as_mut() {
                    s.results_in(self.split_shown, now);
                }
            }
            Show::Aside => {
                // (a second view's place the session brought back, still waiting for its text: it waits aside too)
                self.split_place_now();
                let place = self.split_place.take().filter(|p| p.0 == s.other).map(|(_, a, c, t)| (a, c, t));
                if let Some(h) = at(self, self.split_shown) {
                    self.tabs[h].view.drag = None;
                }
                self.split = None;
                self.split_asides.push(Aside { split: s, shown: self.split_shown, place });
                self.split_bring_back(now);
                self.views_changed();
                return;
            }
        }
        self.split_shown = now;
        self.views_changed();
    }

    /// Tabs `i` and `j`, neighbors in a tab bar, change places (a tab dragged along it); the tab shown stays shown.
    pub fn swap_tabs(&mut self, i: usize, j: usize) {
        if i.max(j) >= self.tabs.len() || self.tabs[i].side != self.tabs[j].side {
            return;
        }
        self.tabs.swap(i, j);
        if self.active == i {
            self.active = j;
        } else if self.active == j {
            self.active = i;
        }
        self.session_dirty = true;
        self.dirty_view = true;
    }

    /// `split_follow` with a tab bar for each view: a tab of the bar with the keyboard shown in its view, the split
    /// staying; one of the other bar's takes the keyboard there. A tab gone some way that didn't ask `bars_closing`,
    /// or a view showing a tab of the other bar: the bars end.
    fn bars_follow(&mut self, s: Split, now: u64) {
        let side = |a: &App, id: u64| a.tabs.iter().find(|t| t.id == id).map(|t| t.side);
        if side(self, self.split_shown).is_none() || side(self, s.other).is_none() {
            (self.split, self.split_place) = (None, None);
            self.bars_end();
            self.views_changed();
            return;
        }
        match s.on_show_bars(self.split_shown, now, self.tabs[self.active].side != s.side()) {
            Show::Same => {}
            Show::ToOther => {
                if let Some(sp) = self.split.as_mut() {
                    sp.swap(self.split_shown);
                }
                self.split_shown = now;
                self.views_changed();
            }
            _ => {
                self.split_shown = now;
                self.views_changed();
            }
        }
        let s = self.split.unwrap_or(s);
        if side(self, now) != Some(s.side()) || side(self, s.other) != Some(1 - s.side()) || self.bar_tabs(0).is_empty() {
            (self.split, self.split_place) = (None, None);
            self.bars_end();
            self.views_changed();
        }
    }

    /// Tab `now` shown with no split shown: its split, if it waits aside, comes back.
    fn split_bring_back(&mut self, now: u64) {
        let Some(k) = crate::split::aside_of(&self.split_asides, now) else { return };
        let a = self.split_asides.remove(k);
        self.split = Some(a.back_with(now));
        self.split_shown = now;
        if let (Some((anchor, caret, top)), Some(t)) = (a.place, a.twin()) {
            self.split_place = Some((t, anchor, caret, top));
        }
        self.views_changed();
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

    /// Splits put aside whose tabs closed: they end, or show again the tab a tab of results stood in for.
    fn asides_tidy(&mut self) {
        let mut k = 0;
        while k < self.split_asides.len() {
            let a = self.split_asides[k];
            let exists = |id: u64| self.tabs.iter().any(|t| t.id == id);
            let Some(gone) = [a.shown, a.split.other].into_iter().find(|&id| !exists(id)) else {
                k += 1;
                continue;
            };
            match a.on_close(gone, exists) {
                Close::Back { was, keyboard, twin } => {
                    self.views_back(was, keyboard, twin);
                    self.split_asides[k].closed_back(was, keyboard);
                    k += 1;
                }
                _ => {
                    self.split_asides.remove(k);
                    self.drop_views(&Self::split_tabs(&a.split, a.shown));
                }
            }
        }
    }

    /// The second view of the tab both views show, where the session had it, once that tab's text is there.
    fn split_place_now(&mut self) {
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
        if t.loading() || t.restore_at.is_some() || !t.doc.is_ready() {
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
            v.top_row = 0;
        }
    }

    /// `f` with the other view and what it needs to lay the text out (`g`: its text area).
    pub fn with_other_view<R>(&mut self, g: &Geom, f: impl FnOnce(&mut View, &Ctx) -> R) -> Option<R> {
        let s = self.split?;
        let i = self.tabs.iter().position(|t| t.id == s.other)?;
        let twin = i == self.active;
        let App { tabs, style, style2, theme, .. } = self;
        let style = style2.as_ref().unwrap_or(style);
        let tab = &mut tabs[i];
        let cx = Ctx { doc: &tab.doc, lang: tab.lang, style, theme, pango: &g.pango, width: g.width, height: g.height };
        let view = if twin { tab.view2.as_mut()? } else { &mut tab.view };
        Some(f(view, &cx))
    }

    /// `f` run as if the other view were the one with the keyboard (drawing it, its scrollbars): its tab shown, its
    /// view the tab's; all as it was again afterwards. None without the split.
    pub fn as_other_view<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        self.split_place_now();
        let s = self.split?;
        let i = self.tabs.iter().position(|t| t.id == s.other)?;
        let shown = self.active;
        if i == shown {
            let tab = &mut self.tabs[i];
            if tab.view2.is_none() {
                tab.view2 = Some(tab.view.twin());
            }
            tab.swap_views();
        } else {
            self.active = i;
        }
        // (and its own style: its word wrap and zoom)
        if let Some(s) = self.style2.as_mut() {
            std::mem::swap(&mut self.style, s);
        }
        // (put back even if drawing panics, which is only logged: the wrong tab would stay shown)
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut *self)));
        if let Some(s) = self.style2.as_mut() {
            std::mem::swap(&mut self.style, s);
        }
        if i == shown {
            self.tabs[i].swap_views();
        } else {
            self.active = shown;
        }
        match r {
            Ok(r) => Some(r),
            Err(e) => std::panic::resume_unwind(e),
        }
    }
}
