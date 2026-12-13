//! View → Split (discussion #27): the text shown twice, side by side or one above the other. The two views show one
//! tab (each with its own caret and scrolling; an edit in one shows in both, and the other doesn't scroll for it)
//! or two tabs. Each app keeps the view with the keyboard as it always was: the tab shown (`active`) and its view.
//! This says what the other view shows, and where both go.

/// The bar between the two views (DIPs on Windows, pixels on Linux).
pub const BAR: f64 = 6.0;
/// The first view's share of the room is kept between this and 1 minus it.
pub const MIN_SHARE: f64 = 0.1;
/// How much View → Split → Make this view bigger / smaller moves the bar.
pub const STEP: f64 = 0.05;

/// Where the second view goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// Side by side (View → Split right).
    Right,
    /// One above the other (View → Split down).
    Down,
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
}

/// A rectangle: x, y, width, height.
pub type Area = (f64, f64, f64, f64);

impl Split {
    /// The tab `tab` in both views, the keyboard in the new one (right or below), as editors do.
    pub fn new(dir: Dir, tab: u64) -> Split {
        Split { dir, share: 0.5, other: tab, second: true }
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

    /// The view with the keyboard made bigger (or smaller) by `STEP`.
    pub fn grow(&mut self, bigger: bool) {
        let d = if bigger == self.second { -STEP } else { STEP };
        self.share = (self.share + d).clamp(MIN_SHARE, 1.0 - MIN_SHARE);
    }
}

/// What a session keeps of the split (both apps): its kind, where the bar is, which tab the other view shows (by its
/// place among the tabs kept), which view has the keyboard, and the second view's place when both show one tab.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Kept {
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
}

impl Kept {
    /// What a session keeps of `s`: the other view's tab by its place among the tabs kept (`ids`, their ids), and its
    /// second view (`view2`: its selection and top) when both show one tab. None if that tab isn't kept.
    pub fn of(s: &Split, ids: &[u64], view2: Option<(u64, u64, u64)>) -> Option<Kept> {
        let other = ids.iter().position(|&id| id == s.other)?;
        let (anchor, caret, top) = view2.unwrap_or_default();
        Some(Kept { down: s.dir == Dir::Down, share: s.share, other, second: s.second, anchor, caret, top })
    }

    /// The split as it was, if it still makes sense: `id_of` the id of the tab that came back for each one kept.
    pub fn split(&self, id_of: impl Fn(usize) -> Option<u64>) -> Option<Split> {
        let other = id_of(self.other)?;
        self.share.is_finite().then(|| Split {
            dir: if self.down { Dir::Down } else { Dir::Right },
            share: self.share.clamp(MIN_SHARE, 1.0 - MIN_SHARE),
            other,
            second: self.second,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_views_share_the_room() {
        let mut s = Split::new(Dir::Right, 7);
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
    fn bigger_is_the_view_with_the_keyboard() {
        let mut s = Split::new(Dir::Right, 1);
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
        let k = Kept { down: true, share: 2.0, other: 1, second: false, anchor: 0, caret: 0, top: 0 };
        let s = k.split(|i| [Some(10), Some(11)].get(i).copied().flatten()).unwrap();
        assert_eq!((s.dir, s.share, s.other, s.second), (Dir::Down, 1.0 - MIN_SHARE, 11, false));
        // (its tab didn't come back)
        assert_eq!(k.split(|i| [Some(10), None].get(i).copied().flatten()), None);
        let k: Kept = serde_json::from_str(r#"{"down":false,"share":0.3,"other":0,"second":true}"#).unwrap();
        assert_eq!(k.split(|_| Some(5)).map(|s| (s.dir, s.other)), Some((Dir::Right, 5)));
        // kept by the other view's tab's place among the tabs kept, with its second view's place
        let s = Split { dir: Dir::Right, share: 0.4, other: 7, second: true };
        assert_eq!(Kept::of(&s, &[3, 7], Some((1, 2, 3))).map(|k| (k.other, k.caret, k.top)), Some((1, 2, 3)));
        assert_eq!(Kept::of(&s, &[3], None), None);
    }
}
