//! View → Split on Linux (discussion #27; what both apps share is `crate::split`). The view with the keyboard is the
//! tab shown's own view, as without a split; the other view shows `Split::other`: another tab's view, or the tab
//! shown's second view (`Tab::view2`). Each view is a text area of its own (`Ui::area`), with its own scrollbars.
//! Many places show a tab by setting `active`: `split_follow` works out afterwards what that does to the split.

use super::app::App;
use super::view::{Ctx, Geom, View};
use crate::split::{Close, Dir, Show, Split};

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
                self.split = Some(Split::new(dir, tab.id));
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
        if s.other == self.tabs[self.active].id {
            self.tabs[self.active].keep_view2();
        } else if let Some(i) = self.tabs.iter().position(|t| t.id == s.other) {
            self.active = i;
            self.flash = None;
            self.find.found = None;
        }
        self.views_changed();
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

    /// What showing another tab (`active` set: a tab clicked, Ctrl+Tab, a file opened, a result followed…) does to the
    /// split, as on Windows: the view with the keyboard shows it, and the other view keeps what it shows; the tab the
    /// other view shows gets the keyboard there instead. A tab either view showed closing ends the split (the keyboard
    /// view's closing: the other view's tab is shown). Called before the split is drawn or used.
    pub fn split_follow(&mut self) {
        let Some(s) = self.split else { return };
        let now = self.tabs[self.active].id;
        let at = |a: &App, id: u64| a.tabs.iter().position(|t| t.id == id);
        // (a tab it showed closed: the rules for closing, as Windows applies them when it closes)
        if let Some(gone) = [self.split_shown, s.other].into_iter().find(|&id| at(self, id).is_none()) {
            let then = match s.on_close(self.split_shown, gone) {
                Close::EndsShowing(id) => at(self, id),
                _ => None,
            };
            self.split = None;
            self.split_place = None;
            for t in &mut self.tabs {
                t.view2 = None;
            }
            if let Some(j) = then {
                // (the keyboard view's tab closed: the other view's is shown, alone)
                self.active = j;
                self.flash = None;
                self.find.found = None;
            }
            self.views_changed();
            return;
        }
        match s.on_show(self.split_shown, now) {
            Show::Same => return,
            Show::ToOther => {
                // (the tab the other view shows: the keyboard goes there; the view that had it shows its tab)
                if let Some(s) = self.split.as_mut() {
                    s.swap(self.split_shown);
                }
            }
            Show::Here { left_twin } => {
                if let Some(h) = at(self, self.split_shown).filter(|_| left_twin) {
                    // (it showed that tab twice: the other view keeps it, as its only view)
                    self.split_place_now();
                    self.split_place = None;
                    self.tabs[h].keep_view2();
                }
            }
        }
        self.split_shown = now;
        self.views_changed();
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
        let App { tabs, style, theme, .. } = self;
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
        // (put back even if drawing panics, which is only logged: the wrong tab would stay shown)
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut *self)));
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
