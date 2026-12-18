//! View → Split on Windows (discussion #27; what both apps share is `crate::split`). The view with the keyboard is
//! the tab shown's own view in `r_edit`, as without a split; the other view shows `Split::other` in `r_other`: another
//! tab's view, or the tab shown's second view (`Tab::view2`). A split put aside (`App::split_asides`) keeps its tabs'
//! views as they were, a tab in both views its second one too.

use super::app::App;
use super::editor::{Ctx, View};
use crate::split::{Aside, Close, Dir, Look, Show, Split};

impl App {
    /// View → Split right / Split down: the tab shown in two views, the keyboard in the new one (right or below).
    /// Split already: the views go that way; split that way already (the menu item checked, Ctrl+\ again): the other
    /// view closes.
    pub fn split_view(&mut self, dir: Dir) {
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
        self.restart_caret();
        self.session_dirty = true;
        self.invalidate();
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

    /// F6, or a press in the other view: the keyboard goes there.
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
    /// other one has it then. Its tab stays open.
    pub fn close_view(&mut self) {
        self.split_place_now();
        self.split_place = None;
        let Some(s) = self.split.take() else { return };
        let shown = self.tabs[self.active].id;
        if s.other == shown {
            self.tabs[self.active].keep_view2();
        } else if let Some(i) = self.tabs.iter().position(|t| t.id == s.other) {
            self.show_tab(i);
        }
        self.drop_views(&Self::split_tabs(&s, shown));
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

    /// View → Split → Close the other view: only the view with the keyboard stays.
    pub fn close_other_view(&mut self) {
        self.split_place = None;
        if let Some(s) = self.split.take() {
            let shown = self.tabs[self.active].id;
            self.drop_views(&Self::split_tabs(&s, shown));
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

    /// A tab's menu → Show beside → a tab: the tab shown (the one the menu is for) in a split beside tab `beside`,
    /// with the keyboard; the two in the order their tabs have in the strip (the one first there on the left or
    /// above: `crate::split::Split::in_strip_order`). Either tab's split, shown or put aside, gives way to this one.
    pub fn show_beside(&mut self, beside: u64) {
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
        self.views_changed();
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
        let results = self.tabs[i].results.is_some() || self.tabs[i].filter.is_some();
        match s.on_show(before, now, results) {
            Show::Same => false,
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
        let exists = |t: u64| self.tabs.iter().any(|x| x.id == t);
        let then = match s.on_close(shown, id, exists) {
            Close::Stays => return None,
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
                Close::Stays => k += 1,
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
            if !self.tabs.iter().any(|t| t.id == s.other) {
                let shown = self.tabs.get(self.active).map_or(s.other, |t| t.id);
                self.split = None;
                self.split_place = None;
                self.drop_views(&Self::split_tabs(&s, shown));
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
        let Some((s, k)) = self.split_kept.take() else { return };
        let shown = self.tabs[self.active].id;
        if !self.tabs.iter().any(|t| t.id == s.other) {
            return;
        }
        // (a tab is in one split at most)
        self.split_asides.retain(|a| !a.has(shown) && !a.has(s.other));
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
    /// View → Split's items.
    pub fn split_items(&self) -> Vec<super::commands::Item> {
        use super::commands::{Cmd, Item, check, enabled};
        let (on, dir) = (self.split.is_some(), self.split.map(|s| s.dir));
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
}
