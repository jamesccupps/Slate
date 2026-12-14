//! View → Split on Windows (discussion #27; what both apps share is `crate::split`). The view with the keyboard is
//! the tab shown's own view in `r_edit`, as without a split; the other view shows `Split::other` in `r_other`: another
//! tab's view, or the tab shown's second view (`Tab::view2`).

use super::app::App;
use super::editor::{Ctx, View};
use crate::split::{Close, Dir, Show, Split};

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
                self.split = Some(Split::new(dir, tab.id));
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
        if s.other == self.tabs[self.active].id {
            self.tabs[self.active].keep_view2();
        } else if let Some(i) = self.tabs.iter().position(|t| t.id == s.other) {
            self.show_tab(i);
        }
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
        if self.split.take().is_some() {
            for t in &mut self.tabs {
                t.view2 = None;
            }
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

    /// Tab `i` is shown in the view with the keyboard instead (a tab clicked, Ctrl+Tab, a file opened): the other view
    /// keeps what it shows. A tab the other view shows gets the keyboard there instead. False: `i` is shown already
    /// (nothing more to do).
    pub fn split_before_showing(&mut self, i: usize) -> bool {
        let Some(s) = self.split.filter(|_| i < self.tabs.len()) else { return false };
        match s.on_show(self.tabs[self.active].id, self.tabs[i].id) {
            Show::Same => false,
            Show::ToOther => {
                self.focus_other_view();
                true
            }
            Show::Here { left_twin } => {
                if left_twin {
                    // (it showed this tab twice: its second view is the other view's, which is now its only one)
                    self.split_place_now();
                    self.split_place = None;
                    self.tabs[self.active].keep_view2();
                }
                false
            }
        }
    }

    /// Tab `i` is about to close: the view showing it goes with it (when both show it, so does the split). The tab to
    /// show then, when it isn't the usual one: the other view's.
    pub fn split_before_closing(&mut self, i: usize) -> Option<u64> {
        let s = self.split?;
        let then = match s.on_close(self.tabs[self.active].id, self.tabs[i].id) {
            Close::Stays => return None,
            Close::Ends => None,
            Close::EndsShowing(id) => Some(id),
        };
        self.split = None;
        self.split_place = None;
        for t in &mut self.tabs {
            t.view2 = None;
        }
        then
    }

    /// The split ends if the tab the other view showed is gone (closed some way that didn't ask `split_before_closing`).
    pub fn split_tidy(&mut self) {
        if let Some(s) = self.split {
            if !self.tabs.iter().any(|t| t.id == s.other) {
                self.split = None;
                self.split_place = None;
                for t in &mut self.tabs {
                    t.view2 = None;
                }
            }
        }
    }

    /// `f` with the other view and its geometry (the wheel over it scrolls it without giving it the keyboard).
    pub fn with_other_view<R>(&mut self, f: impl FnOnce(&mut View, &Ctx) -> R) -> Option<R> {
        let s = self.split?;
        let i = self.tabs.iter().position(|t| t.id == s.other)?;
        let twin = i == self.active;
        let tab = &mut self.tabs[i];
        let lines = tab.filter.as_ref().map(|f| f.map.last_source() + 1);
        let geom = View::geometry(&tab.doc, &self.style, self.r_other, lines, tab.lang);
        let line_map = tab.filter.as_ref().map(|f| &*f.map);
        let cx = Ctx { doc: &tab.doc, g: &self.g, style: &self.style, theme: &self.theme, lang: tab.lang, geom, line_map };
        let view = if twin { tab.view2.as_mut()? } else { &mut tab.view };
        Some(f(view, &cx))
    }

    /// The split the session had (`split_kept`), back with the tabs; when both views showed one tab, its second view
    /// goes where it was once the text is there (`split_place`).
    pub fn split_restore(&mut self) {
        let Some((s, k)) = self.split_kept.take() else { return };
        if !self.tabs.iter().any(|t| t.id == s.other) {
            return;
        }
        if s.other == self.tabs[self.active].id {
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
