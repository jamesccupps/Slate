//! JSON and XML structure, shown only for those documents: the path bar above the text (where the caret is:
//! `data › [1203] › name`, `catalog › book[3] › title`) and the structure panel (a tree of the document). Both use
//! the lazy child lists of `core::jsonnav` (or `core::xmlnav`, which fills in the same lists for elements), cached
//! per document version. Containers with more than 100 children are grouped into ranges (`[0 … 99]`,
//! `[100 … 199]`, and ranges of ranges; in XML `[1 … 100]`, as its paths count from 1), like browser JSON viewers,
//! so even millions of items stay easy to browse.
//! Tree nodes are known by their path (keys and indexes; for XML the elements' places), so what's open stays open
//! across edits, and while a big document is read again after an edit the tree and the path bar keep showing what
//! they had.
//! Markdown (issue #20): the tree is its headings (`core::mdnav`), every section open unless closed, and the path is
//! the headings around the caret (the panel's selected row; Markdown has no path bar). HTML's headings (`<h1>` to
//! `<h6>`, `core::htmlnav`; discussion #2) are the same tree, read by their own scan.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::core::document::{Change, Document};
use crate::core::job::{Ctx, Job, Notify};
use crate::core::jsonnav::{self, Children, Chunked, Kind, Step};
use crate::core::{htmlnav, mdnav, xmlnav};

use crate::highlight::Lang;

/// Containers up to this size are scanned right away on the UI thread; bigger ones in the background.
const SYNC_SCAN: u64 = 4 << 20;
/// After an edit to a document bigger than `QUICK`, its structure is read again only once the typing pauses this
/// long (`waiting`): scanning it again after every key took a frame's time for a few MB on the UI thread, and a whole
/// background read of a big file per key. Meanwhile the path and the tree stay as they were (not current).
pub const PAUSE: std::time::Duration = std::time::Duration::from_millis(200);
const QUICK: u64 = 256 << 10;
/// A background scan also keeps the child lists of every container at least this big it passes through.
const KEEP: u64 = 1 << 20;
const BUCKET: u64 = 100;
/// The tree shows this many levels at most (deeper ones would be off to the side anyway); following the caret opens
/// no more than that.
const TREE_DEPTH_MAX: u16 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeKey {
    /// A value, by its path (`node_id`).
    Value(u64),
    /// Children `a..b` of the container with that id (`TOP`: the top level, or the root of a normal document).
    Bucket(u64, u64, u64),
}

/// The id of the top level (and of the root value of a normal document, whose children form the tree's first
/// level).
const TOP: u64 = 0;

/// The id of a child of the container with id `parent`: by its key in an object, by its index in an array.
fn node_id(parent: u64, key: Option<&str>, index: u64) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parent.hash(&mut h);
    match key {
        Some(k) => k.hash(&mut h),
        None => index.hash(&mut h),
    }
    h.finish() | 1
}

/// One scan of a JSON or XML container ending at `end` (see `jsonnav::scan`, `xmlnav::scan`).
fn scan_lists(
    xml: bool,
    src: &dyn Chunked,
    open: Option<u64>,
    end: u64,
    keep: u64,
    path_to: Option<u64>,
    ctx: Option<&Ctx>,
) -> Vec<(Option<u64>, Children)> {
    if xml { xmlnav::scan(src, open, Some(end), keep, path_to, ctx) } else { jsonnav::scan(src, open, keep, path_to, ctx) }
}

#[derive(Clone, Debug)]
pub struct Row {
    pub key: NodeKey,
    pub depth: u16,
    pub label: String,
    pub is_key: bool,
    pub kind: Option<Kind>,
    pub preview: String,
    pub expandable: bool,
    pub expanded: bool,
    pub start: u64,
    pub end: u64,
    pub loading: bool,
}

#[derive(Default)]
pub struct Structure {
    version: u64,
    len: u64,
    cache: HashMap<Option<u64>, Arc<Children>>,
    /// The background scan in progress: which container, and the job.
    pub scanning: Option<(Option<u64>, Job<Vec<(Option<u64>, Children)>>)>,
    /// Path at the caret, and the (caret, version) it is for.
    pub path: Option<Vec<Step>>,
    path_for: Option<(u64, u64)>,
    pub expanded: HashSet<NodeKey>,
    /// What following the caret opened (and the user hasn't touched since): closed again by the next reveal.
    revealed: Vec<NodeKey>,
    pub rows: Vec<Row>,
    rows_dirty: bool,
    /// The document versions `rows` and `path` were worked out for: after a change they show the old text's places
    /// until the new ones are ready, and clicking them mustn't select those places in the new text.
    rows_version: u64,
    path_version: u64,
    pub scroll: f32,
    pub selected: Option<NodeKey>,
    /// Reveal the caret's node in the tree after the next path update.
    pub follow: bool,
    pub broken: bool,
    /// The document is XML (else JSON, or Markdown).
    xml: bool,
    /// The document is Markdown, or HTML (`html`): the tree and the path are its headings (`core::mdnav`, or
    /// `core::htmlnav`), not jsonnav's lists.
    md: bool,
    html: bool,
    /// Markdown: the outline of the text as it is (`version`) with each heading's node id (`md_outline`), and the
    /// background read of a big text.
    outline: Option<(Arc<mdnav::Outline>, Arc<Vec<u64>>)>,
    md_scan: Option<Job<mdnav::Outline>>,
    /// Markdown: the sections the user closed (every one starts open, unlike JSON's and XML's containers).
    collapsed: HashSet<NodeKey>,
    /// A document version not read yet (an edit), and when it was first seen (`waiting`).
    edited: Option<(u64, std::time::Instant)>,
    /// An XML document's root element was opened when the tree was first shown.
    root_opened: bool,
    /// The edits since `rows` were worked out (`edited`), to find their places in the text now: a click on a row
    /// goes there while the rows are being made again, and what was open is found again by its place (open array
    /// elements are known by their index, which an element inserted before them changes); `rows_lost`: too many to
    /// follow.
    since_rows: Vec<Change>,
    rows_lost: bool,
    /// What was open (and selected, and opened by a reveal), by where it is in the text now, while the rows are made
    /// again after an edit (`reopen`).
    reopen: Option<Reopen>,
}

/// Open rows found again by their place after an edit (`Structure::reopen`).
#[derive(Default)]
struct Reopen {
    /// Values by their start.
    values: HashSet<u64>,
    /// Ranges by their container's start and the indexes they hold.
    ranges: HashSet<(u64, u64, u64)>,
    selected: Option<u64>,
    revealed: HashSet<u64>,
}

/// Where a node starting at `pos` starts after `c` (text inserted right before it moves it); None: its start is gone.
fn start_after(pos: u64, c: &Change) -> Option<u64> {
    if pos < c.at {
        Some(pos)
    } else if pos >= c.at + c.del && (pos > c.at || c.del == 0) {
        Some(pos - c.del + c.ins)
    } else {
        None
    }
}

/// Where a node ending at `pos` ends after `c` (text inserted right after it doesn't move it); None: its end is gone.
fn end_after(pos: u64, c: &Change) -> Option<u64> {
    if pos <= c.at {
        Some(pos)
    } else if pos >= c.at + c.del {
        Some(pos - c.del + c.ins)
    } else {
        None
    }
}

fn bucket_size(n: u64) -> u64 {
    let mut s = 1;
    while n.div_ceil(s) > BUCKET {
        s *= BUCKET;
    }
    s
}

impl Structure {
    /// Reads the document as `lang` (JSON, XML or Markdown): everything known about it is forgotten when that changes.
    pub fn set_lang(&mut self, lang: Lang) {
        let (xml, md, html) = (lang == Lang::Xml, matches!(lang, Lang::Markdown | Lang::Html), lang == Lang::Html);
        if xml != self.xml || md != self.md || html != self.html {
            *self = Structure { xml, md, html, ..Default::default() };
        }
    }

    /// HTML: its headings, read as Markdown's are (`is_markdown` is true too).
    pub fn is_html(&self) -> bool {
        self.html
    }

    pub fn is_xml(&self) -> bool {
        self.xml
    }

    pub fn is_markdown(&self) -> bool {
        self.md
    }

    /// The path as text to copy: `data[1203].name` for JSON, XPath (`/catalog/book[3]/title`) for XML, the headings
    /// for Markdown (`Install › Linux`).
    pub fn path_text(&self, path: &[Step]) -> String {
        if self.md {
            return path.iter().filter_map(|s| s.key.as_deref()).collect::<Vec<_>>().join(" › ");
        }
        if self.xml { xmlnav::xpath(path) } else { jsonnav::path_string(path) }
    }

    /// A child's node id (an XML element by its place, as names repeat).
    fn child_id(&self, parent: u64, key: Option<&str>, index: u64) -> u64 {
        node_id(parent, if self.xml { None } else { key }, index)
    }

    /// Forgets what was read if the document changed. The rows and the path stay until new ones are worked out (for
    /// a big document that takes a background scan), and what's open stays open.
    pub fn sync(&mut self, doc: &Document) {
        if self.version != doc.version || self.len != doc.len() {
            self.version = doc.version;
            self.len = doc.len();
            self.cache.clear();
            self.scanning = None;
            (self.outline, self.md_scan) = (None, None);
            self.path_for = None;
            self.rows_dirty = true;
            self.broken = false;
        }
    }

    pub fn busy(&self) -> bool {
        self.scanning.is_some() || self.md_scan.is_some()
    }

    /// A task replacing the whole text is running (Format, Minify, Replace all…): a read of the text as it is now
    /// would be of no use once the task is done, and only slowed the task down (a Minify right after a Format of
    /// 197 MB of XML, the path bar reading the formatted text meanwhile: 15-20% slower). Dropping it stops it; the
    /// path and the rows stay as they are, and what's needed is read again once the new text is in.
    pub fn drop_reads(&mut self) {
        (self.scanning, self.md_scan) = (None, None);
    }

    /// Whether to leave the path and the tree as they are for now: the text changed less than `PAUSE` ago (the
    /// caller looks again then). A document read for the first time, or a small one, doesn't wait.
    pub fn waiting(&mut self, doc: &Document) -> bool {
        if self.version == doc.version || self.version == 0 || doc.len() <= QUICK {
            self.edited = None;
            return false;
        }
        match self.edited {
            Some((v, at)) if v == doc.version => at.elapsed() < PAUSE,
            _ => {
                self.edited = Some((doc.version, std::time::Instant::now()));
                // (a scan of the text as it was is of no use any more: dropping it stops it)
                (self.scanning, self.md_scan) = (None, None);
                true
            }
        }
    }

    /// The typing pause `waiting` waits for is still going on (test mode waits for it like for a job).
    pub fn pausing(&self) -> bool {
        self.edited.is_some_and(|(_, at)| at.elapsed() < PAUSE)
    }

    /// Whether the tree rows are for the text as it is now (see `rows_version`).
    pub fn rows_current(&self, doc: &Document) -> bool {
        self.rows_version == doc.version
    }

    /// The text changed (`Tab::sync_view` hands on every change, in order).
    pub fn edited(&mut self, changes: &[Change]) {
        if changes.is_empty() || self.rows.is_empty() {
            return;
        }
        if let Some(r) = &mut self.reopen {
            for c in changes {
                r.values = r.values.iter().filter_map(|&p| start_after(p, c)).collect();
                r.ranges = r.ranges.iter().filter_map(|&(p, a, b)| Some((start_after(p, c)?, a, b))).collect();
                r.revealed = r.revealed.iter().filter_map(|&p| start_after(p, c)).collect();
                r.selected = r.selected.and_then(|p| start_after(p, c));
            }
        }
        if !self.rows_lost {
            self.since_rows.extend_from_slice(changes);
            // (typing for minutes while the rows wait: they get no older than that)
            if self.since_rows.len() > 10_000 {
                self.since_rows.clear();
                self.rows_lost = true;
            }
        }
    }

    /// Where a row's value (`start..end` when the rows were made) is in the text now; None: changed too much.
    pub fn place_now(&self, doc: &Document, start: u64, end: u64) -> Option<(u64, u64)> {
        if self.rows_current(doc) {
            return Some((start, end));
        }
        if self.rows_lost {
            return None;
        }
        let s = self.since_rows.iter().try_fold(start, start_after)?;
        let e = self.since_rows.iter().try_fold(end, end_after)?;
        (s < e && e <= doc.len()).then_some((s, e))
    }

    /// Before the rows are made again after an edit: what's open in them (and selected, and opened by a reveal),
    /// taken out of `expanded` and noted by where it is now, so the same values open again wherever they moved
    /// (`add` puts them back by their new keys).
    fn note_reopen(&mut self) {
        if self.since_rows.is_empty() || self.rows_lost || self.reopen.is_some() {
            return;
        }
        let since = &self.since_rows;
        let now = |p: u64| since.iter().try_fold(p, start_after);
        let mut r = Reopen::default();
        // the container start of each depth on the way (a range's rows are inside it)
        let mut containers: Vec<Option<u64>> = Vec::new();
        for row in &self.rows {
            containers.truncate(row.depth as usize);
            match row.key {
                NodeKey::Value(k) => {
                    containers.push(Some(row.start));
                    // (one whose start was edited keeps its key: Format replaces the whole text, and the paths stay)
                    let Some(p) = now(row.start) else { continue };
                    if row.expanded {
                        self.expanded.remove(&row.key);
                        r.values.insert(p);
                        if self.revealed.contains(&row.key) {
                            r.revealed.insert(p);
                        }
                    }
                    if self.selected == Some(NodeKey::Value(k)) {
                        (self.selected, r.selected) = (None, Some(p));
                    }
                }
                NodeKey::Bucket(id, a, b) => {
                    // (a range of the top level keeps its key: the top's id doesn't change)
                    let container = containers.last().copied().flatten();
                    containers.push(container);
                    if row.expanded && id != TOP
                        && let Some(p) = container.and_then(now)
                    {
                        self.expanded.remove(&row.key);
                        r.ranges.insert((p, a, b));
                    }
                }
            }
        }
        self.revealed.retain(|k| matches!(k, NodeKey::Bucket(TOP, ..)) || self.expanded.contains(k));
        self.reopen = Some(r);
    }

    /// Whether the path bar is for the text as it is now.
    pub fn path_current(&self, doc: &Document) -> bool {
        self.path_version == doc.version
    }

    pub fn progress(&self) -> Option<f32> {
        self.scanning.as_ref().map(|(_, j)| j.fraction()).or_else(|| self.md_scan.as_ref().map(Job::fraction))
    }

    /// Markdown: the outline of the text as it is now: read now when it's small, else in the background (None until
    /// `poll` has it).
    fn outline(&mut self, doc: &mut Document, notify: &Notify) -> Option<(Arc<mdnav::Outline>, Arc<Vec<u64>>)> {
        if let Some(o) = &self.outline {
            return Some(o.clone());
        }
        // (HTML's headings, or Markdown's)
        let scan: fn(&dyn Chunked, Option<&Ctx>) -> mdnav::Outline = if self.html { htmlnav::scan } else { mdnav::scan };
        if doc.len() <= SYNC_SCAN && doc.is_ready() {
            let o = md_outline(scan(&*doc, None));
            self.outline = Some(o.clone());
            return Some(o);
        }
        if self.md_scan.is_none() {
            let snap = doc.snapshot();
            self.md_scan = Some(Job::spawn(doc.len().max(1), notify.clone(), move |ctx| scan(&snap, Some(ctx))));
        }
        None
    }

    fn get(&self, open: Option<u64>) -> Option<Arc<Children>> {
        self.cache.get(&open).cloned()
    }

    /// Makes sure the children of `open`, which ends at `end` (as its parent's list says), are (or will be) known.
    /// Small containers are scanned now. The same scan keeps the lists of the containers on the way to `path_to` (the
    /// caret), so a path many levels deep is worked out from one pass.
    fn ensure(
        &mut self,
        doc: &mut Document,
        open: Option<u64>,
        end: u64,
        path_to: Option<u64>,
        notify: &Notify,
    ) -> Option<Arc<Children>> {
        if let Some(c) = self.get(open) {
            return Some(c);
        }
        if end.saturating_sub(open.unwrap_or(0)) <= SYNC_SCAN && doc.is_ready() {
            let mut own = None;
            for (o, ch) in scan_lists(self.xml, &*doc, open, end, u64::MAX, path_to, None) {
                let ch = Arc::new(ch);
                if o == open {
                    own = Some(ch.clone());
                }
                self.cache.insert(o, ch);
            }
            return own;
        }
        if self.scanning.is_none() {
            let snap = doc.snapshot();
            let xml = self.xml;
            let job = Job::spawn(end.max(1), notify.clone(), move |ctx| scan_lists(xml, &snap, open, end, KEEP, path_to, Some(ctx)));
            self.scanning = Some((open, job));
        }
        None
    }

    /// Picks up a finished background scan; returns true if something new is known.
    pub fn poll(&mut self) -> bool {
        if let Some(o) = self.md_scan.as_mut().and_then(|j| j.take()) {
            self.md_scan = None;
            self.outline = Some(md_outline(o));
            self.path_for = None;
            self.rows_dirty = true;
            return true;
        }
        let done = match self.scanning.as_mut() {
            Some((open, job)) => job.take().map(|ch| (*open, ch)),
            None => None,
        };
        match done {
            Some((_, lists)) => {
                self.scanning = None;
                for (open, ch) in lists {
                    if open.is_none() && ch.partial {
                        self.broken = true;
                    }
                    self.cache.insert(open, Arc::new(ch));
                }
                self.path_for = None;
                self.rows_dirty = true;
                true
            }
            None => false,
        }
    }

    /// Recomputes the path at `caret` if needed (scanning what's missing).
    pub fn update_path(&mut self, doc: &mut Document, caret: u64, notify: &Notify) {
        self.sync(doc);
        if self.path_for == Some((caret, doc.version)) {
            return;
        }
        if self.md {
            // (a big text read in the background: the old path stays meanwhile)
            let Some((o, ids)) = self.outline(doc, notify) else { return };
            let p: Vec<Step> = o.path_at(caret).into_iter().map(|i| md_step(&o, i)).collect();
            let changed = self.path.as_ref() != Some(&p);
            self.path = Some(p);
            self.path_for = Some((caret, doc.version));
            self.path_version = doc.version;
            if changed && self.follow {
                self.md_reveal(&o, &ids, caret);
            }
            return;
        }
        // the last path: for the same text, the walk takes its steps as they are where it goes the same way (what's
        // missing on the way is read in one scan, which keeps the lists of everything up to the caret)
        let old = self.path.take();
        let prev: &[Step] = match &old {
            Some(p) if self.path_version == doc.version => p,
            _ => &[],
        };
        for _ in 0..64 {
            let cache = &self.cache;
            let get = &mut |o: Option<u64>| cache.get(&o).cloned();
            let r = if self.xml {
                xmlnav::path_at(&*doc, caret, prev, get)
            } else {
                jsonnav::path_at(&*doc, caret, prev, get)
            };
            match r {
                Ok(p) => {
                    let changed = old.as_ref() != Some(&p);
                    self.path = Some(p);
                    self.path_for = Some((caret, doc.version));
                    self.path_version = doc.version;
                    if changed && self.follow {
                        self.reveal_path();
                    }
                    return;
                }
                Err((open, end)) => {
                    if self.ensure(doc, open, end, Some(caret), notify).is_none() {
                        // being scanned in the background; keep the old path meanwhile
                        break;
                    }
                }
            }
        }
        self.path = old;
    }

    /// The path at `caret` right now, even when the path bar is hidden. None while a big container on the way is
    /// still being read in the background.
    pub fn path_at_caret(&mut self, doc: &mut Document, caret: u64, notify: &Notify) -> Option<Vec<Step>> {
        self.update_path(doc, caret, notify);
        if self.path_for == Some((caret, doc.version)) { self.path.clone() } else { None }
    }

    /// The path at `caret` when it's known without reading the text in the background: the path bar's (for the caret
    /// and the text as they are), or worked out now in a small text; else None. (Format and Minify: a read started for
    /// a text about to be replaced would only compete with the task.)
    pub fn path_known(&mut self, doc: &mut Document, caret: u64, notify: &Notify) -> Option<Vec<Step>> {
        self.sync(doc);
        if self.path_for == Some((caret, doc.version)) {
            return self.path.clone();
        }
        if doc.len() <= SYNC_SCAN && doc.is_ready() {
            return self.path_at_caret(doc, caret, notify);
        }
        None
    }

    /// Go to line's path (`data[1203].name`, `["my key"][0]`; XML: `/catalog/book[3]/title`): where its value is.
    /// `Reading`: a container on the way is being read in the background (ask again once `poll` has it).
    pub fn find_path(&mut self, doc: &mut Document, text: &str, notify: &Notify) -> PathFound {
        self.sync(doc);
        if self.md {
            let Some((o, _)) = self.outline(doc, notify) else { return PathFound::Reading };
            return md_find(&o, text);
        }
        let parts = if self.xml { parse_xpath(text) } else { parse_json_path(text) };
        let Some(parts) = parts.filter(|p| !p.is_empty()) else {
            return PathFound::NotFound(if self.xml { "Type a line number or an XML path (/catalog/book[3])" } else { "Type a line number or a JSON path (data[3].name)" }.into());
        };
        let (mut open, mut end) = (None, doc.len());
        let mut k = 0;
        let mut root_entered = false;
        loop {
            let Some(ch) = self.ensure(doc, open, end, None, notify) else { return PathFound::Reading };
            // (a normal JSON document is one value: its insides are the path's first level, as the path bar shows)
            if !self.xml && open.is_none() && ch.count == 1 && !root_entered {
                root_entered = true;
                if let Some(c) = ch.get(&*doc, 0).filter(|c| is_container(doc, c.start)) {
                    (open, end) = (Some(c.start), c.end);
                    continue;
                }
            }
            let part = &parts[k];
            let found = match part {
                PathPart::Index(i) => ch.get(&*doc, *i).filter(|_| !ch.is_object || self.xml),
                PathPart::Key(key) if ch.is_object => find_child(&ch, doc, |c| c.key_range().is_some_and(|(a, b)| jsonnav::key_at(&*doc, a, b) == *key)),
                PathPart::Key(_) => None,
                // (all the children have one name: the nth is the nth child, without reading every name before it)
                PathPart::Elem(name, ord) if ch.same_names => {
                    ch.get(&*doc, ord - 1).filter(|c| xmlnav::name_at(&*doc, c.start) == *name)
                }
                PathPart::Elem(name, ord) => {
                    let mut n = 0;
                    find_child(&ch, doc, |c| {
                        if xmlnav::name_at(&*doc, c.start) == *name {
                            n += 1;
                        }
                        n == *ord
                    })
                }
            };
            let Some(c) = found else {
                let here = parts[..k].iter().map(PathPart::label).collect::<Vec<_>>().join("");
                return PathFound::NotFound(format!("No {} {}", part.label(), if here.is_empty() { "at the top".to_string() } else { format!("in {here}") }));
            };
            k += 1;
            let container = self.xml || is_container(doc, c.start);
            if k == parts.len() {
                return PathFound::At(c.start, c.end, container);
            }
            if !container {
                let here = parts[..k].iter().map(PathPart::label).collect::<Vec<_>>().join("");
                return PathFound::NotFound(format!("{here} has nothing inside"));
            }
            (open, end) = (Some(c.start), c.end);
        }
    }

    /// Expands the tree down to the caret's node and selects it. What the last reveal opened closes again (unless the
    /// user opened or closed it since), so following the caret through thousands of records doesn't leave them all
    /// open (and the tree slow to rebuild).
    fn reveal_path(&mut self) {
        // (no further than the tree shows)
        let Some(path) = self.path.as_ref().map(|p| p.iter().take(TREE_DEPTH_MAX as usize).cloned().collect::<Vec<_>>()) else { return };
        for k in std::mem::take(&mut self.revealed) {
            self.expanded.remove(&k);
        }
        let mut id = TOP;
        // the tree's depth so far (ranges count as levels too)
        let mut depth = 0u16;
        for (n, st) in path.iter().enumerate() {
            if let Some(ch) = self.get(st.parent) {
                // ranges containing this index
                let (mut a, mut b) = (0u64, ch.count);
                while b - a > BUCKET && st.index < b && depth + 1 < TREE_DEPTH_MAX {
                    let size = bucket_size(b - a);
                    let s = a + (st.index - a) / size * size;
                    let e = (s + size).min(b);
                    self.open_by_reveal(NodeKey::Bucket(id, s, e));
                    (a, b, depth) = (s, e, depth + 1);
                }
            }
            id = self.child_id(id, st.key.as_deref(), st.index);
            self.selected = Some(NodeKey::Value(id));
            if n + 1 == path.len() || depth + 1 >= TREE_DEPTH_MAX {
                break;
            }
            self.open_by_reveal(NodeKey::Value(id));
            depth += 1;
        }
        self.rows_dirty = true;
    }

    /// Markdown: selects the innermost heading around the caret, opening the closed sections it's in (closed again by
    /// the next reveal, as JSON's are).
    fn md_reveal(&mut self, o: &mdnav::Outline, ids: &[u64], caret: u64) {
        let before = std::mem::take(&mut self.revealed);
        self.collapsed.extend(before.iter().copied());
        let path = o.path_at(caret);
        self.selected = path.last().map(|&i| NodeKey::Value(ids[i]));
        for &i in path.iter().rev().skip(1) {
            let k = NodeKey::Value(ids[i]);
            if self.collapsed.remove(&k) {
                self.revealed.push(k);
            }
        }
        // (the rows are made again only when a section opened or closed: a text can have 100,000 headings)
        if self.revealed != before {
            self.rows_dirty = true;
        }
    }

    fn open_by_reveal(&mut self, key: NodeKey) {
        if self.expanded.insert(key) {
            self.revealed.push(key);
        }
    }

    /// The container whose children form the tree's first level (the root object or array of a normal JSON
    /// document, also when the file is cut short; None for JSON Lines, and for XML, whose root element has a name to
    /// show).
    fn root_open(&self, doc: &Document) -> Option<u64> {
        if self.xml {
            return None;
        }
        let top = self.get(None)?;
        let root = top.items.first().filter(|_| top.count == 1)?;
        matches!(doc.byte_at(root.start), Some(b'{' | b'[')).then_some(root.start)
    }

    pub fn toggle(&mut self, key: NodeKey) {
        // (Markdown's sections start open: what's noted is the closed ones)
        let set = if self.md { &mut self.collapsed } else { &mut self.expanded };
        if !set.remove(&key) {
            set.insert(key);
        }
        self.revealed.retain(|k| *k != key);
        self.rows_dirty = true;
    }

    pub fn mark_dirty(&mut self) {
        self.rows_dirty = true;
    }

    /// Rebuilds the visible rows of the tree if anything changed (the old rows stay until the new ones are ready).
    pub fn rows(&mut self, doc: &mut Document, notify: &Notify) {
        self.sync(doc);
        if !self.rows_dirty {
            return;
        }
        self.rows_dirty = false;
        if self.md {
            let Some((o, ids)) = self.outline(doc, notify) else {
                self.rows_dirty = true;
                return;
            };
            self.rows = self.md_rows(&o, &ids);
            self.rows_version = doc.version;
            (self.since_rows, self.rows_lost) = (Vec::new(), false);
            return;
        }
        self.note_reopen();
        let Some(top) = self.ensure(doc, None, doc.len(), None, notify) else {
            self.rows_dirty = true;
            return;
        };
        let (open, list) = match self.root_open(doc) {
            Some(r) => {
                let end = top.items.first().map_or(r, |c| c.end);
                match self.ensure(doc, Some(r), end, None, notify) {
                    Some(l) => (Some(r), l),
                    None => {
                        self.rows_dirty = true;
                        return;
                    }
                }
            }
            None => (None, top),
        };
        if self.xml && !self.root_opened && list.count == 1 {
            // the root element starts open
            self.root_opened = true;
            if list.items.first().is_some_and(xmlnav::has_elements) {
                self.expanded.insert(NodeKey::Value(self.child_id(TOP, None, 0)));
            }
        }
        let n = list.count;
        let mut out = Vec::new();
        self.add(doc, notify, open, TOP, &list, 0, n, 0, &mut out);
        self.rows = out;
        self.rows_version = doc.version;
        (self.since_rows, self.rows_lost) = (Vec::new(), false);
        if !self.rows_dirty {
            self.reopen = None;
        }
    }

    /// Markdown's rows: every heading, under the one it comes under, but none inside a closed section.
    fn md_rows(&self, o: &mdnav::Outline, ids: &[u64]) -> Vec<Row> {
        let hs = &o.headings;
        let mut depth: Vec<u16> = Vec::with_capacity(hs.len());
        let mut out = Vec::new();
        // (the depth of a closed section being passed over)
        let mut closed: Option<u16> = None;
        for (i, h) in hs.iter().enumerate() {
            let d = h.parent.map_or(0, |p| depth[p] + 1);
            depth.push(d);
            match closed {
                Some(c) if d > c => continue,
                _ => closed = None,
            }
            let key = NodeKey::Value(ids[i]);
            let expandable = hs.get(i + 1).is_some_and(|n| n.parent == Some(i));
            let expanded = expandable && !self.collapsed.contains(&key);
            if expandable && !expanded {
                closed = Some(d);
            }
            out.push(Row {
                key,
                depth: d,
                label: md_label(h),
                is_key: true,
                kind: Some(Kind::Heading),
                preview: String::new(),
                expandable,
                expanded,
                start: h.start,
                end: h.end,
                loading: false,
            });
        }
        if o.more {
            out.push(empty_row(0, &format!("(the first {} headings)", mdnav::HEADINGS_MAX)));
        }
        out
    }

    /// Adds the rows of children `a..b` of the container at `open` (whose node id is `id`).
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        doc: &mut Document,
        notify: &Notify,
        open: Option<u64>,
        id: u64,
        list: &Arc<Children>,
        a: u64,
        b: u64,
        depth: u16,
        out: &mut Vec<Row>,
    ) {
        if b - a > BUCKET {
            let size = bucket_size(b - a);
            let mut s = a;
            while s < b {
                let e = (s + size).min(b);
                let key = NodeKey::Bucket(id, s, e);
                if let (Some(r), Some(o)) = (&mut self.reopen, open)
                    && r.ranges.remove(&(o, s, e))
                {
                    self.expanded.insert(key);
                }
                let expanded = self.expanded.contains(&key);
                let start = list.get(&*doc, s).map_or(0, |c| c.first());
                let end = list.get(&*doc, e - 1).map_or(start, |c| c.end);
                // (XML counts elements from 1, as its paths do: `book[1]` is the first)
                let label = if self.xml { format!("[{} … {}]", s + 1, e) } else { format!("[{} … {}]", s, e - 1) };
                out.push(Row {
                    key,
                    depth,
                    label,
                    is_key: false,
                    kind: None,
                    preview: String::new(),
                    expandable: true,
                    expanded,
                    start,
                    end,
                    loading: false,
                });
                if expanded && depth + 1 < TREE_DEPTH_MAX {
                    self.add(doc, notify, open, id, list, s, e, depth + 1, out);
                } else if expanded {
                    out.push(empty_row(depth + 1, "(deeper levels aren't shown)"));
                }
                s = e;
            }
            return;
        }
        for (k, c) in list.range(&*doc, a, b).into_iter().enumerate() {
            let i = a + k as u64;
            let ((kind, preview), name) = if self.xml {
                (xmlnav::preview(&*doc, &c, 80), Some(xmlnav::name_at(&*doc, c.start)))
            } else {
                (jsonnav::preview(&*doc, &c, 80), c.key_range().map(|(ka, kb)| jsonnav::key_at(&*doc, ka, kb)))
            };
            let (label, is_key) = match &name {
                Some(k) => (jsonnav::key_label(k), true),
                None => (format!("[{i}]"), false),
            };
            let child = self.child_id(id, name.as_deref(), i);
            let key = NodeKey::Value(child);
            if let Some(r) = &mut self.reopen {
                // (open before the edit, wherever it is now)
                if r.values.remove(&c.start) {
                    self.expanded.insert(key);
                    if r.revealed.remove(&c.start) {
                        self.revealed.push(key);
                    }
                }
                if r.selected == Some(c.start) {
                    (r.selected, self.selected) = (None, Some(key));
                }
            }
            let expandable = kind.is_container();
            let expanded = expandable && self.expanded.contains(&key);
            let size = c.end - c.start;
            let preview = match () {
                _ if !kind.is_container() || size <= 64 * 1024 => preview,
                _ if self.xml && !preview.is_empty() => format!("{preview}  {}", size_text(size)),
                _ => size_text(size),
            };
            out.push(Row {
                key,
                depth,
                label,
                is_key,
                kind: Some(kind),
                preview,
                expandable,
                expanded,
                start: c.start,
                end: c.end,
                loading: false,
            });
            if expanded && depth + 1 >= TREE_DEPTH_MAX {
                out.push(empty_row(depth + 1, "(deeper levels aren't shown)"));
            } else if expanded {
                match self.ensure(doc, Some(c.start), c.end, None, notify) {
                    Some(sub) => {
                        let n = sub.count;
                        if n == 0 {
                            out.push(empty_row(depth + 1, if kind == Kind::Object { "(no keys)" } else { "(empty)" }));
                        }
                        self.add(doc, notify, Some(c.start), child, &sub, 0, n, depth + 1, out);
                    }
                    None => {
                        let mut r = empty_row(depth + 1, "Reading…");
                        r.loading = true;
                        out.push(r);
                        self.rows_dirty = true;
                    }
                }
            }
        }
    }
}

/// A Markdown outline with each heading's node id: by the one it comes under and its text (and which of its
/// sub-headings of that text it is: two "Example" sections stay apart), so a section closed stays closed while the
/// text around it changes.
fn md_outline(o: mdnav::Outline) -> (Arc<mdnav::Outline>, Arc<Vec<u64>>) {
    let mut ids: Vec<u64> = Vec::with_capacity(o.headings.len());
    // (by a hash of the parent's id and the text: FNV-1a, quick on short texts; two texts with the same hash count
    // as one there, which only numbers them apart)
    let mut seen: HashMap<u64, u64, std::hash::BuildHasherDefault<crate::core::lines::Passed>> =
        HashMap::with_capacity_and_hasher(o.headings.len(), Default::default());
    for h in &o.headings {
        let parent = h.parent.map_or(TOP, |p| ids[p]);
        let fnv = h.text.bytes().fold(parent ^ 0xcbf2_9ce4_8422_2325, |k, c| (k ^ c as u64).wrapping_mul(0x100_0000_01b3));
        let key = mix(fnv);
        let n = seen.entry(key).or_insert(0);
        ids.push(mix(key ^ n.wrapping_mul(0x9e37_79b9_7f4a_7c15)) | 1);
        *n += 1;
    }
    drop(seen);
    (Arc::new(o), Arc::new(ids))
}

/// Spreads a hash's bits (SplitMix64's finish).
fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A heading's row and path step say its text (an empty one its `#`s).
fn md_label(h: &mdnav::Heading) -> String {
    if h.text.is_empty() { "#".repeat(h.level as usize) } else { h.text.clone() }
}

fn md_step(o: &mdnav::Outline, i: usize) -> Step {
    let h = &o.headings[i];
    Step { index: h.index, key: Some(md_label(h)), start: h.start, end: h.end, parent: h.parent.map(|p| o.headings[p].start), ord: 0 }
}

/// Go to line in Markdown: the first heading that says `text` (any case; `#`s before it don't count), else the first
/// that starts with it.
fn md_find(o: &mdnav::Outline, text: &str) -> PathFound {
    let want = text.trim().trim_start_matches('#').trim().to_lowercase();
    let hs = &o.headings;
    let found = hs
        .iter()
        .find(|h| h.text.to_lowercase() == want)
        .or_else(|| hs.iter().find(|h| h.text.to_lowercase().starts_with(&want)))
        .filter(|_| !want.is_empty());
    match found {
        Some(h) => PathFound::At(h.start, h.end, true),
        None => PathFound::NotFound(format!("Type a line number or a heading: there's no heading “{}”", text.trim())),
    }
}

fn empty_row(depth: u16, text: &str) -> Row {
    Row {
        key: NodeKey::Bucket(u64::MAX, u64::MAX, u64::MAX),
        depth,
        label: text.into(),
        is_key: false,
        kind: None,
        preview: String::new(),
        expandable: false,
        expanded: false,
        start: 0,
        end: 0,
        loading: false,
    }
}

/// What `Structure::find_path` came to: the value's range (and whether it's a container), why there's none, or
/// still reading.
#[derive(Debug, PartialEq, Eq)]
pub enum PathFound {
    At(u64, u64, bool),
    NotFound(String),
    Reading,
}

/// One step of a path typed in Go to line.
#[derive(Debug, PartialEq, Eq)]
enum PathPart {
    Key(String),
    Index(u64),
    /// XML: an element by its name, the `n`th of that name (from 1).
    Elem(String, u64),
}

impl PathPart {
    fn label(&self) -> String {
        match self {
            PathPart::Key(k) => format!(".{k}"),
            PathPart::Index(i) => format!("[{i}]"),
            PathPart::Elem(n, 1) => format!("/{n}"),
            PathPart::Elem(n, o) => format!("/{n}[{o}]"),
        }
    }
}

fn is_container(doc: &Document, start: u64) -> bool {
    matches!(doc.byte_at(start), Some(b'{' | b'['))
}

/// The first child of `ch` (in order) that `f` says yes to, read a few thousand at a time.
fn find_child(ch: &Children, doc: &Document, mut f: impl FnMut(&jsonnav::Child) -> bool) -> Option<jsonnav::Child> {
    let mut a = 0;
    while a < ch.count {
        let b = (a + 4096).min(ch.count);
        if let Some(c) = ch.range(doc, a, b).into_iter().find(|c| f(c)) {
            return Some(c);
        }
        a = b;
    }
    None
}

/// `data[1203].name`, `$.data[0]`, `["my key"]`, `.a.b` (as Copy JSON path writes them, and JSONPath's `$`).
fn parse_json_path(text: &str) -> Option<Vec<PathPart>> {
    let t = text.trim();
    let t = t.strip_prefix('$').unwrap_or(t);
    let b: Vec<char> = t.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            '.' => i += 1,
            '[' => {
                let close = b[i..].iter().position(|&c| c == ']')? + i;
                let inner: String = b[i + 1..close].iter().collect();
                let inner = inner.trim();
                if let Some(q) = inner.chars().next().filter(|&c| c == '"' || c == '\'') {
                    // a quoted key: up to its closing quote (`\` escapes), which may be past the first `]`
                    let mut key = String::new();
                    let mut j = i + 1;
                    while j < b.len() && b[j] != q {
                        j += 1;
                    }
                    j += 1;
                    while j < b.len() && b[j] != q {
                        if b[j] == '\\' && j + 1 < b.len() {
                            // (`\'` in single quotes is the quote; the rest are JSON's escapes, decoded below)
                            if b[j + 1] != '\'' {
                                key.push('\\');
                            }
                            j += 1;
                        }
                        key.push(b[j]);
                        j += 1;
                    }
                    let close = b[j..].iter().position(|&c| c == ']')? + j;
                    // (`\n`, `\"`, `\u00e9`… as the key is in the file: Copy JSON path writes them so)
                    out.push(PathPart::Key(jsonnav::key_text(format!("\"{key}\"").as_bytes())));
                    i = close + 1;
                } else {
                    out.push(PathPart::Index(inner.parse().ok()?));
                    i = close + 1;
                }
            }
            _ => {
                let s = i;
                while i < b.len() && b[i] != '.' && b[i] != '[' {
                    i += 1;
                }
                out.push(PathPart::Key(b[s..i].iter().collect::<String>().trim().to_string()));
            }
        }
    }
    Some(out)
}

/// `/catalog/book[3]/title` (as Copy XML path writes it; the leading `/` may be left out).
fn parse_xpath(text: &str) -> Option<Vec<PathPart>> {
    let mut out = Vec::new();
    for step in text.trim().split('/').filter(|s| !s.is_empty()) {
        let (name, ord) = match step.split_once('[') {
            Some((n, rest)) => (n, rest.strip_suffix(']')?.trim().parse::<u64>().ok().filter(|&o| o > 0)?),
            None => (step, 1),
        };
        if name.is_empty() || name.contains(char::is_whitespace) {
            return None;
        }
        // (`*[n]`: the nth child, whatever its name, as Copy XML path writes it in a huge list of mixed names)
        if name == "*" {
            out.push(PathPart::Index(ord - 1));
            continue;
        }
        out.push(PathPart::Elem(name.to_string(), ord));
    }
    Some(out)
}

/// A size as the status bar says it ("1.5 MB").
fn size_text(n: u64) -> String {
    const K: f64 = 1024.0;
    let f = n as f64;
    if f < K {
        format!("{n} bytes")
    } else if f < K * K {
        format!("{:.1} KB", f / K)
    } else if f < K * K * K {
        format!("{:.1} MB", f / K / K)
    } else {
        format!("{:.2} GB", f / K / K / K)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_xpaths_are_read_back() {
        // (`*[n]`: what Copy XML path writes for a step in a huge list of mixed names)
        assert_eq!(parse_xpath("/rows/*[130002]"), Some(vec![PathPart::Elem("rows".into(), 1), PathPart::Index(130001)]));
        assert_eq!(parse_xpath("/catalog/book[3]"), Some(vec![PathPart::Elem("catalog".into(), 1), PathPart::Elem("book".into(), 3)]));
        assert_eq!(parse_xpath("/rows/*[0]"), None);
    }
    use crate::core::document::{EditKind, Sel};

    fn notify() -> Notify {
        Arc::new(|| {})
    }

    fn row(s: &Structure, label: &str) -> Option<Row> {
        s.rows.iter().find(|r| r.label == label).cloned()
    }

    fn edit(d: &mut Document, at: u64, text: &[u8]) {
        d.begin(EditKind::Other, Sel::at(at));
        d.insert(at, text);
        d.end(Sel::at(at));
    }

    fn wait(s: &mut Structure) {
        while s.busy() {
            s.poll();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn markdown_headings_are_the_tree() {
        let n = notify();
        let mut d = Document::from_text(b"# A\ntext\n## B\n### C\n## D\n# E\n");
        let mut s = Structure::default();
        s.set_lang(Lang::Markdown);
        let labels = |s: &Structure| {
            s.rows.iter().map(|r| format!("{}{}", r.label, if r.expanded { "+" } else { "" })).collect::<Vec<_>>().join(" ")
        };
        s.rows(&mut d, &n);
        assert_eq!(labels(&s), "A+ B+ C D E");
        // a closed section stays closed while the text before it changes
        s.toggle(row(&s, "B").unwrap().key);
        s.rows(&mut d, &n);
        assert_eq!(labels(&s), "A+ B D E");
        edit(&mut d, 0, b"intro\n");
        s.rows(&mut d, &n);
        assert_eq!(labels(&s), "A+ B D E");
        // following the caret into it opens it, until the caret moves on
        s.follow = true;
        s.update_path(&mut d, 22, &n);
        s.rows(&mut d, &n);
        assert_eq!(labels(&s), "A+ B+ C D E");
        assert_eq!(s.selected, Some(row(&s, "C").unwrap().key));
        assert_eq!(s.path_text(s.path.as_ref().unwrap()), "A › B › C");
        s.update_path(&mut d, 33, &n);
        s.rows(&mut d, &n);
        assert_eq!(labels(&s), "A+ B D E");
        // Go to line takes a heading's text
        assert!(matches!(s.find_path(&mut d, "## d", &n), PathFound::At(26, 31, true)));
        assert!(matches!(s.find_path(&mut d, "nothing", &n), PathFound::NotFound(_)));
        // a click on a heading's row puts the caret at its start (a section is a container)
        assert!(row(&s, "D").unwrap().kind.is_some_and(|k| k.is_container()));
    }

    #[test]
    fn html_headings_are_the_tree() {
        let n = notify();
        let mut d = Document::from_text(b"<h1>A</h1>\n<p>x</p>\n<h2>B &amp; C</h2>\n<!-- <h2>no</h2> -->\n<h3>D</h3>\n<h1>E</h1>\n");
        let mut s = Structure::default();
        s.set_lang(Lang::Html);
        assert!(s.is_markdown() && s.is_html());
        s.rows(&mut d, &n);
        let labels = s.rows.iter().map(|r| r.label.clone()).collect::<Vec<_>>().join(" | ");
        assert_eq!(labels, "A | B & C | D | E");
        s.update_path(&mut d, 34, &n);
        assert_eq!(s.path_text(s.path.as_ref().unwrap()), "A › B & C");
        assert!(matches!(s.find_path(&mut d, "e", &n), PathFound::At(_, _, true)));
        // (another language forgets the outline)
        s.set_lang(Lang::Markdown);
        assert!(!s.is_html() && s.rows.is_empty());
    }

    /// `SLATE_MD_FILE=<file> cargo test --release --lib markdown_speed -- --ignored --nocapture`: the outline's
    /// parts against counting the lines alone (best of 5, ms).
    #[test]
    #[ignore]
    fn markdown_speed() {
        // (`SLATE_HTML_FILE=<file>` instead: an HTML page's headings, `core::htmlnav`)
        let html = std::env::var_os("SLATE_HTML_FILE");
        let Some(p) = html.clone().or_else(|| std::env::var_os("SLATE_MD_FILE")) else { return };
        let read: fn(&dyn Chunked, Option<&Ctx>) -> mdnav::Outline = if html.is_some() { htmlnav::scan } else { mdnav::scan };
        let mut d = Document::from_text(&std::fs::read(p).unwrap());
        let best = |f: &mut dyn FnMut()| {
            (0..5)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .fold(f64::MAX, f64::min)
        };
        let mut lines = 0u64;
        let count = best(&mut || {
            lines = 0;
            d.chunked(0, d.len(), &mut |c| {
                lines += memchr::memchr_iter(b'\n', c).count() as u64;
                true
            });
        });
        let mut o = mdnav::Outline::default();
        let scan = best(&mut || o = read(&d, None));
        let mut ids = (Arc::new(o.clone()), Arc::new(Vec::new()));
        let outline = best(&mut || ids = md_outline(o.clone()));
        let s = Structure { md: true, html: html.is_some(), ..Default::default() };
        let mut rows = Vec::new();
        let made = best(&mut || rows = s.md_rows(&ids.0, &ids.1));
        let len = d.len();
        let path = best(&mut || {
            for k in 0..1000 {
                std::hint::black_box(ids.0.path_at(len / 1000 * k));
            }
        });
        // what the panel does after a pause in the typing: the outline read again, the path, the rows
        let n = notify();
        let mut s = Structure::default();
        s.set_lang(if html.is_some() { Lang::Html } else { Lang::Markdown });
        s.follow = true;
        let mut k = 0;
        let pause = best(&mut || {
            k += 1;
            edit(&mut d, len / 2, b"x");
            s.update_path(&mut d, len / 2 + k, &n);
            s.rows(&mut d, &n);
            wait(&mut s);
            s.rows(&mut d, &n);
        });
        println!(
            "{} MB, {lines} lines, {} headings{}: count lines {count:.1}, scan {scan:.1}, ids {outline:.1}, rows {made:.1} \
             ({} rows), 1000 paths {path:.2}, after an edit {pause:.1}",
            len / 1_000_000,
            o.headings.len(),
            if o.more { " (more)" } else { "" },
            rows.len()
        );
    }

    #[test]
    fn open_nodes_stay_open_across_edits() {
        let n = notify();
        let mut d = Document::from_text(br#"{"meta": {"n": 3}, "data": [{"id": 1}, {"id": 2}]}"#);
        let mut s = Structure::default();
        s.rows(&mut d, &n);
        s.toggle(row(&s, "data").unwrap().key);
        s.rows(&mut d, &n);
        assert!(row(&s, "[1]").is_some());
        // everything after the edit moves, but "data" is still the same node
        edit(&mut d, 15, b"12");
        s.rows(&mut d, &n);
        assert!(row(&s, "data").unwrap().expanded);
        assert_eq!(row(&s, "[1]").unwrap().start, d.len() - 11);
    }

    #[test]
    fn an_open_element_stays_open_when_one_is_put_before_it() {
        let n = notify();
        let mut d = Document::from_text(br#"{"data": [{"id": 1}, {"id": 2, "tags": ["a"]}], "end": 0}"#);
        let mut s = Structure::default();
        let sync = |s: &mut Structure, d: &mut Document| s.edited(&d.take_changes());
        s.rows(&mut d, &n);
        s.toggle(row(&s, "data").unwrap().key);
        s.rows(&mut d, &n);
        s.toggle(row(&s, "[1]").unwrap().key);
        s.rows(&mut d, &n);
        s.toggle(row(&s, "tags").unwrap().key);
        s.rows(&mut d, &n);
        let old = row(&s, "[1]").unwrap();
        // an element put before them all
        edit(&mut d, 10, br#"{"id": 0}, "#);
        sync(&mut s, &mut d);
        // while the rows are the old ones, a click on one goes to where its value is now
        assert!(!s.rows_current(&d));
        let (a, b) = s.place_now(&d, old.start, old.end).unwrap();
        assert_eq!(&d.read(a, b)[..8], br#"{"id": 2"#);
        s.mark_dirty();
        s.rows(&mut d, &n);
        let labels: Vec<(String, bool)> = s.rows.iter().map(|r| (r.label.clone(), r.expanded)).collect();
        let want = [("data", true), ("[0]", false), ("[1]", false), ("[2]", true), ("id", false), ("tags", true), ("[0]", false), ("end", false)];
        assert_eq!(labels, want.map(|(l, e)| (l.to_string(), e)));
        // Format: the whole text replaced, what's open stays open by its path
        d.begin(EditKind::Other, Sel::at(0));
        let all = d.read(0, d.len());
        d.delete(0, d.len());
        d.insert(0, &all);
        d.end(Sel::at(0));
        sync(&mut s, &mut d);
        s.mark_dirty();
        s.rows(&mut d, &n);
        assert_eq!(s.rows.iter().map(|r| (r.label.clone(), r.expanded)).collect::<Vec<_>>(), want.map(|(l, e)| (l.to_string(), e)));
        // the element it was before is gone: its rows go nowhere
        let gone = row(&s, "[1]").unwrap();
        d.begin(EditKind::Other, Sel::at(gone.start));
        d.delete(gone.start, gone.end);
        d.end(Sel::at(gone.start));
        sync(&mut s, &mut d);
        assert_eq!(s.place_now(&d, gone.start + 1, gone.end), None);
    }

    #[test]
    fn following_the_caret_doesnt_leave_everything_open() {
        let n = notify();
        let text: String = (0..500).map(|i| format!("{{\"i\":{i},\"v\":[1,2]}}\n")).collect();
        let mut d = Document::from_text(text.as_bytes());
        let mut s = Structure { follow: true, ..Default::default() };
        let user = NodeKey::Value(node_id(TOP, None, 7));
        s.toggle(user);
        for i in [3, 250, 499] {
            let caret = text.find(&format!("\"i\":{i},")).unwrap() + 5;
            s.update_path(&mut d, caret as u64, &n);
            assert_eq!(jsonnav::path_string(s.path.as_ref().unwrap()), format!("[{i}].i"));
        }
        // the last record and the range holding it, and what the user opened
        let want: HashSet<NodeKey> = [user, NodeKey::Value(node_id(TOP, None, 499)), NodeKey::Bucket(TOP, 400, 500)].into();
        assert_eq!(s.expanded, want);
        assert_eq!(s.selected, Some(NodeKey::Value(node_id(node_id(TOP, None, 499), Some("i"), 0))));
    }

    #[test]
    fn a_file_cut_short_still_shows_its_tree() {
        let n = notify();
        let mut d = Document::from_text(br#"{"a": 1, "b": [1, 2"#);
        let mut s = Structure::default();
        s.rows(&mut d, &n);
        assert_eq!(s.rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        s.update_path(&mut d, 18, &n);
        assert_eq!(jsonnav::path_string(s.path.as_ref().unwrap()), "b[1]");
    }

    #[test]
    fn paths_typed_in_go_to_line_are_found() {
        let n = notify();
        let text = br#"{"meta": {"n": 3}, "data": [{"id": 1}, {"id": 2, "tags": ["x", "y"]}], "my key": [true], "1234": null}"#;
        let mut d = Document::from_text(text);
        let mut s = Structure::default();
        let at = |s: &mut Structure, d: &mut Document, p: &str| match s.find_path(d, p, &n) {
            PathFound::At(a, b, _) => String::from_utf8_lossy(&d.read(a, b)).into_owned(),
            other => format!("{other:?}"),
        };
        assert_eq!(at(&mut s, &mut d, "data[1].tags[1]"), "\"y\"");
        assert_eq!(at(&mut s, &mut d, "$.meta.n"), "3");
        assert_eq!(at(&mut s, &mut d, r#"["my key"][0]"#), "true");
        assert_eq!(at(&mut s, &mut d, r#"["1234"]"#), "null");
        assert_eq!(
            parse_json_path(r#"["a\nb"]['it\'s']["say \"hi\""]["caf\u00e9"]"#),
            Some(vec![PathPart::Key("a\nb".into()), PathPart::Key("it's".into()), PathPart::Key("say \"hi\"".into()), PathPart::Key("café".into())])
        );
        assert_eq!(at(&mut s, &mut d, "data[1]"), r#"{"id": 2, "tags": ["x", "y"]}"#);
        assert_eq!(at(&mut s, &mut d, "data[5]"), r#"NotFound("No [5] in .data")"#);
        assert_eq!(at(&mut s, &mut d, "meta.n.x"), r#"NotFound(".meta.n has nothing inside")"#);
        assert!(matches!(s.find_path(&mut d, "data[", &n), PathFound::NotFound(_)));
        // XML
        let mut d = Document::from_text(br#"<catalog><book id="1"><title>A</title></book><book id="2"><title>B</title></book></catalog>"#);
        let mut s = Structure::default();
        s.set_lang(Lang::Xml);
        assert_eq!(at(&mut s, &mut d, "/catalog/book[2]/title"), "<title>B</title>");
        assert_eq!(at(&mut s, &mut d, "catalog/book"), r#"<book id="1"><title>A</title></book>"#);
        assert_eq!(at(&mut s, &mut d, "/catalog/book[3]"), r#"NotFound("No /book[3] in /catalog")"#);
    }

    fn labels(s: &Structure) -> Vec<&str> {
        s.rows.iter().map(|r| r.label.as_str()).collect()
    }

    #[test]
    fn xml_documents_show_their_elements() {
        let n = notify();
        let text = "<?xml version=\"1.0\"?>\n<catalog>\n  <book id=\"1\"><title>A</title></book>\n  <book id=\"2\"><title>B</title></book>\n</catalog>\n";
        let mut d = Document::from_text(text.as_bytes());
        let mut s = Structure::default();
        s.set_lang(Lang::Xml);
        s.rows(&mut d, &n);
        // the root element starts open
        assert_eq!(labels(&s), ["catalog", "book", "book"]);
        assert_eq!((s.rows[1].kind, s.rows[1].preview.as_str()), (Some(Kind::Element), "id=\"1\""));
        s.follow = true;
        s.update_path(&mut d, text.find("B<").unwrap() as u64, &n);
        assert_eq!(s.path_text(s.path.as_ref().unwrap()), "/catalog/book[2]/title");
        s.rows(&mut d, &n);
        assert_eq!(labels(&s), ["catalog", "book", "book", "title"]);
        assert_eq!((s.rows[3].kind, s.rows[3].preview.as_str()), (Some(Kind::Leaf), "B"));
        assert_eq!(s.selected, Some(s.rows[3].key));
        // the root closed by the user stays closed
        s.toggle(s.rows[0].key);
        s.rows(&mut d, &n);
        assert_eq!(labels(&s), ["catalog"]);
        // read as JSON, it's another document
        s.set_lang(Lang::Json);
        assert!(s.rows.is_empty() && s.path.is_none());
    }

    #[test]
    fn deep_paths_are_worked_out_in_one_go() {
        let n = notify();
        let deep = 20_000;
        let docs = [
            (Lang::Xml, format!("{}x{}", "<a>".repeat(deep), "</a>".repeat(deep))),
            (Lang::Json, format!("{}1{}", "[".repeat(deep), "]".repeat(deep))),
        ];
        for (lang, text) in docs {
            let mut d = Document::from_text(text.as_bytes());
            let mut s = Structure::default();
            s.set_lang(lang);
            // (in the innermost one)
            let caret = text.find(['x', '1']).unwrap() as u64 + 1;
            let start = std::time::Instant::now();
            s.update_path(&mut d, caret, &n);
            assert_eq!(s.path.as_ref().map(|p| p.len()), Some(deep), "{lang:?}");
            // the caret moving inside it: the path's steps are taken as they were
            s.update_path(&mut d, caret - 1, &n);
            assert!(s.path_current(&d) && s.path.as_ref().unwrap().len() == deep);
            // the panel, following the caret, opens only as many levels as the tree shows
            let mut s = Structure::default();
            s.set_lang(lang);
            s.follow = true;
            s.update_path(&mut d, caret, &n);
            s.rows(&mut d, &n);
            assert!(s.rows.len() <= TREE_DEPTH_MAX as usize + 2, "{lang:?}: {} rows", s.rows.len());
            assert!(s.rows.iter().any(|r| Some(r.key) == s.selected));
            assert!(start.elapsed().as_secs_f64() < 2.0, "{lang:?}: {:?}", start.elapsed());
        }
    }

    #[test]
    fn a_big_xml_document_is_read_in_the_background() {
        let n = notify();
        let items: String = (0..150_000).map(|i| format!("<item n=\"{i}\">text {i}</item>\n")).collect();
        let text = format!("<items>\n{items}</items>\n");
        assert!(text.len() as u64 > SYNC_SCAN);
        let mut d = Document::from_text(text.as_bytes());
        let mut s = Structure::default();
        s.set_lang(Lang::Xml);
        let caret = text.find("text 123456<").unwrap() as u64;
        while s.path.is_none() || s.rows.is_empty() {
            s.update_path(&mut d, caret, &n);
            s.rows(&mut d, &n);
            wait(&mut s);
        }
        assert_eq!(s.path_text(s.path.as_ref().unwrap()), "/items/item[123457]");
        // (counted from 1, as the path is)
        assert_eq!(labels(&s)[..3], ["items", "[1 … 10000]", "[10001 … 20000]"]);
    }

    #[test]
    fn rows_and_path_stay_while_a_big_document_is_read_again() {
        let n = notify();
        let items: Vec<String> = (0..200_000).map(|i| format!("{{\"id\": {i}, \"name\": \"n{i}\"}}")).collect();
        let text = format!("{{\"meta\": 1, \"data\": [{}]}}", items.join(", "));
        assert!(text.len() as u64 > SYNC_SCAN);
        let mut d = Document::from_text(text.as_bytes());
        let mut s = Structure::default();
        let caret = text.find("\"n7\"").unwrap() as u64 + 1;
        while s.path.is_none() || s.rows.is_empty() {
            s.update_path(&mut d, caret, &n);
            s.rows(&mut d, &n);
            wait(&mut s);
        }
        let before = (s.rows.clone().len(), s.path.clone());
        edit(&mut d, 10, b"0");
        s.update_path(&mut d, caret + 1, &n);
        s.rows(&mut d, &n);
        assert!(s.busy(), "a big document is read again in the background");
        assert_eq!((s.rows.len(), s.path.clone()), before);
        wait(&mut s);
        s.update_path(&mut d, caret + 1, &n);
        s.rows(&mut d, &n);
        assert_eq!(jsonnav::path_string(s.path.as_ref().unwrap()), "data[7].name");
    }
}
