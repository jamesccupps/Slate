//! View → Split on Linux (discussion #27; what both apps share is `crate::split`). The view with the keyboard is the
//! tab shown's own view, as without a split; the other view shows `Split::other`: another tab's view, or the tab
//! shown's second view (`Tab::view2`). Each view is a text area of its own (`Ui::area`), with its own scrollbars.
//! Many places show a tab by setting `active`: `split_follow` works out afterwards what that does to the split. A split
//! put aside (`App::split_asides`) keeps its tabs' views as they were, a tab in both views its second one too.

use super::app::App;
use super::view::{Ctx, Geom, View};
use crate::split::{Aside, Close, Dir, Look, Show, Split};

impl App {
    /// View → Split right / Split down: the tab shown in two views, the keyboard in the new one (right or below).
    /// Split already: the views go that way; split that way already (the menu item checked, Ctrl+\ again): the other
    /// view closes.
    pub fn split_view(&mut self, dir: Dir) {
        self.split_follow();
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
    /// other one has it then. Its tab stays open.
    pub fn close_view(&mut self) {
        self.split_follow();
        self.split_place_now();
        self.split_place = None;
        let Some(s) = self.split.take() else { return };
        let shown = self.tabs[self.active].id;
        if s.other == shown {
            self.tabs[self.active].keep_view2();
        } else if let Some(i) = self.tabs.iter().position(|t| t.id == s.other) {
            self.active = i;
            self.flash = None;
            self.find.found = None;
            self.split_shown = s.other;
        }
        self.drop_views(&Self::split_tabs(&s, shown));
        self.views_changed();
    }

    /// View → Split → Close the other view: only the view with the keyboard stays.
    pub fn close_other_view(&mut self) {
        self.split_place = None;
        if let Some(s) = self.split.take() {
            let shown = self.tabs[self.active].id;
            self.drop_views(&Self::split_tabs(&s, shown));
            self.views_changed();
        }
    }

    /// A tab's menu → Show beside → a tab: the tab shown (the one the menu is for) in a split beside tab `beside`,
    /// with the keyboard; the two in the order their tabs have in the strip (the one first there on the left or
    /// above: `crate::split::Split::in_strip_order`). Either tab's split, shown or put aside, gives way to this one.
    pub fn show_beside(&mut self, beside: u64) {
        self.split_follow();
        let shown = self.tabs[self.active].id;
        let there = self.tabs.iter().any(|t| t.id == beside);
        if beside == shown || self.split.is_some_and(|s| s.has(shown, beside)) || !there {
            return;
        }
        let aside = crate::split::aside_of(&self.split_asides, beside).map(|k| self.split_asides.remove(k));
        let dir = self.split.or(aside.map(|a| a.split)).map_or(Dir::Right, |s| s.dir);
        if let Some(a) = aside {
            self.drop_views(&Self::split_tabs(&a.split, a.shown));
        }
        self.split_place_now();
        self.close_other_view();
        self.tabs[self.active].view.drag = None;
        let at = self.tabs.iter().position(|t| t.id == beside).unwrap_or(0);
        self.split = Some(Split::in_strip_order(dir, beside, self.active, at, Look::of(&self.settings)));
        self.split_shown = shown;
        self.views_changed();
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
            Show::Same => return,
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
