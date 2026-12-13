//! View → Split on Linux (discussion #27; what both apps share is `crate::split`). The view with the keyboard is the
//! tab shown's own view, as without a split; the other view shows `Split::other`: another tab's view, or the tab
//! shown's second view (`Tab::view2`). Each view is a text area of its own (`Ui::area`), with its own scrollbars.
//! Many places show a tab by setting `active`: `split_follow` works out afterwards what that does to the split.

use super::app::App;
use super::view::{Ctx, Geom, View};
use crate::split::{Dir, Split};

impl App {
    /// View → Split right / Split down: the tab shown in two views, the keyboard in the new one (right or below).
    /// Split already: the views go that way.
    pub fn split_view(&mut self, dir: Dir) {
        match self.split.as_mut() {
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
        let Some(s) = self.split.as_mut() else { return };
        s.second = !s.second;
        let shown = self.tabs[self.active].id;
        if s.other == shown {
            let tab = &mut self.tabs[self.active];
            tab.view.drag = None;
            tab.view.set_composing(None);
            tab.swap_views();
        } else {
            let other = std::mem::replace(&mut s.other, shown);
            if let Some(i) = self.tabs.iter().position(|t| t.id == other) {
                self.active = i;
                self.split_shown = other;
                self.flash = None;
                self.find.found = None;
            }
        }
        self.views_changed();
    }

    /// Ctrl+W with the split (View → Split → Close this view): the view with the keyboard closes, the other one has
    /// it then. Its tab stays open.
    pub fn close_view(&mut self) {
        self.split_follow();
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
        let had = self.tabs.iter().position(|t| t.id == self.split_shown);
        let other = self.tabs.iter().position(|t| t.id == s.other);
        let end = |a: &mut App| {
            a.split = None;
            for t in &mut a.tabs {
                t.view2 = None;
            }
            a.views_changed();
        };
        match (had, other) {
            (_, None) => end(self),
            (None, Some(j)) => {
                // (the keyboard view's tab closed: the other view's is shown, alone)
                end(self);
                self.active = j;
            }
            (Some(_), Some(_)) if now == self.split_shown => {}
            (Some(h), Some(_)) => {
                if now == s.other {
                    // (the tab the other view shows: the keyboard goes there; the view that had it shows its tab)
                    if let Some(s) = self.split.as_mut() {
                        s.second = !s.second;
                        s.other = self.split_shown;
                    }
                } else if s.other == self.split_shown {
                    // (it showed that tab twice: the other view keeps it, as its only view)
                    self.tabs[h].keep_view2();
                }
                self.split_shown = now;
                self.views_changed();
            }
        }
    }

    /// The second view of the tab both views show, where the session had it, once that tab's text is there.
    fn split_place_now(&mut self) {
        let Some((id, anchor, caret, top)) = self.split_place else { return };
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
        if let Some(v) = t.view2.as_mut() {
            v.sel = crate::core::document::Sel::new(anchor.min(len), caret.min(len));
            v.top = t.doc.line_start_of(top.min(len));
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
        let r = f(self);
        if i == shown {
            self.tabs[i].swap_views();
        } else {
            self.active = shown;
        }
        Some(r)
    }
}
