//! The application window's state, layout and painting. Input handling, commands and file work are in
//! `actions.rs`; the window procedure and message loop in `mod.rs`.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_LINE_SPACING_METHOD_UNIFORM,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_RANGE, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
    IDWriteTextFormat,
};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::core::document::{Document, Sel};
use crate::core::io::{SaveError, Saved};
use crate::core::job::{Job, Notify};
use crate::core::lines::LineOp;
use crate::core::search::Found;
use crate::core::source::Source;
use crate::core::text::{Encoding, Eol};
pub use crate::edit::{group, plural};

use super::commands::{Cmd, MENU_KEYS, MENU_TITLES};
use super::update::Release;
pub use super::editor::Indent;
use super::editor::{Counts, Ctx, Geom, Style, View};
use super::findbar::{self, FindBar};
use super::gfx::{Align, Gfx, Rect, font_info, rgb};
use super::highlight::Lang;
use super::settings::{Settings, ThemeMode};
use super::theme::{Theme, high_contrast_on, metrics, system_accent, system_prefers_dark};
use super::win;
use crate::split::Look;

pub type Cell = Rc<RefCell<App>>;

thread_local! {
    /// How many times the window was asked to repaint (test mode's `print:invalidated`).
    pub static INVALIDATED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub struct SaveTask {
    pub job: Job<Result<Saved, SaveError>>,
    pub state: u64,
    pub version: u64,
    /// The text being saved, and which document it is (`Document::id`): a big file's text moves onto the saved
    /// file afterwards, also if it changed meanwhile, but only in that document.
    pub snap: crate::core::buffer::Snapshot,
    pub doc: u64,
    pub path: PathBuf,
    pub encoding: Encoding,
    /// Close the tab when done (unless the text changed meanwhile).
    pub close_after: bool,
    /// The text changed while saving and the user asked to save again: save the newer text when this is done.
    pub again: bool,
}

/// What a background look at a tab's file found (see `App::check_disk`).
pub struct DiskCheck {
    pub id: u64,
    /// The document's `disk` when the check started.
    pub old: crate::core::document::DiskInfo,
    pub now: Option<crate::core::document::DiskInfo>,
    /// Another program wrote into a file the (unsaved) text is read from: the text isn't the user's any more.
    pub in_place: bool,
    /// A file the (unsaved) text is read from was found not at its path any more (`Source::look_at_path`): the
    /// session has to be written again.
    pub gone: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskKind {
    Format(Fmt),
    Minify(Fmt),
    Validate(Fmt),
    ReplaceAll,
    Eol(Eol),
    Lines(LineOp),
    Print,
    /// Show only matching lines (false), or the lines without a match (true).
    Filter(bool),
    /// A tab of matching lines made again, its source's file read again (`App::filter_again`).
    Refilter,
    /// CSV or TSV: the rows sorted by field `col` (from 0), Z to A when `desc`, the first row on top when `header`.
    SortColumn { col: usize, desc: bool, d: crate::core::csv::Dialect, header: bool },
    /// Format → Convert → SHA-256 of bytes `from..to` (the selection, or all of the text).
    Hash { from: u64, to: u64 },
}

/// The structured formats Slate can format and check (CSV and TSV: check only).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fmt {
    Json,
    Xml,
    Csv(crate::core::csv::Dialect),
}

impl Fmt {
    pub fn name(self) -> &'static str {
        match self {
            Fmt::Json => "JSON",
            Fmt::Xml => "XML",
            Fmt::Csv(d) => d.name(),
        }
    }
}

pub enum TaskResult {
    /// New content for the whole document.
    Content { src: Arc<Source>, nl: u64, count: u64 },
    /// The document checked out fine (with a summary).
    Valid(String),
    /// Not valid JSON / XML: where and why.
    FormatError { offset: u64, msg: String },
    /// Done (printed): what to say.
    Done(String),
    /// The lines kept by a filter, for a tab of their own.
    Filtered { src: Arc<Source>, nl: u64, found: crate::core::search::Filtered, query: String, matcher: Arc<crate::core::search::Matcher> },
    /// A tab of matching lines made again: its lines, and which line of the source each one is.
    Refiltered { src: Arc<Source>, nl: u64, map: crate::core::search::LineMap, found: crate::core::search::Filtered },
    /// A SHA-256 worked out.
    Hash([u8; 32]),
    Failed(String),
    Cancelled,
}

impl crate::core::job::Failure for TaskResult {
    fn failure(msg: &str) -> Self {
        TaskResult::Failed(msg.to_string())
    }
}

pub struct Task {
    pub kind: TaskKind,
    pub job: Job<TaskResult>,
    pub version: u64,
}

impl Task {
    /// Whether it replaces the tab's whole text when it's done (`Structure::drop_reads`).
    pub fn replaces_text(&self) -> bool {
        matches!(
            self.kind,
            TaskKind::Format(_) | TaskKind::Minify(_) | TaskKind::ReplaceAll | TaskKind::Eol(_) | TaskKind::Lines(_) | TaskKind::SortColumn { .. }
        )
    }
}

#[derive(Default)]
pub struct Search {
    /// The query and document version the results belong to (or will: the count under way).
    pub key: Option<(String, bool, bool, bool, u64)>,
    pub job: Option<Job<Found>>,
    /// The last count. After an edit it stays shown until the next one is in (`found_at` older than the text), so the
    /// find bar's message and the scrollbar's marks don't blink with every key typed while the bar is open.
    pub found: Option<Found>,
    /// The document version `found` was counted in.
    pub found_at: u64,
    /// When the count under way started (the status bar shows its progress if it takes a while).
    pub started: Option<Instant>,
    /// Where the scrollbar's match marks go, worked out once for a count and a bar (document version, matches, bar
    /// top and height): there can be a million matches, and the caret's blink repaints.
    pub marks: Option<((u64, usize, u32, u32), Vec<f32>)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoticeKind {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoticeAction {
    Reload,
    KeepMine,
    SaveAs,
    SaveUtf8,
    GoTo(u64),
    Dismiss,
    /// A tab from the session waiting for its file: look again now.
    Retry,
    /// A big document from the session waiting for its file: stop waiting, and get the text that was added to it.
    Recover,
}

pub struct Notice {
    pub kind: NoticeKind,
    pub text: String,
    pub actions: Vec<(String, NoticeAction)>,
}

/// A search for the next or previous match on another thread: its result (start, end, whether it wrapped around),
/// what it's for (the document version and the selection when it started: it's dropped if either changed), and
/// whether it's the search as you type (which doesn't move where Find next goes on from, and says nothing).
pub struct FindJob {
    pub job: Job<Option<(u64, u64, bool)>>,
    pub version: u64,
    pub sel: Sel,
    pub live: bool,
}

/// Find next or previous through every open tab, on another thread (`App::find_in_tabs`): the tab and the match it
/// found, and whether the search came back round to this tab; for the versions of the texts searched and this tab's
/// selection when it started.
pub struct FindAllJob {
    pub job: Job<Option<(u64, u64, u64, bool)>>,
    pub versions: Vec<(u64, u64)>,
    pub sel: Sel,
}

pub struct Tab {
    pub id: u64,
    pub doc: Document,
    pub view: View,
    /// View → Split with this tab in both views: the view without the keyboard (`view` has it). It follows the
    /// edits made in the other (`sync_view`); the bookmarks and Find in selection's range are `view`'s.
    pub view2: Option<View>,
    /// A tab bar for each view (`Split::bars`): the bar it's in, 0 over the first view (left or top), 1 over the
    /// second. The tabs of bar 0 come first in `App::tabs` (`App::bar_tabs`). 0 without the bars.
    pub side: u8,
    /// The pane (`side`) it was in when the two panes closed, for when they open again (`App::panes_kept`). None: new
    /// since, or they're open.
    pub pane: Option<u8>,
    /// The changes the last edit made (the last batch the views followed that had any): `put_places_back`'s.
    pub recent: Vec<crate::core::document::Change>,
    /// Format or Minify running: the JSON or XML path of the value the caret was in, which the caret goes back to
    /// when it's done (Fable 22: it went to the top).
    pub format_path: Option<String>,
    /// Format or Minify done, the caret not yet back at `format_path` (the structure is being read): the text's version
    /// and the caret then. A change or a caret moved meanwhile drops it.
    pub format_at: Option<(u64, u64)>,
    /// A find bar for each tab (`Settings::find_per_tab`): this tab's, while another one shows (None: closed).
    pub find_bar: Option<findbar::Mode>,
    pub lang: Lang,
    /// The user picked `lang` (so it isn't guessed again).
    pub lang_picked: bool,
    /// The tab shown when this one was opened: shown again if its file can't be opened (`load_failed`).
    pub opened_from: Option<u64>,
    pub untitled: u32,
    pub index_job: Option<Job<bool>>,
    /// Reading its file on another thread (opening or reloading it).
    pub load_job: Option<Load>,
    /// What `load_job` is: a reload (Some: whether the caret follows the end), else opening.
    pub reload: Option<bool>,
    /// A tab from the session whose file is being read: what the session says of it (kept as it is until then),
    /// and where its view goes once the file is read.
    pub place: Option<super::session::SessionTab>,
    pub save: Option<SaveTask>,
    pub task: Option<Task>,
    pub search: Search,
    /// A find next/previous or a search as you type running in the background (big documents, regexes).
    pub find_job: Option<FindJob>,
    pub find_all: Option<FindAllJob>,
    /// Its tabs of matching lines are to be made again once its lines are counted (`App::filter_again`).
    pub filter_again: bool,
    pub notice: Option<Notice>,
    /// The session backup file of this tab (unique, so it never collides with another tab's from an earlier run)
    /// and the document version last written to it.
    pub backup_name: Option<String>,
    pub backup_version: u64,
    /// The on-disk state we already told the user about (so a change is announced once).
    pub seen_disk: Option<Option<crate::core::document::DiskInfo>>,
    /// The file looked like a binary one when it was read (its notice says so): no spell check there.
    pub binary: bool,
    /// Discard unsaved changes when closing (the user said "Don't save").
    pub discard: bool,
    /// JSON path bar and structure panel state.
    pub structure: super::structure::Structure,
    /// How this document is indented (worked out from its text, or picked in the menu); None: the settings' default.
    pub indent: Option<Indent>,
    /// The user picked `indent` (so it isn't guessed again, and wins over the rules for TSV files and makefiles).
    pub indent_picked: bool,
    /// A name for a tab that isn't a file (the keyboard shortcuts).
    pub title_override: Option<String>,
    /// A tab of results (Find in all tabs, Find in files): where each of its lines goes (Enter, a double-click).
    pub results: Option<Arc<crate::core::many::Results>>,
    /// A save stopped because ANSI can't hold some characters: (path, close after, closing the window), for the
    /// question that follows (`Deferred::AskLossy`).
    pub ask_lossy: Option<(PathBuf, bool, bool, Encoding)>,
    /// The document's path and its canonical form, worked out once (for "is this file open already?").
    pub canon: Option<(PathBuf, Option<PathBuf>)>,
    /// Where to go once the document is ready and its tab is shown (`slate file.txt:120`, a reopened tab).
    pub goto: Option<Goto>,
    /// What the session holds of this document if it's too big for a copy (session.rs, "Big documents").
    pub big: Option<super::session::BigBackup>,
    /// A tab from the session that isn't back yet (being put back, or its file doesn't answer): see session.rs.
    pub restore: Option<super::session::Restoring>,
    /// File → Read only (on by itself for a file that's read-only on disk): the text can't be changed here.
    pub read_only: bool,
    /// A tab of matching lines (View → Show only matching lines): read only, not kept for next time.
    pub filter: Option<FilterOf>,
    /// What EditorConfig says for a path (its file's, or where it was saved), and a look on another thread for one it
    /// doesn't know yet (`App::editorconfig_for`).
    pub editorconfig: Option<(PathBuf, crate::editorconfig::Props)>,
    pub editorconfig_job: Option<(PathBuf, Job<crate::editorconfig::Props>)>,
}

/// What a tab of matching lines shows: lines of the tab `source`, `map` saying which line there each line here is.
pub struct FilterOf {
    pub source: u64,
    pub map: Arc<crate::core::search::LineMap>,
    /// The searches it was made with (to make it again when the source's file was read again: `App::filter_again`).
    pub steps: Vec<crate::edit::FilterStep>,
}

/// A tab's file being read on another thread (`Tab::load_job`).
pub enum Load {
    /// Reading it (`fileio::open`, `fileio::reload`): all of it if it's small, what it takes to show it if it's big.
    Read(Job<crate::core::io::Opened>),
    /// A big file in another encoding, being converted.
    Convert(Job<std::io::Result<Document>>),
}

impl Load {
    pub fn fraction(&self) -> f32 {
        match self {
            Load::Read(j) => j.fraction(),
            Load::Convert(j) => j.fraction(),
        }
    }
}

/// A place to go in a document that may not be ready yet (see `App::apply_goto`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Goto {
    /// A line (1-based) and column (characters, 1-based): needs the line index.
    Line(u64, Option<u64>),
    /// The caret and scroll position (bytes) a closed tab had.
    Place { caret: u64, top: u64 },
}

/// What a command line asks for besides its files: `slate --read-only`, `--wait` (the starting Slate returns once
/// the tabs opened for it are closed: Slate as git's editor), `-` (text from standard input, in a new tab),
/// `--insert` (text put in the tab shown, as a paste).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Opts {
    pub read_only: bool,
    /// `--wait`: the event (`Local\Slate.Wait.…`, in this session) set once the tabs opened for it are closed.
    pub wait: Option<String>,
    /// Text from standard input.
    pub text: Option<Vec<u8>>,
    /// Standard input's file (`slate-stdin-*` in Slate's temp folder: `mod::stdin_to_file`), before it's taken
    /// (`mod::take_text_file`) into `text` or, when big, opened as a file.
    pub text_file: Option<PathBuf>,
    /// `--insert`'s text (UTF-8: `cli::read_insert`), for the tab shown (`App::insert_handed`).
    pub insert: Option<Vec<u8>>,
    /// The file it's handed over in (`slate-insert-*` in Slate's temp folder: `mod::insert_to_file`).
    pub insert_file: Option<PathBuf>,
}

/// A tab closed with File → Close (or Ctrl+W...), for Reopen closed tab: its file, where it was in it, and the
/// language and indentation if the user picked them (kept, as the session keeps them).
#[derive(Clone, Debug, PartialEq)]
pub struct ClosedTab {
    pub path: PathBuf,
    pub caret: u64,
    pub top: u64,
    pub lang: Option<Lang>,
    pub indent: Option<Indent>,
}

impl Tab {
    /// The view brought up to the document's edits, and the JSON or XML structure told about them.
    pub fn sync_view(&mut self) {
        let changes = self.view.sync(&mut self.doc);
        if let Some(v) = self.view2.as_mut() {
            v.follow(&self.doc, &changes, true);
        }
        self.structure.edited(&changes);
        if !changes.is_empty() {
            self.recent = changes;
        }
    }

    /// Its places before an edit that may replace a range holding them (`edit::Places`): the keyboard view's top and
    /// selection, the second view's, and the bookmarks. `recent` starts empty, to hold the edit's changes.
    pub fn keep_places(&mut self) -> crate::edit::Places {
        self.recent.clear();
        let mut spots = vec![self.view.top, self.view.sel.anchor, self.view.sel.caret];
        if let Some(v) = &self.view2 {
            spots.extend([v.top, v.sel.anchor, v.sel.caret]);
        }
        crate::edit::Places::of(&self.doc, &spots, &self.view.bookmarks)
    }

    /// After that edit: what was inside the range it replaced goes back to its line (`edit::Places`). `sel`: the
    /// keyboard view's selection too (else the edit put it where it wanted); `marks`: the bookmarks too.
    pub fn put_places_back(&mut self, kept: &crate::edit::Places, sel: bool, marks: bool) {
        let Some(r) = crate::edit::one_replacement(&self.recent) else { return };
        let Tab { doc, view, view2, .. } = self;
        if let Some(t) = kept.spot(doc, r, 0) {
            view.top = doc.line_start_of(t);
        }
        if sel {
            if let Some(s) = kept.sel(doc, r, 1, view.sel) {
                view.sel = s;
            }
        }
        if let Some(v) = view2.as_mut() {
            if let Some(t) = kept.spot(doc, r, 3) {
                v.top = doc.line_start_of(t);
            }
            if let Some(s) = kept.sel(doc, r, 4, v.sel) {
                v.sel = s;
            }
        }
        if marks {
            if let Some(m) = kept.marks(doc, r) {
                view.bookmarks = m;
            }
        }
    }

    /// Its views: the one shown, and the second one while the split shows this tab twice.
    pub fn views(&mut self) -> impl Iterator<Item = &mut View> {
        std::iter::once(&mut self.view).chain(self.view2.as_mut())
    }

    /// Its text was replaced (opened, reloaded): what its views worked out from the old one goes.
    pub fn forget_text(&mut self) {
        for v in self.views() {
            v.forget_text();
        }
    }

    /// Its text was replaced by another (reloaded): its views forget the old one, and their places go into the new
    /// one, never inside a character or a line break (the text there may be another now).
    pub fn text_replaced(&mut self) {
        let len = self.doc.len();
        let Tab { doc, view, view2, .. } = self;
        let snap = |p: u64| crate::edit::char_start(doc, p.min(len));
        for v in std::iter::once(view).chain(view2.as_mut()) {
            v.forget_text();
            v.sel = Sel::new(snap(v.sel.anchor), snap(v.sel.caret));
            // (past the end now: from the start, so revealing the caret, there too, scrolls to its page, not one row)
            v.top = if v.top >= len && len > 0 { 0 } else { snap(v.top) };
        }
    }

    /// The two views change places: the keyboard goes to the other (View → Split). The bookmarks and Find in
    /// selection's range stay in `view`.
    pub fn swap_views(&mut self) {
        if let Some(v2) = self.view2.as_mut() {
            std::mem::swap(&mut self.view, v2);
            std::mem::swap(&mut self.view.bookmarks, &mut v2.bookmarks);
            std::mem::swap(&mut self.view.scope, &mut v2.scope);
        }
    }

    /// Only the second view stays (the one with the keyboard goes): it's the tab's view now, with the bookmarks.
    pub fn keep_view2(&mut self) {
        if let Some(mut v2) = self.view2.take() {
            v2.bookmarks = std::mem::take(&mut self.view.bookmarks);
            v2.scope = self.view.scope.take();
            v2.drag = None;
            self.view = v2;
        }
    }

    pub fn new(id: u64, doc: Document) -> Tab {
        Tab {
            id,
            doc,
            view: View::new(),
            view2: None,
            side: 0,
            pane: None,
            recent: Vec::new(),
            format_path: None,
            format_at: None,
            find_bar: None,
            lang: Lang::Plain,
            lang_picked: false,
            opened_from: None,
            untitled: 0,
            index_job: None,
            load_job: None,
            reload: None,
            place: None,
            save: None,
            task: None,
            search: Search::default(),
            find_job: None,
            find_all: None,
            filter_again: false,
            notice: None,
            backup_name: None,
            backup_version: u64::MAX,
            seen_disk: None,
            binary: false,
            discard: false,
            structure: Default::default(),
            indent: None,
            indent_picked: false,
            title_override: None,
            results: None,
            ask_lossy: None,
            canon: None,
            goto: None,
            big: None,
            restore: None,
            read_only: false,
            filter: None,
            editorconfig: None,
            editorconfig_job: None,
        }
    }

    /// Its file's ending (`highlight::ending_of`), for Format → Language → Always open .x files as ….
    /// Its file's ending, or whole name without one (`highlight::LangKey`), for Format → Language → Always open ….
    pub fn lang_key(&self) -> Option<crate::highlight::LangKey> {
        self.doc.path.as_ref().and_then(|p| crate::highlight::LangKey::of(&p.to_string_lossy()))
    }

    pub fn title(&self) -> String {
        if let Some(t) = &self.title_override {
            return t.clone();
        }
        match &self.doc.path {
            Some(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string()),
            None if self.untitled > 1 => format!("Untitled {}", self.untitled),
            None => "Untitled".into(),
        }
    }

    /// How far opening (or putting back from the session) is, while it is.
    pub fn opening(&self) -> Option<f32> {
        match (&self.load_job, self.restore.as_ref().and_then(|r| r.job.as_ref())) {
            (Some(j), _) => Some(j.fraction()),
            (None, Some(super::session::RestoreJob::Big(j))) => Some(j.fraction()),
            _ => None,
        }
    }

    /// How far along its text is while there's none to show yet: its file being opened (not reloaded: the old text
    /// shows meanwhile) or put back from last time.
    pub fn text_coming(&self) -> Option<f32> {
        if self.reload.is_some() { None } else { self.opening() }
    }

    pub fn busy(&self) -> bool {
        self.load_job.is_some() || self.restore.is_some() || self.save.is_some() || self.task.is_some()
    }

    pub fn is_blank(&self) -> bool {
        self.doc.path.is_none()
            && self.doc.is_empty()
            && !self.doc.is_dirty()
            && self.load_job.is_none()
            && self.restore.is_none()
    }
}

/// Things to do after the current message is handled (outside the App borrow, since they may open modal UI).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Deferred {
    Cmd(Cmd),
    /// The window's frame changed (tabs in the title bar on or off): SetWindowPos, which sends WM_NCCALCSIZE and
    /// WM_SIZE, outside the App's borrow.
    Frame,
    Menu(usize),
    ContextMenu(f32, f32),
    TabMenu(usize, f32, f32),
    StatusMenu(StatusItem),
    /// "Slate x.y.z is available — update?"
    UpdatePrompt,
    /// Betas turned off on a beta newer than the latest stable version (`UpdateState::Older`): go back to it?
    GoBackPrompt,
    /// Saving tab (id) as ANSI would turn some characters into "?": save as UTF-8, as ANSI anyway, or not.
    AskLossy(u64),
    /// The list of tab bar `n`'s tabs, all of them without a tab bar for each view (the button at the end of a tab
    /// strip that overflows).
    TabList(usize),
    /// Format → Convert → SHA-256's answer (`App::hash`).
    Hash,
    /// The find bar's list of what Enter does (its button, or Alt+Down in the find box).
    EnterMenu,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StatusItem {
    Position,
    Zoom,
    Eol,
    Encoding,
    Lang,
    Update,
    /// How the document is indented ("Spaces: 4"): opens the indentation menu.
    Indent,
    /// "OVR" while typing replaces characters (Insert); a click turns it off.
    Overtype,
    /// "Read only" for a tab that is; a click makes it editable.
    ReadOnly,
    /// CSV and TSV: the caret's field, by its column's name ("status (4)").
    Field,
}

/// Where updating Slate is at (see `update.rs`).
pub enum UpdateState {
    Idle,
    /// Asking GitHub; `manual`: from the Help menu (so say what came out of it).
    Checking { manual: bool, back: bool, job: Job<Result<Release, String>> },
    Available(Release),
    /// Betas turned off on a beta newer than the latest stable version (`App::set_beta_updates`): that version, older,
    /// asked about once (`Deferred::GoBackPrompt`: go back to it, stay on the beta with betas off, or cancel).
    Older(Release),
    Downloading { release: Release, job: Job<Result<(), String>> },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    None,
    Tab(usize),
    TabClose(usize),
    /// A tab bar's new-tab button (bar 0, or bar 1 over the second view: `Split::bars`), and its list of tabs.
    NewTab(usize),
    TabList(usize),
    TabStrip,
    /// The lower view's tab bar's empty room (a tab bar for each view, one view above the other).
    LowerBar,
    Menu(usize),
    ThemeToggle,
    Status(StatusItem),
    Find(findbar::Part),
    Notice(usize),
    PathSeg(usize),
    PathToggle,
    StructRow(usize, bool),
    StructClose,
    StructSplitter,
    /// The structure panel's scrollbar.
    StructBar,
    Gutter,
    Text,
    VBar,
    HBar,
    /// View → Split: the view without the keyboard (a press there gives it the keyboard), and the bar between the
    /// two.
    OtherView,
    ViewBar,
    /// Tabs in the title bar: minimize (0), maximize or restore (1), close (2).
    Caption(u8),
}

pub struct UiFonts {
    pub ui: IDWriteTextFormat,
    pub ui_semibold: IDWriteTextFormat,
    pub icons: IDWriteTextFormat,
    pub icons_small: IDWriteTextFormat,
    pub family: String,
}

/// Spell check's checker (`crate::spell`, Windows' own: `super::spell`).
pub enum Spelling {
    NotYet,
    /// Made a moment after the window shows (`TIMER_SPELL`).
    Soon,
    Ready(crate::spell::Speller),
    /// Windows has none, or no dictionary.
    Unavailable,
}

/// A word spelled wrong, in a tab, for the text's menu.
pub struct SpellWord {
    pub tab: u64,
    /// The document's version then (the word is only changed while the text is as it was).
    pub version: u64,
    pub start: u64,
    pub end: u64,
    pub word: String,
    pub suggestions: Vec<String>,
}

pub struct App {
    pub hwnd: HWND,
    pub g: Gfx,
    pub settings: Settings,
    pub theme: Theme,
    /// The text's style in the view with the keyboard.
    pub style: Style,
    /// View → Split: the other view's (its own word wrap and zoom: `Split::looks`; `App::styles_follow`).
    pub style2: Option<Style>,
    pub fonts: UiFonts,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub next_id: u64,
    pub find: FindBar,
    pub dpi: u32,
    /// Settings → Interface text size: Slate's own tabs, menu bar, find bar and status bar are this many times their
    /// size (`ui_scale`, issue #8).
    pub uik: f32,
    pub size: (f32, f32),
    /// The window's top band: the tab strip (and the window's buttons with tabs in the title bar).
    pub r_tabs: Rect,
    /// The tab bars: bar 0 (the whole of `r_tabs` but with a tab bar for each view), and bar 1 over the second view
    /// (beside bar 0 in `r_tabs` for views side by side, else above the lower view); empty without the bars.
    pub strips: [Rect; 2],
    /// Tabs in the title bar (`super::CUSTOM_FRAME`): the frame has no caption, the tab strip is the window's top,
    /// with the window's buttons drawn at its end (`caption_rects`).
    pub custom_frame: bool,
    pub caption_rects: [Rect; 3],
    /// Where each part of the JSON or XML path bar was drawn (for clicks).
    pub path_rects: Vec<Rect>,
    /// Format → Convert → SHA-256's answer to show: of what (the selection, the file), and the hash.
    pub hash: Option<(String, String)>,
    /// The window is the active one (its caption buttons are dimmed when it isn't).
    pub window_active: bool,
    pub r_menu: Rect,
    pub r_find: Rect,
    pub r_notice: Rect,
    pub r_edit: Rect,
    pub r_status: Rect,
    pub r_path: Rect,
    pub r_struct: Rect,
    /// View → Split (discussion #27): what the other view shows and where. `r_edit` is then the view with the
    /// keyboard's, `r_other` the other's, `r_viewbar` the bar between them (empty without a split).
    pub split: Option<crate::split::Split>,
    pub r_other: Rect,
    pub r_viewbar: Rect,
    /// The bar between the views is being dragged.
    pub viewbar_drag: bool,
    /// The split the session had, until the tab shown is back (`split_restore`); then, when both views show one tab,
    /// where its second view goes once its text is there: (tab, anchor, caret, top).
    pub split_kept: Option<(crate::split::Split, crate::split::Kept)>,
    pub split_place: Option<(u64, u64, u64, u64)>,
    /// Splits put aside while another tab is shown alone, each back when one of its tabs is shown (`crate::split::
    /// Aside`); and those the session had, until `split_restore`.
    pub split_asides: Vec<crate::split::Aside>,
    pub split_asides_kept: Vec<crate::split::Aside>,
    /// The two panes as they were when they closed (View → Panes; each tab's own `Tab::pane`): open again, they're that
    /// way (`crate::split::panes_open`). None while they're open, or never opened.
    pub panes_kept: Option<crate::split::Aside>,
    /// A file opened from a list of results goes into this pane, beside the list (Settings → Open results in the other
    /// pane), while it's being opened.
    pub open_side: Option<u8>,
    /// Dragging the structure panel's edge: (pointer x at start, width at start).
    pub split_drag: Option<(f32, f32)>,
    /// Dragging the structure panel's scrollbar thumb: where in the thumb it was taken.
    pub struct_drag: Option<f32>,
    pub tab_rects: Vec<(Rect, Rect)>,
    /// Each tab bar's new-tab button (bar 1's only with a tab bar for each view).
    pub newtab_rects: [Rect; 2],
    pub menu_rects: Vec<Rect>,
    pub theme_rect: Rect,
    pub status_rects: Vec<(StatusItem, Rect)>,
    pub notice_rects: Vec<Rect>,
    /// How far each tab bar is scrolled (when its tabs don't all fit).
    pub tab_scrolls: [f32; 2],
    /// Each tab bar's width when its tabs were last placed (a new one scrolls the tab it shows into view).
    tabs_widths: [f32; 2],
    pub hover: Hit,
    /// What the left button was pressed on (drawn pressed while it's held there).
    pub down: Hit,
    /// What the middle button was pressed on (a tab closes when it's released on it).
    pub middle_down: Hit,
    /// A press in the text closes the find bar (Settings → Find bar → Close when you click in the text), once it's let go
    /// and no more clicks follow: the tab's id.
    pub close_find_on_up: Option<u64>,
    /// … and it was let go: the bar closes when `TIMER_FIND_CLOSE` comes, unless another press in the text goes on
    /// with the clicks (the tab's id).
    pub close_find_later: Option<u64>,
    /// A tab pressed on, which a move drags: its place, where the pointer took it, and whether it has moved.
    pub tab_drag: Option<(usize, f32, bool)>,
    /// Where the tab dragged goes, let go there: the other pane, or a half of the text, two panes opening. Marked
    /// meanwhile (`paint_bar`, `paint_drop`).
    pub tab_drop: Option<crate::split::TabDrop>,
    /// The tab shown where the one pressed on is, before the press showed it: dragged away, that one is shown there again.
    pub tab_from: Option<u64>,
    /// The empty tab two panes opened with (`open_panes`): untouched, it goes once its pane shows another (`tidy_blank`).
    pub split_blank: Option<u64>,
    pub caret_on: bool,
    pub focused: bool,
    pub flash: Option<(String, Instant, bool)>,
    pub pending: Vec<Deferred>,
    pub notify: Notify,
    pub last_click: (Instant, f32, f32, u32),
    pub high_surrogate: Option<u16>,
    pub menu_open: Option<usize>,
    pub mono_fonts: Option<Vec<String>>,
    pub closing: bool,
    pub update: UpdateState,
    /// Settings → Get beta versions as it was before the last click on it (the going-back prompt's Cancel puts it back).
    pub beta_before: Option<Option<bool>>,
    /// Start Slate again once this one has closed (a new version was just put in place).
    pub restart_on_exit: bool,
    pub untitled_counter: u32,
    pub session_dirty: bool,
    pub last_session_save: Instant,
    /// The session being written on another thread (while editing).
    pub session_job: Option<Job<super::session::Outcome>>,
    /// The window was drawn once (the tabs from the session are shown: `session::restored`).
    pub painted: bool,
    pub mouse_tracking: bool,
    /// `g.generation` the cached layouts were made for.
    pub gfx_generation: u64,
    /// Alt was pressed and released on its own: the menu bar has the keyboard, with this title highlighted.
    pub menu_armed: Option<usize>,
    /// Alt was held for a click (a column selection): letting it go doesn't give the menu bar the keyboard.
    pub alt_dragged: bool,
    /// Mouse wheel movement not scrolled yet (in rows; touchpads send small steps), for Ctrl+wheel zoom (in wheel
    /// units), and over the tab strip (in tabs).
    pub wheel_rows: f32,
    pub wheel_zoom: i32,
    pub wheel_tabs: f32,
    /// Copy or Cut with nothing selected put a whole line on the clipboard: its clipboard sequence number, so a paste
    /// of that line goes in as a line above the caret's.
    pub line_clip: Option<u32>,
    /// The flash message came from searching (cleared when the search changes).
    pub flash_search: bool,
    /// Looking at the open files on disk (a network drive that went away can take long to answer).
    pub disk_job: Option<Job<Vec<DiskCheck>>>,
    /// Typing replaces the character after the caret (Insert toggles it).
    pub overtype: bool,
    /// Windows' *Underline access keys* (Settings → Accessibility → Keyboard; `actions::keyboard_cues`): the menu
    /// bar's letters are underlined all the time, not only while Alt has given it the keyboard.
    pub keyboard_cues: bool,
    /// Tabs closed recently (with a file), the last one closed last; Ctrl+Shift+T opens them again.
    pub closed_tabs: Vec<ClosedTab>,
    /// Go back and Go forward's places (Alt+Left, Alt+Right; issue #11).
    pub nav: crate::edit::Nav,
    /// Find in all tabs or in files on another thread, and the title of the tab of results it makes (issue #15).
    pub many: Option<crate::core::many::Running>,
    /// Replace in all tabs, while its tasks run.
    pub replacing: Option<crate::core::many::ReplaceInTabs>,
    /// The only tab, which the user is closing with Settings → Close Slate with the last tab on: once it's gone (after
    /// its question, or its save), Slate closes (`remove_tab`).
    pub quit_with_tab: Option<u64>,
    /// The tab the find bar's state (`find.open`, `find.mode`) is about (`App::follow_find_bar`).
    pub find_owner: u64,
    /// The user's keyboard shortcuts (Settings → Change keyboard shortcuts…), over Slate's own.
    pub keymap: crate::shortcuts::Keymap,
    /// `slate --wait`: an event to set once all of its tabs are closed (`Opts::wait`).
    pub waits: Vec<(String, Vec<u64>)>,
    /// The printer and its settings chosen last (File → Print).
    pub print_last: super::print::Last,
    /// Searches kept highlighted in every tab, each in a color of its own (the find box's Highlight, Alt+H), in the
    /// order they were added.
    pub highlights: Vec<(crate::core::search::Query, Arc<crate::core::search::Matcher>)>,
    /// Spell check's checker.
    pub speller: Spelling,
    /// The word spelled wrong the text's menu was opened on (for its suggestions, Add to dictionary, Ignore).
    pub spell_word: Option<SpellWord>,
    /// F7 found a word spelled wrong starting here: the menu it opens is for this word, not the point it opens at.
    pub menu_word: Option<u64>,
    /// F7 was pressed while the spell checker was starting: it runs once the checker is ready.
    pub f7_wanted: bool,
    /// F7 going round the text, a part at a time (`spell::Round`).
    pub f7: Option<crate::spell::Round>,
    /// Change every's whole-word Replace all in a text too big to look through word by word: in this tab (its message
    /// says so).
    pub change_every_whole: Option<u64>,
    /// The text's menu is opened from the keyboard, below the caret: what it's about is at the caret, not there.
    pub menu_at_caret: bool,
    /// Replace all with this search and replacement instead of the find bar's (a word's spelling changed everywhere).
    pub replace_with: Option<(Arc<crate::core::search::Matcher>, Vec<u8>)>,
    /// The words spelled wrong shown last (test mode's `print:wrong`).
    pub spell_shown: Vec<(u64, u64)>,
    /// The button listing all tabs, at the end of the tab strip (zero size while all tabs fit); each bar's.
    pub tablist_rects: [Rect; 2],
    /// Characters and words of a document (tab id, document version), and a count running on another thread.
    pub doc_counts: Option<(u64, u64, Counts)>,
    pub count_job: Option<(Job<Option<Counts>>, u64, u64)>,
    /// The same for the selection: (document version, start, end).
    pub sel_counts: Option<((u64, u64, u64), Counts)>,
    /// The document version a recount waits to start for, and since when (see `doc_counts_now`).
    pub count_wait: Option<(u64, Instant)>,
    /// The tooltip of what the mouse rests on, and when one last went away (the next one then comes at once).
    pub tip: win::Tip,
    pub tip_gone: Option<Instant>,
    /// The caret's line and column, as the status bar last worked them out.
    pub caret_place: CaretPlace,
    /// CSV and TSV: the status bar's text for the caret's field, for (tab, document version, caret).
    pub csv_field: Option<((u64, u64, u64), Option<String>)>,
}

pub use crate::settings::ZOOM_STEPS;

fn pick_family(dw: &windows::Win32::Graphics::DirectWrite::IDWriteFactory, wanted: &[&str]) -> String {
    for f in wanted {
        if font_info(dw, f, 12.0).is_some() {
            return f.to_string();
        }
    }
    wanted.last().unwrap().to_string()
}

impl App {
    pub fn new(hwnd: HWND, notify: Notify, settings: Settings) -> App {
        let g = match Gfx::new() {
            Ok(g) => g,
            Err(e) => {
                // (only a broken Windows lacks Direct2D and DirectWrite; said, as a line in crash.log alone would leave
                // the user with a window that never showed)
                use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
                let msg = format!("Slate can't start: Windows' Direct2D or DirectWrite isn't available ({e}).");
                crate::settings::append_crash_log(&msg);
                unsafe { MessageBoxW(hwnd, &windows::core::HSTRING::from(msg), windows::core::w!("Slate"), MB_OK | MB_ICONERROR) };
                std::process::exit(1);
            }
        };
        crate::highlight::set_user_langs(&settings.languages);
        let theme = make_theme(settings.theme);
        let dpi = win::dpi_of(hwnd);
        let uik = ui_scale(&settings);
        super::structure::set_scale(uik);
        win::set_ui_rel(uik / crate::theme::windows_text_scale().max(0.5));
        let fonts = make_fonts(&g, uik);
        let style = make_style(&g, &settings, Look::of(&settings), next_generation());
        let mut find = FindBar::new(hwnd);
        find.k = uik;
        find.style_edits(dpi, &theme);
        let mut app = App {
            hwnd,
            g,
            settings,
            theme,
            style,
            style2: None,
            fonts,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            find,
            dpi,
            uik,
            size: (800.0, 600.0),
            r_tabs: Rect::default(),
            strips: [Rect::default(); 2],
            custom_frame: super::CUSTOM_FRAME.with(|c| c.get()),
            caption_rects: [Rect::default(); 3],
            path_rects: Vec::new(),
            hash: None,
            window_active: true,
            r_menu: Rect::default(),
            r_find: Rect::default(),
            r_notice: Rect::default(),
            r_edit: Rect::default(),
            r_status: Rect::default(),
            r_path: Rect::default(),
            r_struct: Rect::default(),
            split: None,
            r_other: Rect::default(),
            r_viewbar: Rect::default(),
            viewbar_drag: false,
            split_kept: None,
            split_place: None,
            split_asides: Vec::new(),
            split_asides_kept: Vec::new(),
            panes_kept: None,
            open_side: None,
            split_drag: None,
            struct_drag: None,
            tab_rects: Vec::new(),
            newtab_rects: [Rect::default(); 2],
            menu_rects: Vec::new(),
            theme_rect: Rect::default(),
            status_rects: Vec::new(),
            notice_rects: Vec::new(),
            tab_scrolls: [0.0; 2],
            tabs_widths: [0.0; 2],
            hover: Hit::None,
            down: Hit::None,
            middle_down: Hit::None,
            close_find_on_up: None,
            close_find_later: None,
            tab_drag: None,
            tab_drop: None,
            tab_from: None,
            split_blank: None,
            caret_on: true,
            focused: true,
            flash: None,
            pending: Vec::new(),
            notify,
            last_click: (Instant::now(), -100.0, -100.0, 0),
            high_surrogate: None,
            menu_open: None,
            mono_fonts: None,
            closing: false,
            update: UpdateState::Idle,
            beta_before: None,
            restart_on_exit: false,
            untitled_counter: 0,
            session_dirty: false,
            last_session_save: Instant::now(),
            session_job: None,
            painted: false,
            mouse_tracking: false,
            gfx_generation: 0,
            menu_armed: None,
            alt_dragged: false,
            wheel_rows: 0.0,
            wheel_zoom: 0,
            wheel_tabs: 0.0,
            line_clip: None,
            flash_search: false,
            disk_job: None,
            overtype: false,
            keyboard_cues: super::actions::keyboard_cues(),
            closed_tabs: Vec::new(),
            nav: Default::default(),
            many: None,
            replacing: None,
            quit_with_tab: None,
            find_owner: 0,
            keymap: crate::shortcuts::Keymap::new(&crate::shortcuts::read()),
            waits: Vec::new(),
            print_last: Default::default(),
            highlights: Vec::new(),
            speller: Spelling::NotYet,
            spell_word: None,
            menu_word: None,
            f7_wanted: false,
            f7: None,
            change_every_whole: None,
            menu_at_caret: false,
            replace_with: None,
            spell_shown: Vec::new(),
            tablist_rects: [Rect::default(); 2],
            doc_counts: None,
            count_job: None,
            sel_counts: None,
            count_wait: None,
            tip: win::Tip::new(hwnd),
            tip_gone: None,
            caret_place: CaretPlace::default(),
            csv_field: None,
        };
        app.apply_theme();
        app
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    pub fn invalidate(&self) {
        INVALIDATED.with(|n| n.set(n.get() + 1));
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    pub fn flash(&mut self, msg: impl Into<String>, bad: bool) {
        self.flash = Some((msg.into(), Instant::now(), bad));
        self.flash_search = false;
        // (The caret's blinking no longer repaints an unfocused window: take the message away on time.)
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SetTimer(self.hwnd, super::actions::TIMER_FLASH, 6100, None);
        }
        self.invalidate();
    }

    /// Takes a message away before its time once what it said no longer holds ("Still reading the file's lines…"
    /// when they're read).
    pub fn drop_flash(&mut self, starting: &str) {
        if self.flash.as_ref().is_some_and(|f| f.0.starts_with(starting)) {
            self.flash = None;
            self.invalidate();
        }
    }

    /// A message about the search ("No results"...), which goes away once the search changes.
    pub fn flash_search(&mut self, msg: impl Into<String>, bad: bool) {
        self.flash(msg, bad);
        self.flash_search = true;
    }

    pub fn new_tab_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Re-reads the theme (settings or Windows changed).
    /// Tabs in the title bar where the setting says so, but not in high contrast (Windows' own title bar there): the
    /// frame is worked out again outside the App's borrow (`Deferred::Frame`).
    pub fn sync_frame(&mut self) {
        let on = self.settings.tabs_in_title_bar && !self.theme.hc;
        if on != self.custom_frame {
            self.custom_frame = on;
            super::CUSTOM_FRAME.with(|c| c.set(on));
            self.pending.push(Deferred::Frame);
        }
    }

    pub fn apply_theme(&mut self) {
        self.theme = make_theme(self.settings.theme);
        self.sync_frame();
        if self.theme.hc {
            win::system_title_bar(self.hwnd);
        } else {
            win::style_title_bar(self.hwnd, self.theme.dark, self.theme.frame, self.theme.text);
        }
        win::set_menu_dark(self.theme.dark && !self.theme.hc);
        self.tip.set_dark(self.theme.dark && !self.theme.hc);
        let t = &self.theme;
        super::prompt::set_colors((!t.hc).then_some(super::prompt::Colors {
            dark: t.dark,
            surface: t.surface,
            frame: t.frame,
            text: t.text,
            border: t.border,
        }));
        self.find.style_edits(self.dpi, &self.theme);
        self.rebuild_style();
    }

    /// Rebuilds fonts and text formats (font, size, zoom, wrap or tab settings changed).
    pub fn rebuild_style(&mut self) {
        self.style = make_style(&self.g, &self.settings, self.look(false), next_generation());
        self.style2 = self.split.map(|s| self.style_for(s.look(true)));
        self.forget_layouts();
    }

    /// The style for `look`: the one with the keyboard's if it's the same, else made.
    fn style_for(&self, look: Look) -> Style {
        if self.style.look == look {
            self.style.clone()
        } else {
            make_style(&self.g, &self.settings, look, next_generation())
        }
    }

    /// Every view laid out again (its style changed).
    fn forget_layouts(&mut self) {
        for v in self.tabs.iter_mut().flat_map(Tab::views) {
            v.clear_cache();
            v.content_w = 0.0;
        }
        self.invalidate();
    }

    /// The word wrap and zoom of the view with the keyboard (`other`: of View → Split's other view): a split's view's
    /// own (issue #32), else the settings'.
    pub fn look(&self, other: bool) -> Look {
        self.split.map_or_else(|| Look::of(&self.settings), |s| s.look(other))
    }

    /// The styles drawn with (`style` the view with the keyboard's, `style2` the other view's) made for those views'
    /// looks. The views changing places (F6) swap them; a split made, or ended, with one look for all copies or drops
    /// the other's; anything else makes them again, and every view is laid out again. Each `layout` asks: nothing
    /// happens when nothing changed.
    pub fn styles_follow(&mut self) {
        let (k, o) = (self.look(false), self.split.map(|s| s.look(true)));
        let had = (self.style.look, self.style2.as_ref().map(|s| s.look));
        if had == (k, o) {
            return;
        }
        if let (Some(s2), Some(o)) = (self.style2.as_mut(), o) {
            if had == (o, Some(k)) {
                std::mem::swap(&mut self.style, s2);
                return;
            }
        }
        // (one look for all, before and after: the other view's style comes or goes, nothing laid out changes)
        if had.0 == k && had.1.is_none_or(|l| l == k) && o.is_none_or(|l| l == k) {
            self.style2 = o.map(|_| self.style.clone());
            return;
        }
        if self.style.look != k {
            self.style = match self.style2.as_ref().filter(|s| s.look == k) {
                Some(s) => s.clone(),
                None => make_style(&self.g, &self.settings, k, next_generation()),
            };
        }
        let old2 = self.style2.take();
        self.style2 = match (o, old2) {
            (None, _) => None,
            (Some(o), Some(s)) if s.look == o => Some(s),
            (Some(o), _) => Some(self.style_for(o)),
        };
        self.forget_layouts();
    }

    /// View → Word wrap, or a zoom step, in the view with the keyboard (`other`: the other view's, the wheel with Ctrl
    /// over it). A split's view changes alone (the session keeps it); one view alone changes the settings, as always.
    pub fn set_look(&mut self, other: bool, f: impl FnOnce(&mut Look)) {
        match self.split.as_mut() {
            Some(s) => {
                f(s.look_mut(other));
                self.session_dirty = true;
            }
            None => {
                let mut l = Look::of(&self.settings);
                f(&mut l);
                (self.settings.wrap, self.settings.zoom) = (l.wrap, l.zoom);
                self.settings.save();
            }
        }
        self.styles_follow();
        self.layout();
        self.invalidate();
    }

    /// Settings → Interface text size changed (or Windows' Text size, which it follows unless one is picked): the bars
    /// made again at that size.
    pub fn apply_ui_size(&mut self) {
        let k = ui_scale(&self.settings);
        if (k - self.uik).abs() < 0.001 {
            return;
        }
        self.uik = k;
        super::structure::set_scale(k);
        win::set_ui_rel(k / crate::theme::windows_text_scale().max(0.5));
        self.fonts = make_fonts(&self.g, k);
        self.find.k = k;
        self.find.style_edits(self.dpi, &self.theme);
        self.layout();
        self.invalidate();
    }

    pub fn update_dpi(&mut self) {
        self.dpi = win::dpi_of(self.hwnd);
        self.find.style_edits(self.dpi, &self.theme);
        self.rebuild_style();
    }

    pub fn client_size(&self) -> (u32, u32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32)
    }

    pub fn px_to_dip(&self, v: i32) -> f32 {
        v as f32 * 96.0 / self.dpi as f32
    }

    pub fn dip_to_px(&self, v: f32) -> i32 {
        (v * self.dpi as f32 / 96.0).round() as i32
    }

    // ---- layout ----

    pub fn layout(&mut self) {
        self.split_tidy();
        self.styles_follow();
        let (w, h) = self.client_size();
        let (w, h) = (self.px_to_dip(w as i32), self.px_to_dip(h as i32));
        self.size = (w, h);
        // Every band starts and ends on a device pixel, so its edges and the hairlines along them stay crisp at 125%
        // and 150% too.
        let dpi = self.dpi as f32;
        let snap = |v: f32| super::gfx::snap(v, dpi);
        let band = |y: f32, bh: f32| Rect::new(0.0, snap(y), w, snap(y + bh) - snap(y));
        let mut y = 0.0;
        // (Settings → Interface text size: the bars as many times higher)
        let k = self.uik;
        self.r_tabs = band(y, metrics::TAB_BAR_H * k);
        y += metrics::TAB_BAR_H * k;
        self.caption_rects = if self.custom_frame {
            let r = self.r_tabs;
            std::array::from_fn(|k| Rect::new(r.right() - (3 - k) as f32 * metrics::CAPTION_W, r.y, metrics::CAPTION_W, r.h))
        } else {
            [Rect::default(); 3]
        };
        // (hidden unless Alt gave it the keyboard or a menu is open: Settings → Hide the menu bar)
        let mh = if self.menu_bar_shown() { metrics::MENU_BAR_H * k } else { 0.0 };
        self.r_menu = band(y, mh);
        y += mh;
        let fh = self.find.height();
        let nh = if self.tabs.get(self.active).is_some_and(|t| t.notice.is_some()) { metrics::NOTICE_H * k } else { 0.0 };
        let bottom = self.settings.bars_at_bottom;
        self.find.at_bottom = bottom;
        let lang = self.tabs.get(self.active).map(|t| t.lang);
        let json = lang.is_some_and(|l| l.has_structure());
        // (where the structure panel starts, the text's room before it)
        let panel_x = (json && self.settings.structure_panel)
            .then(|| snap((w - self.settings.structure_width.clamp(200.0, panel_max(w))).max(0.0)));
        // (a tab bar for each view: the find bar goes over the view with the keyboard instead, below, if it fits there)
        let over_view = self.split.filter(|s| s.bars).is_some_and(|s| {
            let (me, ..) = s.areas((0.0, 0.0, panel_x.unwrap_or(w) as f64, 1.0), |v| v);
            s.dir == crate::split::Dir::Down || me.2 >= crate::split::FIND_MIN_W * k as f64
        });
        let fh_band = if over_view { 0.0 } else { fh };
        if !bottom {
            self.r_find = band(y, fh_band);
            y += fh_band;
            self.r_notice = band(y, nh);
            y += nh;
        }
        let ph = if lang.is_some_and(|l| l.has_path_bar()) && self.settings.path_bar { super::structure::path_h() } else { 0.0 };
        self.r_path = band(y, ph);
        y = snap(y + ph);
        let sh = metrics::STATUS_H * k;
        let sy = snap((h - sh).max(y));
        self.r_status = Rect::new(0.0, sy, w, (h - sy).max(sh));
        // (Settings → Find bar → At the bottom: the find bar, then a notice, above the status bar; the text's top stays put
        // as they open and close, issue #9)
        let mut end = sy;
        if bottom {
            let fy = snap((sy - fh_band).max(y));
            self.r_find = Rect::new(0.0, fy, w, sy - fy);
            let ny = snap((fy - nh).max(y));
            self.r_notice = Rect::new(0.0, ny, w, fy - ny);
            end = ny;
        }
        let body_h = (end - y).max(0.0);
        if let Some(x) = panel_x {
            self.r_struct = Rect::new(x, y, w - x, body_h);
            self.r_edit = Rect::new(0.0, y, x, body_h);
        } else {
            self.r_struct = Rect::default();
            self.r_edit = Rect::new(0.0, y, w, body_h);
        }
        // View → Split: the room for the text shared by the two views
        (self.r_other, self.r_viewbar) = (Rect::default(), Rect::default());
        if let Some(s) = self.split {
            let r = self.r_edit;
            let area = |a: crate::split::Area| Rect::new(a.0 as f32, a.1 as f32, a.2 as f32, a.3 as f32);
            let (me, other, bar) = s.areas((r.x as f64, r.y as f64, r.w as f64, r.h as f64), |v| snap(v as f32) as f64);
            (self.r_edit, self.r_other, self.r_viewbar) = (area(me), area(other), area(bar));
        }
        // A tab bar for each view (`Split::bars`): bar 1 over the second view, beside bar 0 for views side by side,
        // else above the lower view; the find bar over the view with the keyboard (at its foot: Settings → Find bar →
        // At the bottom)
        self.strips = [self.r_tabs, Rect::default()];
        if let Some(s) = self.split.filter(|s| s.bars) {
            let t = self.r_tabs;
            match s.dir {
                crate::split::Dir::Right => {
                    let need = [0, 1].map(|side| self.bar_needs(side) as f64);
                    let at = (self.r_viewbar.x + self.r_viewbar.w / 2.0) as f64;
                    let mid = snap(crate::split::bars_meet(t.x as f64, t.w as f64, at, need) as f32);
                    self.strips = [Rect::new(t.x, t.y, mid - t.x, t.h), Rect::new(mid, t.y, t.right() - mid, t.h)];
                }
                crate::split::Dir::Down => {
                    let th = snap(metrics::TAB_BAR_H * k);
                    let second = if s.second { &mut self.r_edit } else { &mut self.r_other };
                    let th = th.min(second.h);
                    self.strips[1] = Rect::new(second.x, second.y, second.w, th);
                    (second.y, second.h) = (second.y + th, second.h - th);
                }
            }
            if over_view {
                let r = &mut self.r_edit;
                let fh = fh.min(r.h);
                self.r_find = if bottom { Rect::new(r.x, r.bottom() - fh, r.w, fh) } else { Rect::new(r.x, r.y, r.w, fh) };
                r.h -= fh;
                if !bottom {
                    r.y += fh;
                }
            }
        }
        let ui = self.fonts.ui.clone();
        self.find.layout(self.r_find, &self.g, &ui);
        self.layout_tabs();
        self.layout_menu();
    }

    /// The least width tab bar `side` works in, with a tab bar for each view side by side: a tab, the new-tab button,
    /// the list of tabs (more than one), and for the right one the window's buttons (tabs in the title bar).
    fn bar_needs(&self, side: usize) -> f32 {
        let list = if self.bar_tabs(side).len() > 1 { 32.0 } else { 0.0 };
        let window = if side == 1 && self.custom_frame { 3.0 * metrics::CAPTION_W + metrics::DRAG_MIN } else { 0.0 };
        8.0 + metrics::TAB_MIN_W * self.uik + 36.0 + 16.0 + list + window
    }

    fn layout_tabs(&mut self) {
        self.place_tabs();
        // A window made narrower (or wider) keeps the tab being worked on in view (each bar's).
        for side in 0..2 {
            if self.strips[side].w != self.tabs_widths[side] {
                self.tabs_widths[side] = self.strips[side].w;
                self.scroll_to_shown_tab(side);
            }
        }
    }

    fn place_tabs(&mut self) {
        self.tab_rects.clear();
        self.tab_rects.resize(self.tabs.len(), (Rect::default(), Rect::default()));
        for side in 0..2 {
            self.place_bar(side);
        }
    }

    /// Tab bar `side`'s tabs (all of them without a tab bar for each view) placed in it, with its buttons.
    fn place_bar(&mut self, side: usize) {
        let bar = self.strips[side];
        let range = self.bar_tabs(side);
        if bar.w <= 0.0 {
            (self.newtab_rects[side], self.tablist_rects[side]) = (Rect::default(), Rect::default());
            return;
        }
        let count = range.len();
        let left = 8.0;
        let new_w = 36.0;
        // (tabs in the title bar: room for the window's buttons, and some to drag the window by, in the bar that ends
        // where they are)
        let under_buttons = self.custom_frame && bar.y == self.r_tabs.y && bar.right() >= self.r_tabs.right() - 0.5;
        let reserved = if under_buttons { 3.0 * metrics::CAPTION_W + metrics::DRAG_MIN } else { 0.0 };
        let (tab_min, tab_max) = (metrics::TAB_MIN_W * self.uik, metrics::TAB_MAX_W * self.uik);
        let mut avail = (bar.w - left - new_w - 16.0 - reserved).max(tab_min);
        // Tabs that don't all fit: a button after the new-tab one lists them all.
        let overflow = count as f32 * tab_min > avail;
        if overflow {
            avail = (avail - 32.0).max(tab_min);
        }
        let n = count.max(1) as f32;
        // When they don't all fit, as many whole tabs as fit share the room and the strip scrolls by whole tabs, so
        // none shows cut off at the edge.
        let tw = if overflow {
            avail / (avail / tab_min).floor().max(1.0)
        } else {
            (avail / n).clamp(tab_min, tab_max)
        };
        let total = tw * count as f32;
        let max_scroll = (total - avail).max(0.0);
        let scroll = if overflow { (self.tab_scrolls[side] / tw).round() * tw } else { self.tab_scrolls[side] };
        self.tab_scrolls[side] = scroll.clamp(0.0, max_scroll);
        let top = super::gfx::snap(bar.y + 6.0, self.dpi as f32);
        let h = bar.bottom() - top;
        for (k, i) in range.enumerate() {
            let x = bar.x + left + k as f32 * tw - self.tab_scrolls[side];
            let r = Rect::new(x, top, tw, h);
            let c = Rect::new(r.right() - 32.0, top + (h - 24.0) / 2.0, 24.0, 24.0);
            self.tab_rects[i] = (r, c);
        }
        let nx = (bar.x + left + total - self.tab_scrolls[side]).min(bar.x + left + avail) + 4.0;
        self.newtab_rects[side] = Rect::new(nx, top + (h - 28.0) / 2.0, 28.0, 28.0);
        self.tablist_rects[side] = if overflow { Rect::new(nx + 32.0, top + (h - 28.0) / 2.0, 28.0, 28.0) } else { Rect::default() };
    }

    /// Where tab bar `side`'s tabs stop being drawn (and clicked): just before its new-tab button, which follows the
    /// last tab or, when the tabs don't all fit, stays at the end of the strip.
    fn tabs_clip_right(&self, side: usize) -> f32 {
        self.newtab_rects[side].x - 4.0
    }

    /// Scrolls the tab strip so the active tab is visible (and the other bar's tab shown in its view).
    pub fn reveal_active_tab(&mut self) {
        self.layout_tabs();
        for side in 0..2 {
            self.scroll_to_shown_tab(side);
        }
    }

    /// Tab bar `side`'s tab shown in its view (the active tab, or the other view's) scrolled into sight.
    fn scroll_to_shown_tab(&mut self, side: usize) {
        let Some(i) = self.bar_shown(side) else { return };
        if let Some((r, _)) = self.tab_rects.get(i).copied() {
            let left = self.strips[side].x + 8.0;
            let right = self.tabs_clip_right(side);
            if r.x < left {
                self.tab_scrolls[side] -= left - r.x;
            } else if r.right() > right {
                self.tab_scrolls[side] += r.right() - right;
            }
            self.place_tabs();
        }
    }

    fn layout_menu(&mut self) {
        self.menu_rects.clear();
        let mut x = self.r_menu.x + 6.0;
        for t in MENU_TITLES {
            let (w, _) = self.g.measure(t, &self.fonts.ui);
            let r = Rect::new(x, self.r_menu.y + 3.0, w + 20.0, (self.r_menu.h - 6.0).max(0.0));
            self.menu_rects.push(r);
            x += w + 22.0;
        }
        // (In high contrast Windows' colors are used whatever the theme: no light/dark switch.)
        self.theme_rect = if self.theme.hc {
            Rect::default()
        } else {
            Rect::new(self.r_menu.right() - 44.0, self.r_menu.y + 3.0, 34.0, (self.r_menu.h - 6.0).max(0.0))
        };
    }

    pub fn editor_geom(&self) -> Geom {
        let tab = self.tab();
        View::geometry(&tab.doc, &self.style, self.r_edit, tab.filter.as_ref().map(|f| f.map.last_source() + 1), tab.lang)
    }

    // ---- hit testing ----

    pub fn hit(&self, x: f32, y: f32) -> Hit {
        for side in 0..2 {
            let bar = self.strips[side];
            if !bar.contains(x, y) {
                continue;
            }
            if let Some(k) = self.caption_rects.iter().position(|r| r.contains(x, y)) {
                return Hit::Caption(k as u8);
            }
            for i in self.bar_tabs(side) {
                let (r, c) = self.tab_rects[i];
                if r.contains(x, y) && x >= bar.x && x < self.tabs_clip_right(side) {
                    if c.contains(x, y) {
                        return Hit::TabClose(i);
                    }
                    return Hit::Tab(i);
                }
            }
            if self.newtab_rects[side].contains(x, y) {
                return Hit::NewTab(side);
            }
            if self.tablist_rects[side].contains(x, y) {
                return Hit::TabList(side);
            }
            // (the window's top band is its caption with tabs in the title bar; the lower view's bar isn't)
            return if bar.y == self.r_tabs.y { Hit::TabStrip } else { Hit::LowerBar };
        }
        if self.r_tabs.contains(x, y) {
            if let Some(k) = self.caption_rects.iter().position(|r| r.contains(x, y)) {
                return Hit::Caption(k as u8);
            }
            return Hit::TabStrip;
        }
        if self.r_menu.contains(x, y) {
            if self.theme_rect.contains(x, y) {
                return Hit::ThemeToggle;
            }
            for (i, r) in self.menu_rects.iter().enumerate() {
                if r.contains(x, y) {
                    return Hit::Menu(i);
                }
            }
            return Hit::None;
        }
        if self.r_find.contains(x, y) {
            return self.find.hit(x, y).map(Hit::Find).unwrap_or(Hit::None);
        }
        if self.r_notice.contains(x, y) {
            for (i, r) in self.notice_rects.iter().enumerate() {
                if r.contains(x, y) {
                    return Hit::Notice(i);
                }
            }
            return Hit::None;
        }
        if self.r_path.contains(x, y) {
            if super::structure::toggle_rect(self.r_path).contains(x, y) {
                return Hit::PathToggle;
            }
            for (i, r) in self.path_rects.iter().enumerate() {
                if r.contains(x, y) {
                    return Hit::PathSeg(i);
                }
            }
            return Hit::None;
        }
        if self.r_struct.w > 0.0 && self.r_struct.contains(x, y) {
            if x < self.r_struct.x + 5.0 {
                return Hit::StructSplitter;
            }
            if super::structure::close_rect(self.r_struct).contains(x, y) {
                return Hit::StructClose;
            }
            if self.tab().structure.scrollbar(self.r_struct).is_some_and(|(track, _, _)| track.contains(x, y)) {
                return Hit::StructBar;
            }
            return match self.tab().structure.row_at(self.r_struct, x, y) {
                Some((i, chevron)) => Hit::StructRow(i, chevron),
                None => Hit::None,
            };
        }
        if self.r_status.contains(x, y) {
            for (item, r) in &self.status_rects {
                if r.contains(x, y) {
                    return Hit::Status(*item);
                }
            }
            return Hit::None;
        }
        if self.r_viewbar.contains(x, y) {
            return Hit::ViewBar;
        }
        if self.r_other.contains(x, y) {
            return Hit::OtherView;
        }
        if self.r_edit.contains(x, y) && !self.tabs.is_empty() {
            let geom = self.editor_geom();
            if geom.vbar().contains(x, y) {
                return Hit::VBar;
            }
            if !self.style.wrap && self.tab().view.content_w > geom.text_w && geom.hbar().contains(x, y) {
                return Hit::HBar;
            }
            if x < geom.text_x - 2.0 {
                return Hit::Gutter;
            }
            return Hit::Text;
        }
        Hit::None
    }

    /// What the tooltip of `h` says: what a button with a symbol does (and its key: the user's, if the shortcuts file
    /// gives the command others, `Keymap::tip`), a tab's file (or its whole name when it's cut short). None for parts
    /// whose words say it.
    pub fn tip_text(&self, h: Hit) -> Option<String> {
        use findbar::{Mode, Part};
        Some(
            match h {
                Hit::Tab(i) => {
                    let t = self.tabs.get(i)?;
                    if let Some(p) = t.doc.path.as_ref().filter(|_| t.title_override.is_none()) {
                        return Some(p.display().to_string());
                    }
                    let label = self.tab_label(i);
                    if self.g.measure(&label, &self.fonts.ui).0 <= self.tab_title_rect(i).w {
                        return None;
                    }
                    return Some(label);
                }
                Hit::TabClose(_) => return Some(self.keymap.tip("Close tab", "close-tab", "Ctrl+W")),
                Hit::NewTab(_) => return Some(self.keymap.tip("New tab", "new-tab", "Ctrl+T")),
                Hit::TabList(_) => "All tabs",
                Hit::ThemeToggle if self.theme.dark => "Light theme",
                Hit::ThemeToggle => "Dark theme",
                Hit::PathToggle => return Some(self.keymap.tip("Structure panel", "structure-panel", "Ctrl+Shift+O")),
                Hit::StructClose => return Some(self.keymap.tip("Close the structure panel", "structure-panel", "Ctrl+Shift+O")),
                Hit::Find(Part::Expand) if self.find.mode == Mode::Replace => "Hide replace",
                Hit::Find(Part::Expand) => return Some(self.keymap.tip("Replace", "replace", "Ctrl+H")),
                Hit::Find(Part::Case) => "Match case (Alt+C)",
                Hit::Find(Part::Word) => "Whole word (Alt+W)",
                Hit::Find(Part::Regex) => "Regular expression (Alt+R)",
                Hit::Find(Part::Prev) => return Some(self.keymap.tip("Previous match", "find-prev", "Shift+F3")),
                Hit::Find(Part::Next) => return Some(self.keymap.tip("Next match", "find-next", "F3")),
                Hit::Find(Part::Close) => "Close (Esc)",
                Hit::Find(Part::ReplaceAll) => "Replace all (Ctrl+Alt+Enter)",
                Hit::Find(Part::InSel) => "Find in selection (Alt+S)",
                Hit::Find(Part::AllTabs) => "Find next and previous go through all open tabs (Alt+A)",
                Hit::Find(Part::Highlight) => "Highlight this search in every tab, in a color of its own (Alt+H; again: take it away)",
                Hit::Find(Part::OnEnter) => "What Enter does in the find box (Alt+Down)",
                Hit::Status(StatusItem::Position) => return Some(self.keymap.tip("Go to line", "goto-line", "Ctrl+G")),
                Hit::Status(StatusItem::Zoom) => return Some(self.keymap.tip("Reset zoom", "zoom-reset", "Ctrl+0")),
                Hit::Status(StatusItem::Eol) => "Line endings",
                Hit::Status(StatusItem::Encoding) => "Encoding",
                Hit::Status(StatusItem::Lang) => "Language",
                Hit::Status(StatusItem::Indent) => "Indentation",
                Hit::Status(StatusItem::Field) => "The caret's column (Format → Sort by this column)",
                Hit::Status(StatusItem::Overtype) => "Typing replaces characters (Insert turns it off)",
                Hit::Status(StatusItem::ReadOnly) if self.tab().filter.is_some() => {
                    "Lines of another tab: Enter or a double-click goes to one there"
                }
                Hit::Status(StatusItem::ReadOnly) => "Read only (click to edit)",
                _ => return None,
            }
            .to_string(),
        )
    }

    /// Where the part `h` is (client DIPs), for its tooltip.
    pub fn hit_rect(&self, h: Hit) -> Option<Rect> {
        Some(match h {
            Hit::Tab(i) => self.tab_rects.get(i)?.0,
            Hit::TabClose(i) => self.tab_rects.get(i)?.1,
            Hit::NewTab(side) => self.newtab_rects[side],
            Hit::TabList(side) => self.tablist_rects[side],
            Hit::ThemeToggle => self.theme_rect,
            Hit::PathToggle => super::structure::toggle_rect(self.r_path),
            Hit::StructClose => super::structure::close_rect(self.r_struct),
            Hit::Find(p) => self.find.parts.iter().find(|(q, _)| *q == p)?.1,
            Hit::Status(s) => self.status_rects.iter().find(|(q, _)| *q == s)?.1,
            _ => return None,
        })
    }

    // ---- painting ----

    pub fn paint(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        let (w, h) = self.client_size();
        // (drawn with WARP while the graphics driver loaded: on to the card once its device is ready)
        self.g.switch_to_gpu();
        if self.g.ensure_target(self.hwnd, w, h, self.dpi as f32).is_err() {
            // (the device lost while the swap chain resized, or no target to be had: a fresh one in a moment, not
            // the dead one again at every paint, which left the window frozen)
            self.g.discard_target();
            self.timer(super::actions::TIMER_REPAINT, 250);
            return;
        }
        // Cached text layouts hold brushes of the old target.
        if self.g.generation != self.gfx_generation {
            self.gfx_generation = self.g.generation;
            for v in self.tabs.iter_mut().flat_map(Tab::views) {
                v.clear_cache();
            }
            self.style.generation = next_generation();
            if let Some(s) = self.style2.as_mut() {
                s.generation = next_generation();
            }
        }
        self.layout();
        self.update_structure();
        let rt = self.g.rt().clone();
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&super::gfx::color(self.theme.frame) as *const D2D1_COLOR_F));
        }
        self.paint_tabs();
        self.paint_menu();
        let f = win::focus();
        if !self.g.offscreen {
            // Asked here rather than tracked: focus moved while the app was busy never reaches WM_SETFOCUS.
            self.focused = f == self.hwnd;
        }
        let focused_edit = if self.find.is_edit(f) { Some(f) } else { None };
        let hover_part = if let Hit::Find(p) = self.hover { Some(p) } else { None };
        let pressed = hover_part.is_some() && self.down == self.hover;
        let (ui, icons) = (&self.fonts.ui, &self.fonts.icons_small);
        self.find.in_sel = self.tab().view.scope.is_some();
        self.find.paint(&self.g, &self.theme, self.r_find, ui, icons, hover_part, pressed, focused_edit);
        self.paint_notice();
        self.paint_editor(focused_edit.is_none());
        self.paint_structure();
        self.paint_status();
        drop(rt);
        if !self.g.present() {
            // The graphics device was lost (driver update, GPU reset...): start over with a fresh target.
            self.g.discard_target();
            self.invalidate();
        } else {
            // (the first frame is drawn: the window goes on the screen; and the first frames' swap chain makes way for
            // a flip-model one, drawn on next)
            let shown = win::uncloak();
            if self.g.settle() || shown {
                self.invalidate();
            }
        }
        if !self.painted {
            self.painted = true;
            if !self.g.offscreen {
                super::session::restored();
            }
        }
    }

    /// What tab `i` is called on the tab strip: its title, plus as much of its folder as tells it apart from other
    /// tabs with the same name ("config.json — server").
    pub fn tab_label(&self, i: usize) -> String {
        let tab = &self.tabs[i];
        let title = tab.title();
        let Some(path) = tab.doc.path.as_ref().filter(|_| tab.title_override.is_none()) else { return title };
        // folder names from the file upwards
        let dirs = |p: &std::path::Path| -> Vec<String> {
            let parent = p.parent().map(|d| d.components().collect::<Vec<_>>()).unwrap_or_default();
            parent
                .iter()
                .rev()
                .filter_map(|c| match c {
                    std::path::Component::Normal(s) => Some(s.to_string_lossy().to_lowercase()),
                    _ => None,
                })
                .collect()
        };
        let name = |p: &std::path::Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
        let others: Vec<Vec<String>> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(j, t)| *j != i && t.title_override.is_none())
            .filter_map(|(_, t)| t.doc.path.as_deref())
            .filter(|p| name(p) == name(path))
            .map(dirs)
            .collect();
        if others.is_empty() {
            return title;
        }
        let mine = dirs(path);
        let shown: Vec<String> = path
            .parent()
            .map(|d| {
                d.components()
                    .rev()
                    .filter_map(|c| match c {
                        std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let k = (1..=mine.len()).find(|&k| others.iter().all(|o| o.get(..k) != mine.get(..k))).unwrap_or(mine.len());
        if k == 0 {
            return title;
        }
        let folder: Vec<&str> = shown[..k].iter().rev().map(String::as_str).collect();
        format!("{title} — {}", folder.join("\\"))
    }

    fn paint_tabs(&mut self) {
        let t = self.theme.clone();
        self.g.fill(self.r_tabs, t.frame);
        // (a tab bar for each view: the lower view's bar, and a line between two side by side)
        let second = self.strips[1];
        if second.w > 0.0 {
            if second.y != self.r_tabs.y {
                self.g.fill(second, t.frame);
            } else {
                self.g.vline(second.x, second.y + 8.0, second.bottom() - 8.0, true, t.border);
            }
        }
        for side in 0..2 {
            if self.strips[side].w > 0.0 {
                self.paint_bar(side, &t);
            }
        }
        let g = &self.g;
        // the window's buttons (tabs in the title bar), as Windows 11 draws them: close turns red under the mouse
        if self.custom_frame {
            let zoomed = unsafe { windows::Win32::UI::WindowsAndMessaging::IsZoomed(self.hwnd) }.as_bool();
            let glyphs = ["\u{E921}", if zoomed { "\u{E923}" } else { "\u{E922}" }, "\u{E8BB}"];
            for (k, r) in self.caption_rects.iter().enumerate() {
                let h = Hit::Caption(k as u8);
                let mut fg = if self.window_active { t.text } else { t.text_faint };
                if k == 2 && self.hover == h {
                    g.fill(*r, if self.down == h { 0xFFB3261A } else { 0xFFC42B1C });
                    fg = 0xFFFFFFFF;
                } else if let Some(bg) = self.hot(h) {
                    g.fill(*r, bg);
                }
                g.text(glyphs[k], &self.fonts.icons_small, *r, fg, Align::Center);
            }
        }
    }

    /// Tab bar `side`'s tabs and buttons (the only bar, without a tab bar for each view).
    fn paint_bar(&self, side: usize, t: &Theme) {
        let g = &self.g;
        let bar = self.strips[side];
        let clip = Rect::new(bar.x, bar.y, self.tabs_clip_right(side) - bar.x, bar.h);
        let range = self.bar_tabs(side);
        let shown_here = self.bar_shown(side);
        g.push_clip(clip);
        for i in range.clone() {
            let (r, c) = &self.tab_rects[i];
            if r.right() < clip.x || r.x > clip.right() {
                continue;
            }
            let tab = &self.tabs[i];
            // (a tab bar for each view: the tab each bar's view shows is drawn as the one shown)
            let active = Some(i) == shown_here;
            let hovered = matches!(self.hover, Hit::Tab(j) | Hit::TabClose(j) if j == i);
            let next_hovered = matches!(self.hover, Hit::Tab(j) | Hit::TabClose(j) if j == i + 1);
            // (View → Split: the tab the other view shows, marked as shown too; the one with the keyboard underlined in
            // the accent color, the other view dimmed)
            let in_other = !active && self.split.is_some_and(|s| s.other == tab.id);
            let keyboard = i == self.active && self.split.is_some();
            if active {
                // Rounded top corners; the bottom merges into the menu bar.
                g.fill_round(Rect::new(r.x, r.y, r.w, r.h + 10.0), 7.0, t.surface);
                if t.hc {
                    // (In high contrast the strip has the tab's color: outline the active tab instead.)
                    let outline = g.snap_rect(Rect::new(r.x + 1.0, r.y + 1.0, r.w - 2.0, r.h - 3.0));
                    g.stroke_round(outline, 6.0, t.accent, 2.0 * g.hair());
                }
            } else if hovered || in_other {
                g.fill_round(Rect::new(r.x + 2.0, r.y + 2.0, r.w - 4.0, r.h - 6.0), 6.0, t.hover);
            } else if Some(i + 1) != shown_here && i + 1 < range.end && !next_hovered {
                // separator between inactive tabs (not next to the one under the mouse)
                g.vline(r.right(), r.y + 10.0, r.bottom() - 10.0, true, t.border);
            }
            let busy = tab.busy() || !tab.doc.is_ready();
            let title = self.tab_label(i);
            let show_close = hovered || active;
            // (the unsaved-changes dot next to the close button wherever that shows, the button under the mouse too:
            // issue #33; `tab_title_rect` leaves it room)
            let dot = show_close && tab.doc.is_dirty();
            let color = if active || in_other { t.text } else { t.text_dim };
            // (a funnel: matching lines; a lock: read only)
            let mark = if tab.filter.is_some() { Some("\u{E71C}") } else { tab.read_only.then_some("\u{E72E}") };
            if let Some(m) = mark {
                g.text(m, &self.fonts.icons_small, Rect::new(r.x + 10.0, r.y, 16.0, r.h - 2.0), t.text_dim, Align::Center);
            } else if let Some(dir) = self.split_mark(i) {
                // (View → Split this tab: two halves, shown or waiting for the tab to be)
                let (w, h) = (11.0, 9.0);
                let b = g.snap_rect(Rect::new(r.x + 12.0, r.y + (r.h - 2.0 - h) / 2.0, w, h));
                g.stroke_round(b, 1.5, t.text_dim, g.hair());
                match dir {
                    crate::split::Dir::Right => g.vline(b.x + b.w / 2.0, b.y, b.bottom(), true, t.text_dim),
                    crate::split::Dir::Down => g.hline(b.x, b.right(), b.y + b.h / 2.0, true, t.text_dim),
                }
            }
            g.text(&title, &self.fonts.ui, self.tab_title_rect(i), color, Align::Left);
            // (the tab being dragged)
            if self.tab_drag.is_some_and(|(j, _, moved)| moved && j == i) {
                let outline = g.snap_rect(Rect::new(r.x + 2.0, r.y + 2.0, r.w - 4.0, r.h - 5.0));
                g.stroke_round(outline, 6.0, t.accent, 2.0 * g.hair());
            }
            if show_close {
                if let Some(bg) = self.hot(Hit::TabClose(i)) {
                    g.fill_round(*c, 4.0, bg);
                }
                g.text("\u{E711}", &self.fonts.icons_small, *c, t.text_dim, Align::Center);
            } else if tab.doc.is_dirty() {
                let d = 8.0;
                g.fill_round(Rect::new(c.x + (c.w - d) / 2.0, c.y + (c.h - d) / 2.0, d, d), d / 2.0, t.text_dim);
            }
            if dot {
                // the unsaved-changes dot beside the close button
                let d = 6.0;
                g.fill_round(Rect::new(c.x - 10.0, c.y + (c.h - d) / 2.0, d, d), d / 2.0, t.text_dim);
            }
            if busy {
                let pct = tab_progress(tab);
                let bw = (r.w - 28.0) * pct.unwrap_or(0.35);
                g.fill(g.snap_rect(Rect::new(r.x + 14.0, r.bottom() - 4.0, bw.max(4.0), 2.0)), t.accent);
            } else if keyboard {
                g.fill(g.snap_rect(Rect::new(r.x + 14.0, r.bottom() - 6.0, r.w - 28.0, 2.0)), t.accent);
            }
        }
        // (a tab dragged over this pane from the other one: where it goes, let go)
        if let Some(x) = self.drop_mark(side) {
            g.fill_round(g.snap_rect(Rect::new(x, bar.y + 5.0, 3.0, bar.h - 10.0)), 1.5, t.accent);
        }
        g.pop_clip();
        let nr = self.newtab_rects[side];
        if let Some(bg) = self.hot(Hit::NewTab(side)) {
            g.fill_round(nr, 5.0, bg);
        }
        g.text("\u{E710}", &self.fonts.icons_small, nr, t.text_dim, Align::Center);
        let lr = self.tablist_rects[side];
        if lr.w > 0.0 {
            if let Some(bg) = self.hot(Hit::TabList(side)) {
                g.fill_round(lr, 5.0, bg);
            }
            g.text("\u{E70D}", &self.fonts.icons_small, lr, t.text_dim, Align::Center);
        }
    }

    /// Where the mark goes in tab bar `side` while a tab dragged from the other one is over its pane (`tab_drop`): its
    /// x, between the tabs it goes between.
    pub fn drop_mark(&self, side: usize) -> Option<f32> {
        let d = self.tab_drop.filter(|d| d.to == side && self.split.is_some_and(|s| s.bars))?;
        let x = match d.at {
            Some(j) => self.tab_rects.get(j)?.0.x,
            None => self.bar_tabs(side).next_back().and_then(|j| self.tab_rects.get(j))?.0.right(),
        };
        let bar = self.strips[side];
        Some((x - 1.5).clamp(bar.x + 1.0, (self.tabs_clip_right(side) - 4.0).max(bar.x + 1.0)))
    }

    /// Where tab `i`'s title goes: all of the tab but what shows at its end (the close button, the unsaved-changes
    /// dot), so a narrow tab still shows most of its name.
    fn tab_title_rect(&self, i: usize) -> Rect {
        let (r, c) = self.tab_rects[i];
        let active = i == self.active || self.split.is_some_and(|s| s.bars && s.other == self.tabs[i].id);
        let hovered = matches!(self.hover, Hit::Tab(j) | Hit::TabClose(j) if j == i);
        let dirty = self.tabs[i].doc.is_dirty();
        // (room for the unsaved-changes dot beside the close button: `paint_tabs`)
        let end = if (active || hovered) && dirty {
            c.x - 16.0
        } else if active || hovered {
            c.x - 4.0
        } else if dirty {
            c.x + 2.0
        } else {
            r.right() - 12.0
        };
        let tab = &self.tabs[i];
        let lead = if tab.read_only || tab.filter.is_some() || self.split_mark(i).is_some() { 30.0 } else { 14.0 };
        Rect::new(r.x + lead, r.y, (end - r.x - lead).max(10.0), r.h - 2.0)
    }

    /// The background of a button under the mouse: darker while it's held down on it.
    fn hot(&self, h: Hit) -> Option<u32> {
        if self.hover != h {
            None
        } else if self.down == h {
            Some(self.theme.pressed)
        } else {
            Some(self.theme.hover)
        }
    }

    fn paint_menu(&mut self) {
        // (hidden: Settings → Hide the menu bar)
        if self.r_menu.h <= 0.0 {
            return;
        }
        let t = &self.theme;
        let g = &self.g;
        g.fill(self.r_menu, t.surface);
        for (i, r) in self.menu_rects.iter().enumerate() {
            if self.menu_open == Some(i) {
                g.fill_round(*r, 5.0, t.pressed);
            } else if self.hover == Hit::Menu(i) || self.menu_armed == Some(i) {
                g.fill_round(*r, 5.0, t.hover);
            }
            if self.menu_armed.is_some() || self.keyboard_cues {
                // The keyboard is on the menu bar (or Windows says to show it always): underline the letter that opens
                // each menu.
                let l = g.layout(&super::gfx::wide(MENU_TITLES[i]), &self.fonts.ui, r.w, r.h);
                unsafe {
                    let _ = l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                    let _ = l.SetUnderline(true, DWRITE_TEXT_RANGE { startPosition: MENU_KEYS[i], length: 1 });
                }
                g.draw_layout(&l, r.x, r.y, t.text);
            } else {
                g.text(MENU_TITLES[i], &self.fonts.ui, *r, t.text, Align::Center);
            }
        }
        // Light/dark switch: a sun in dark mode, a moon in light mode.
        if let Some(bg) = self.hot(Hit::ThemeToggle) {
            g.fill_round(self.theme_rect, 5.0, bg);
        }
        let glyph = if t.dark { "\u{E706}" } else { "\u{E708}" };
        if self.theme_rect.w > 0.0 {
            g.text(glyph, &self.fonts.icons, self.theme_rect, t.text_dim, Align::Center);
        }
        if self.bar_under_menu() {
            return;
        }
        g.hline(0.0, self.r_menu.right(), self.r_menu.bottom(), true, t.border);
    }

    /// Whether a bar right under the menu bar draws the line there (the find bar or a notice, unless they're at the
    /// bottom).
    fn bar_under_menu(&self) -> bool {
        !self.settings.bars_at_bottom && (self.find.open || self.tab().notice.is_some())
    }

    fn paint_notice(&mut self) {
        self.notice_rects.clear();
        let r = self.r_notice;
        if r.h <= 0.0 {
            return;
        }
        let t = self.theme.clone();
        let Some(n) = self.tabs[self.active].notice.as_ref() else { return };
        let g = &self.g;
        g.fill(r, t.notice_bg);
        // (at the bottom, on its own top row: just above it, the text would paint over it)
        let bottom = self.settings.bars_at_bottom;
        g.hline(r.x, r.right(), if bottom { r.y } else { r.bottom() }, !bottom, t.border);
        let icon = match n.kind {
            NoticeKind::Info => "\u{E946}",
            NoticeKind::Warn => "\u{E7BA}",
            NoticeKind::Error => "\u{EA39}",
        };
        let ic = match n.kind {
            NoticeKind::Info => t.accent,
            NoticeKind::Warn => t.warning,
            NoticeKind::Error => t.error,
        };
        g.text(icon, &self.fonts.icons_small, Rect::new(r.x + 10.0, r.y, 20.0, r.h), ic, Align::Center);
        let mut x = r.right() - 8.0;
        let mut rects = Vec::new();
        for (label, _) in n.actions.iter().rev() {
            let (w, _) = g.measure(label, &self.fonts.ui);
            let br = Rect::new(x - w - 20.0, r.y + 5.0, w + 20.0, r.h - 10.0);
            rects.push(br);
            x = br.x - 6.0;
        }
        rects.reverse();
        for (i, br) in rects.iter().enumerate() {
            let hovered = self.hover == Hit::Notice(i);
            g.fill_round(*br, 4.0, if hovered { t.pressed } else { t.hover });
            if hovered && self.down == self.hover {
                // (held down: darker still)
                g.fill_round(*br, 4.0, t.hover);
            }
            g.text(&n.actions[i].0, &self.fonts.ui, *br, t.text, Align::Center);
        }
        g.text(&n.text, &self.fonts.ui, Rect::new(r.x + 36.0, r.y, (x - r.x - 40.0).max(20.0), r.h), t.text, Align::Left);
        self.notice_rects = rects;
    }

    fn paint_structure(&mut self) {
        if self.r_path.h <= 0.0 && self.r_struct.w <= 0.0 {
            return;
        }
        let t = self.theme.clone();
        let (ui, bold, icons) = (self.fonts.ui.clone(), self.fonts.ui_semibold.clone(), self.fonts.icons_small.clone());
        let hover = self.hover;
        let panel_open = self.r_struct.w > 0.0;
        let (r_path, r_struct) = (self.r_path, self.r_struct);
        let tab = &mut self.tabs[self.active];
        if r_path.h > 0.0 {
            let seg_hover = if let Hit::PathSeg(i) = hover { Some(i) } else { None };
            tab.structure.paint_path(&self.g, &t, &ui, r_path, seg_hover, hover == Hit::PathToggle, panel_open, &icons, &mut self.path_rects);
        }
        if panel_open {
            let row_hover = if let Hit::StructRow(i, _) = hover { Some(i) } else { None };
            let (close_hot, bar_hot) = (hover == Hit::StructClose, hover == Hit::StructBar || self.struct_drag.is_some());
            tab.structure.paint_panel(&self.g, &t, &ui, &bold, &icons, r_struct, row_hover, close_hot, bar_hot);
            if hover == Hit::StructSplitter || self.split_drag.is_some() {
                self.g.fill(self.g.snap_rect(Rect::new(r_struct.x, r_struct.y, 2.0, r_struct.h)), t.accent);
            }
        }
    }

    /// Keeps the JSON or XML path (and the panel's rows) up to date with the caret.
    pub fn update_structure(&mut self) {
        let json = self.tabs.get(self.active).is_some_and(|t| t.lang.has_structure());
        if !json || (self.r_path.h <= 0.0 && self.r_struct.w <= 0.0) {
            return;
        }
        let panel = self.r_struct.w > 0.0;
        let notify = self.notify.clone();
        let tab = &mut self.tabs[self.active];
        // (every edit told to the structure before its rows are made again)
        tab.sync_view();
        let caret = tab.view.sel.caret;
        tab.structure.set_lang(tab.lang);
        if tab.task.as_ref().is_some_and(Task::replaces_text) {
            // (its text is about to be replaced: read once the new one is in)
            tab.structure.drop_reads();
            return;
        }
        if tab.structure.waiting(&tab.doc) {
            // (typing: worked out once it pauses)
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SetTimer(
                    self.hwnd,
                    super::actions::TIMER_STRUCTURE,
                    super::structure::PAUSE.as_millis() as u32 + 10,
                    None,
                );
            }
            return;
        }
        tab.structure.follow = panel;
        let before = tab.structure.selected;
        tab.structure.update_path(&mut tab.doc, caret, &notify);
        if panel {
            tab.structure.rows(&mut tab.doc, &notify);
            if tab.structure.selected != before {
                tab.structure.scroll_to_selected(self.r_struct);
            }
        }
        if tab.structure.busy() {
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SetTimer(self.hwnd, super::actions::TIMER_JOBS, 100, None);
            }
        }
    }

    fn paint_editor(&mut self, focused: bool) {
        self.paint_text(self.active, self.r_edit, false, focused);
        self.paint_other_view();
        // (a tab dragged over the text: the pane, or the half of it, where it goes)
        if let Some(r) = self.drop_area() {
            if let Some(c) = self.theme.drop_area() {
                self.g.fill(r, c);
            }
            self.g.stroke_round(Rect::new(r.x + 2.0, r.y + 2.0, r.w - 4.0, r.h - 4.0), 4.0, self.theme.accent, 2.0);
        }
    }

    /// The room for the text: both views and the bar between them.
    pub fn text_room(&self) -> crate::split::Area {
        let (a, b) = (self.r_edit, if self.split.is_some() { self.r_other } else { self.r_edit });
        let (x, y) = (a.x.min(b.x) as f64, a.y.min(b.y) as f64);
        (x, y, a.right().max(b.right()) as f64 - x, a.bottom().max(b.bottom()) as f64 - y)
    }

    /// Where the tab being dragged goes, over the text: that pane, or that half of the text (`tab_drop`).
    pub fn drop_area(&self) -> Option<Rect> {
        let d = self.tab_drop.filter(|d| d.text)?;
        Some(match self.split {
            Some(s) => if (s.second as usize) == d.to { self.r_edit } else { self.r_other },
            None => {
                let (x, y, w, h) = crate::split::half(self.text_room(), self.panes_dir(), d.to);
                Rect::new(x as f32, y as f32, w as f32, h as f32)
            }
        })
    }

    /// Tab `i` is split (View → Split this tab: both views show it), now or when it's shown: which way.
    pub fn split_mark(&self, i: usize) -> Option<crate::split::Dir> {
        let id = self.tabs.get(i)?.id;
        let now = self.split.filter(|s| !s.bars && s.other == id && self.tabs.get(self.active).is_some_and(|t| t.id == id));
        now.or_else(|| self.split_asides.iter().find(|a| a.twin() == Some(id)).map(|a| a.split)).map(|s| s.dir)
    }

    /// View → Split: the bar between the views, and the other view: its tab, or the tab shown's second view.
    fn paint_other_view(&mut self) {
        let Some(s) = self.split else { return };
        let (bar, t) = (self.r_viewbar, &self.theme);
        let hot = self.hover == Hit::ViewBar || self.viewbar_drag;
        // (in high contrast the frame has the text's background: the bar takes the border's color to show)
        self.g.fill(bar, if hot { t.hover } else if t.hc { t.border } else { t.frame });
        match s.dir {
            crate::split::Dir::Right => {
                self.g.vline(bar.x, bar.y, bar.bottom(), true, t.border);
                self.g.vline(bar.right(), bar.y, bar.bottom(), false, t.border);
            }
            crate::split::Dir::Down => {
                self.g.hline(bar.x, bar.right(), bar.y, true, t.border);
                self.g.hline(bar.x, bar.right(), bar.bottom(), false, t.border);
            }
        }
        self.split_place_now();
        let Some(i) = self.tabs.iter().position(|t| t.id == s.other) else { return };
        let twin = i == self.active;
        if twin {
            let tab = &mut self.tabs[i];
            if tab.view2.is_none() {
                tab.view2 = Some(tab.view.twin());
            }
            tab.swap_views();
        }
        // (drawn with its own style meanwhile: its word wrap and zoom)
        if let Some(s) = self.style2.as_mut() {
            std::mem::swap(&mut self.style, s);
        }
        self.paint_text(i, self.r_other, true, false);
        if let Some(s) = self.style2.as_mut() {
            std::mem::swap(&mut self.style, s);
        }
        if twin {
            self.tabs[i].swap_views();
        }
        // (the view without the keyboard dimmed; in high contrast, a line in the accent color along the top of the one
        // with it instead: `Theme::other_view_dim`)
        match self.theme.other_view_dim() {
            Some(dim) => self.g.fill(self.r_other, dim),
            None => {
                let r = self.r_edit;
                self.g.fill(self.g.snap_rect(Rect::new(r.x, r.y, r.w, 2.0)), self.theme.accent);
            }
        }
    }

    /// Tab `i`'s text in `rect`: in the view with the keyboard, or in the other view (View → Split: `other`; the tab
    /// shown's second view is in `view` meanwhile).
    fn paint_text(&mut self, i: usize, rect: Rect, other: bool, focused: bool) {
        let geom = {
            let tab = &self.tabs[i];
            View::geometry(&tab.doc, &self.style, rect, tab.filter.as_ref().map(|f| f.map.last_source() + 1), tab.lang)
        };
        let caret_on = self.caret_on && self.focused;
        let (hwnd, k) = (self.hwnd, self.dpi as f32 / 96.0);
        // (none marked while Enter searches elsewhere: `search_here`, issue #25; in the other view, only when it shows
        // the same tab)
        let matcher = if self.find.open
            && self.find.mode != findbar::Mode::GoTo
            && self.search_here()
            && (!other || i == self.active)
        {
            self.find.matcher.clone()
        } else {
            None
        };
        let tab = &mut self.tabs[i];
        tab.sync_view();
        let line_map = tab.filter.as_ref().map(|f| &*f.map);
        let cx = Ctx { doc: &tab.doc, g: &self.g, style: &self.style, theme: &self.theme, lang: tab.lang, geom, line_map };
        tab.view.layout_rows(&cx);
        // Matches on screen, and the highlighted searches' (searched directly; cheap for a screenful of text).
        let (mut matches, mut marks) = (Vec::new(), Vec::new());
        if let (Some(first), Some(last)) = (tab.view.rows.first(), tab.view.rows.last()) {
            let a = first.start.saturating_sub(256);
            let b = (last.end + 256).min(tab.doc.len());
            if (matcher.is_some() || !self.highlights.is_empty()) && b - a < 4 << 20 {
                // (as the last frame found them while the text, the rows and the searches are the same: the caret's
                // blink draws a frame again)
                let lights: Vec<_> = self.highlights.iter().map(|(_, m)| m.clone()).collect();
                let generation = self.style.generation;
                match &tab.view.found_kept {
                    Some(k) if k.is_for(tab.doc.version, (a, b), generation, matcher.as_ref(), &lights) => {
                        (matches, marks) = (k.matches.clone(), k.marks.clone());
                    }
                    _ => {
                        let bytes = tab.doc.read(a, b);
                        if let Some(m) = &matcher {
                            matches = m.matches_in(&bytes, a, 5000);
                        }
                        for (k, m) in lights.iter().enumerate() {
                            let color = self.theme.marks[k % self.theme.marks.len()];
                            marks.extend(m.matches_in(&bytes, a, 5000).into_iter().map(|(s, e)| (s, e, color)));
                        }
                        let (version, range) = (tab.doc.version, (a, b));
                        let (m2, k2) = (matches.clone(), marks.clone());
                        let matcher = matcher.clone();
                        let kept = super::editor::FoundKept { version, range, generation, matcher, highlights: lights, matches: m2, marks: k2 };
                        tab.view.found_kept = Some(kept);
                    }
                }
            } else {
                // (nothing searched: the matchers aren't held)
                tab.view.found_kept = None;
            }
            if let Some((a, b)) = tab.view.scope {
                matches.retain(|&(s, e)| s >= a && e <= b);
            }
        }
        // (no caret or current line in a tab whose text is still coming)
        let coming = tab.text_coming();
        let editor_focused = focused && self.focused && coming.is_none();
        // (the current line in the view with the keyboard while the window has it, the find bar's boxes included:
        // `focused` is false then, as is `self.focused`, which counts the main window only; discussion #27)
        let current_line = !other && (self.focused || !focused) && coming.is_none();
        // Words spelled wrong on screen, but not one the caret is at the end of while the text has the keyboard (being
        // typed); none in tabs that can't be edited.
        let mut wrong = Vec::new();
        if self.settings.spell_check
            && !tab.read_only
            && !tab.binary
            && tab.filter.is_none()
            && coming.is_none()
            && crate::spell::checks(tab.lang)
            && !crate::shortcuts::is_file(tab.doc.path.as_deref())
        {
            if matches!(self.speller, Spelling::NotYet) {
                // (made a moment after the window shows, as it takes ~25 ms; test mode too, so startups measure the
                // same: its scripts run the timer, `timer:13`)
                self.speller = Spelling::Soon;
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(hwnd, super::actions::TIMER_SPELL, 300, None);
                }
            }
            if let Spelling::Ready(s) = &mut self.speller {
                let caret = tab.view.sel.caret;
                for (a, b, w) in tab.view.spell_words(&cx).iter() {
                    if (*b != caret || !editor_focused) && s.wrong(w) {
                        wrong.push((*a, *b));
                    }
                }
            }
        }
        tab.view.paint(&cx, editor_focused, current_line, caret_on, &matches, &marks, &wrong, self.overtype);
        if !other {
            self.spell_shown = wrong;
        }
        if editor_focused {
            // The hidden system caret goes where Slate's is (Magnifier and screen readers follow that one). While the
            // caret is scrolled out of view there's none, so they don't stay on a place it has left.
            let (left, right) = (geom.text_x - 2.0, geom.text_x + geom.text_w + 2.0);
            match tab.view.caret_rect(&cx, self.overtype).filter(|c| c.right() > left && c.x < right) {
                Some(c) => {
                    let px = |v: f32| (v * k).round() as i32;
                    win::follow_caret(hwnd, px(c.x), px(c.y), px(c.w).max(1), px(c.h).max(1));
                }
                None => win::drop_caret(),
            }
        } else if coming.is_some() && focused && self.focused {
            win::drop_caret();
        }
        // Loading / converting: where the text will be, on its first line.
        if let Some(f) = coming {
            let msg = format!("Opening… {:.0}%", f * 100.0);
            let r = Rect::new(geom.text_x, geom.rect.y, geom.text_w, self.style.row_h);
            self.g.text(&msg, &self.fonts.ui, r, self.theme.text_dim, Align::Left);
        }
        // Scrollbars.
        let t = &self.theme;
        let vb = geom.vbar();
        let (frac, shown) = tab.view.scroll_fraction(&cx);
        if shown < 1.0 || tab.view.top > 0 {
            let thumb_h = (vb.h * shown).max(28.0).min(vb.h);
            let y = vb.y + (vb.h - thumb_h) * frac;
            let dragged = matches!(tab.view.drag, Some(super::editor::DragMode::VScroll { .. }));
            let hot = !other && (matches!(self.hover, Hit::VBar) || dragged);
            let w = if hot { 8.0 } else { 5.0 };
            // match marks (the view with the keyboard's)
            if let Some(f) = tab.search.found.as_ref().filter(|_| !other) {
                if self.find.open && !f.positions.is_empty() {
                    let key = (tab.doc.version, f.positions.len(), vb.y.to_bits(), vb.h.to_bits());
                    if tab.search.marks.as_ref().is_none_or(|m| m.0 != key) {
                        let len = tab.doc.len().max(1) as f64;
                        let mut last_y = -10.0f32;
                        let mut ys = Vec::new();
                        for &(s, _) in &f.positions {
                            let my = vb.y + (vb.h as f64 * s as f64 / len) as f32;
                            if my - last_y >= 2.0 {
                                ys.push(my);
                                last_y = my;
                            }
                        }
                        tab.search.marks = Some((key, ys));
                    }
                    for &my in tab.search.marks.as_ref().map_or(&[][..], |m| &m.1[..]) {
                        self.g.fill(Rect::new(vb.right() - 4.0, my, 3.0, 2.0), t.scroll_mark);
                    }
                }
            }
            // bookmarks (on the bar's other side)
            let len = tab.doc.len().max(1) as f64;
            for &b in &tab.view.bookmarks {
                let my = vb.y + (vb.h as f64 * b as f64 / len) as f32;
                self.g.fill(Rect::new(vb.x + 1.0, my, 4.0, 2.0), t.accent);
            }
            self.g.fill_round(
                Rect::new(vb.right() - w - 3.0, y + 2.0, w, thumb_h - 4.0),
                w / 2.0,
                if hot { t.scroll_thumb_hover } else { t.scroll_thumb },
            );
        }
        if !self.style.wrap && tab.view.content_w > geom.text_w {
            let hb = geom.hbar();
            let total = tab.view.content_w + 40.0;
            let thumb_w = (hb.w * geom.text_w / total).max(28.0).min(hb.w);
            let max = (total - geom.text_w).max(1.0);
            let x = hb.x + (hb.w - thumb_w) * (tab.view.scroll_x / max).clamp(0.0, 1.0);
            let hot = !other && matches!(self.hover, Hit::HBar);
            let h = if hot { 8.0 } else { 5.0 };
            self.g.fill_round(
                Rect::new(x + 2.0, hb.bottom() - h - 3.0, thumb_w - 4.0, h),
                h / 2.0,
                if hot { t.scroll_thumb_hover } else { t.scroll_thumb },
            );
        }
    }

    fn paint_status(&mut self) {
        let t = self.theme.clone();
        let r = self.r_status;
        self.g.fill(r, t.frame);
        self.g.hline(r.x, r.right(), r.y, false, t.border);
        let fonts_ui = self.fonts.ui.clone();
        let StatusTexts { mut pos, pos_short, mut items, counts, size } = self.status_items();
        let w = |s: &str| self.g.measure(s, &fonts_ui).0;
        let mut right = match &counts {
            Some(c) => format!("{c}  ·  {size}"),
            None => size.clone(),
        };
        let (mut pos_w, mut right_w) = (w(&pos), w(&right));
        let mut item_ws: Vec<f32> = items.iter().map(|(_, l)| w(l)).collect();
        let (msg, bad) = self.status_message().unwrap_or_default();
        // In a narrow window things give way, the least needed first: the counts, the selection's words and lines,
        // the indentation, the line endings, the language. The counts also make way for a message ("Saved", why
        // something didn't happen) while it shows.
        let too_wide = |pos_w: f32, item_ws: &[f32], right_w: f32| {
            6.0 + pos_w + 40.0 + item_ws.iter().map(|w| w + 20.0).sum::<f32>() + right_w + 24.0 > r.w
        };
        let msg_w = if msg.is_empty() { 0.0 } else { w(&msg) + 8.0 };
        if too_wide(pos_w, &item_ws, right_w + msg_w) && counts.is_some() {
            right = size;
            right_w = w(&right);
        }
        if too_wide(pos_w, &item_ws, right_w) && pos_short != pos {
            pos = pos_short;
            pos_w = w(&pos);
        }
        for less in [StatusItem::Indent, StatusItem::Eol, StatusItem::Lang, StatusItem::Field] {
            if too_wide(pos_w, &item_ws, right_w) {
                if let Some(k) = items.iter().position(|(i, _)| *i == less) {
                    items.remove(k);
                    item_ws.remove(k);
                }
            }
        }
        let pr = Rect::new(r.x + 6.0, r.y + 2.0, pos_w + 16.0, r.h - 4.0);
        // Right-aligned items, after the size (and the counts) at the end.
        let mut x = r.right() - 12.0;
        let mut rects = Vec::new();
        self.g.text(&right, &fonts_ui, Rect::new(x - right_w, r.y, right_w + 2.0, r.h), t.text_dim, Align::Left);
        x -= right_w + 12.0;
        for ((item, label), &w) in items.iter().zip(&item_ws).rev() {
            let br = Rect::new(x - w - 16.0, r.y + 2.0, w + 16.0, r.h - 4.0);
            if let Some(bg) = self.hot(Hit::Status(*item)) {
                self.g.fill_round(br, 4.0, bg);
            }
            let color = match item {
                StatusItem::Update => t.accent,
                StatusItem::Overtype | StatusItem::ReadOnly => t.text,
                _ => t.text_dim,
            };
            self.g.text(label, &fonts_ui, br, color, Align::Center);
            rects.push((*item, br));
            x = br.x - 4.0;
        }
        // Left: position, then progress or a message.
        if let Some(bg) = self.hot(Hit::Status(StatusItem::Position)) {
            self.g.fill_round(pr, 4.0, bg);
        }
        self.g.text(&pos, &fonts_ui, pr, t.text_dim, Align::Center);
        rects.push((StatusItem::Position, pr));
        let msg_x = pr.right() + 16.0;
        let msg_w = (x - msg_x - 8.0).max(0.0);
        if !msg.is_empty() {
            self.g.text(&msg, &fonts_ui, Rect::new(msg_x, r.y, msg_w, r.h), if bad { t.error } else { t.text_dim }, Align::Left);
        }
        self.status_rects = rects;
    }

    /// What the status bar says.
    /// CSV and TSV: the status bar's text for the caret's field, worked out once per caret place.
    fn csv_field_now(&mut self) -> Option<String> {
        let tab = &self.tabs[self.active];
        if !matches!(tab.lang, Lang::Csv | Lang::CsvSemi | Lang::Tsv) || !tab.doc.is_ready() {
            return None;
        }
        let key = (tab.id, tab.doc.version, tab.view.sel.caret);
        if let Some((k, text)) = &self.csv_field {
            if *k == key {
                return text.clone();
            }
        }
        let text = crate::edit::csv_dialect(tab.lang, &tab.doc)
            .and_then(|d| crate::edit::csv_field(&tab.doc, d, tab.view.sel.caret))
            .map(|(col, name)| crate::edit::csv_field_text(col, name.as_deref()));
        self.csv_field = Some((key, text.clone()));
        text
    }

    pub fn status_items(&mut self) -> StatusTexts {
        let counts = self.doc_counts_now();
        let field = self.csv_field_now();
        let sel_counts = self.selection_counts();
        let place = {
            let tab = &self.tabs[self.active];
            self.caret_place.get(&tab.doc, tab.view.sel.caret)
        };
        let indent = match self.indent_now() {
            Indent::Spaces(n) => format!("Spaces: {n}"),
            Indent::Tabs => format!("Tab size: {}", self.settings.tab_size),
        };
        let mut items: Vec<(StatusItem, String)> = Vec::new();
        let tab = &self.tabs[self.active];
        let doc = &tab.doc;
        if self.overtype {
            items.push((StatusItem::Overtype, "OVR".into()));
        }
        if tab.read_only || tab.filter.is_some() {
            items.push((StatusItem::ReadOnly, "Read only".into()));
        }
        let zoom = self.look(false).zoom;
        if zoom != 1.0 {
            items.push((StatusItem::Zoom, format!("{:.0}%", zoom * 100.0)));
        }
        if let UpdateState::Available(r) = &self.update {
            items.push((StatusItem::Update, format!("Update to {}", r.version)));
        }
        if let Some(f) = field {
            items.push((StatusItem::Field, f));
        }
        items.push((StatusItem::Indent, indent));
        items.push((StatusItem::Lang, tab.lang.label().to_string()));
        items.push((StatusItem::Eol, doc.eol.short().to_string()));
        items.push((StatusItem::Encoding, doc.encoding.label()));
        let counts = counts
            .filter(|c| c.chars > 0)
            .map(|c| format!("{}, {}", plural(c.words, "word", "words"), plural(c.chars, "character", "characters")));
        let (pos, pos_short) = position_text(tab, sel_counts, place);
        if tab.text_coming().is_some() {
            // (what an empty document would say isn't the file's: its size, line endings, indentation…)
            return StatusTexts { pos, pos_short, items: Vec::new(), counts: None, size: String::new() };
        }
        StatusTexts { pos, pos_short, items, counts, size: format_size(doc.len()) }
    }

    /// The active document's characters and words: counted at once when it's small, on another thread up to
    /// 64 MiB (meanwhile the last count of that tab), not at all for a bigger one or while it's still opening.
    pub fn doc_counts_now(&mut self) -> Option<Counts> {
        const AT_ONCE: u64 = 64 << 10;
        const MAX: u64 = 64 << 20;
        let notify = self.notify.clone();
        let tab = &mut self.tabs[self.active];
        let (id, version, len) = (tab.id, tab.doc.version, tab.doc.len());
        let last = self.doc_counts.filter(|c| c.0 == id);
        if let Some((_, v, c)) = last {
            if v == version {
                return Some(c);
            }
        }
        if !tab.doc.is_ready() || tab.load_job.is_some() || len > MAX {
            return None;
        }
        if len <= AT_ONCE {
            let c = super::editor::count(&tab.doc.read(0, len));
            self.doc_counts = Some((id, version, c));
            return Some(c);
        }
        // Counting again after an edit waits until the typing stops for a moment (the count's snapshot of the text
        // ends the piece the typing goes into). One still running for an older text: the next starts after it.
        if last.is_some() {
            match self.count_wait {
                Some((v, at)) if v == version && at.elapsed() >= std::time::Duration::from_millis(700) => {}
                Some((v, _)) if v == version => return last.map(|c| c.2),
                _ => {
                    self.count_wait = Some((version, Instant::now()));
                    unsafe {
                        windows::Win32::UI::WindowsAndMessaging::SetTimer(self.hwnd, super::actions::TIMER_COUNT, 750, None);
                    }
                    return last.map(|c| c.2);
                }
            }
        }
        if self.count_job.is_none() {
            let snap = tab.doc.snapshot();
            let job = Job::spawn(len, notify, move |ctx| {
                let mut c = super::editor::Counter::default();
                let mut pos = 0;
                while pos < snap.len() {
                    if ctx.cancelled() {
                        return None;
                    }
                    let end = (pos + (1 << 20)).min(snap.len());
                    snap.chunks(pos, end, &mut |b| {
                        c.feed(b);
                        true
                    });
                    pos = end;
                    ctx.set(pos);
                }
                Some(c.finish())
            });
            self.count_job = Some((job, id, version));
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SetTimer(self.hwnd, super::actions::TIMER_JOBS, 100, None);
            }
        }
        last.map(|c| c.2)
    }

    /// Picks up a finished background count; returns whether one is still running.
    pub fn poll_counts(&mut self) -> bool {
        let Some((job, _, _)) = self.count_job.as_mut() else { return false };
        let Some(r) = job.take() else { return true };
        let (_, id, version) = self.count_job.take().unwrap();
        if let Some(c) = r {
            self.doc_counts = Some((id, version, c));
        }
        false
    }

    /// Characters and words of the selection (up to 4 MiB of it), counted once per selection.
    fn selection_counts(&mut self) -> Option<Counts> {
        let tab = &self.tabs[self.active];
        let sel = tab.view.sel;
        if sel.is_empty() || sel.end() - sel.start() > 4 << 20 {
            return None;
        }
        let key = (tab.doc.version, sel.start(), sel.end());
        if let Some((k, c)) = self.sel_counts {
            if k == key {
                return Some(c);
            }
        }
        let c = super::editor::count(&tab.doc.read(sel.start(), sel.end()));
        self.sel_counts = Some((key, c));
        Some(c)
    }

    /// Progress of background work, or a recent message.
    pub fn status_message(&self) -> Option<(String, bool)> {
        let tab = self.tab();
        if let Some(s) = &tab.save {
            let then = if s.close_after { " (closes when done)" } else { "" };
            return Some((format!("Saving… {:.0}%{then}  (Esc to cancel)", s.job.fraction() * 100.0), false));
        }
        if let Some(task) = &tab.task {
            let what = match task.kind {
                TaskKind::Format(f) => format!("Formatting {}", f.name()),
                TaskKind::Minify(f) => format!("Minifying {}", f.name()),
                TaskKind::Validate(f) => format!("Checking {}", f.name()),
                TaskKind::ReplaceAll => "Replacing".into(),
                TaskKind::Eol(_) => "Converting line endings".into(),
                TaskKind::Lines(LineOp::SortAsc | LineOp::SortDesc) => "Sorting lines".into(),
                TaskKind::Lines(_) => "Cleaning up lines".into(),
                TaskKind::SortColumn { .. } => "Sorting rows".into(),
                TaskKind::Print => "Printing".into(),
                TaskKind::Hash { .. } => "Working out the SHA-256".into(),
                TaskKind::Filter(_) | TaskKind::Refilter => "Finding the lines".into(),
            };
            return Some((format!("{what}… {:.0}%  (Esc to cancel)", task.job.fraction() * 100.0), false));
        }
        // A recent message comes before progress below: it often says why something didn't happen ("Still reading
        // the file's lines…" while that runs).
        if let Some((m, at, bad)) = &self.flash {
            if at.elapsed().as_secs() < 6 {
                return Some((m.clone(), *bad));
            }
        }
        // (Find in all tabs or in files: how far it is, however long it takes)
        if let Some(r) = &self.many {
            return Some((r.status(), false));
        }
        if let Some(j) = &tab.index_job {
            let then = match tab.goto {
                Some(Goto::Line(l, _)) => format!(" (then to line {})", group(l)),
                _ => String::new(),
            };
            return Some((format!("Reading lines… {:.0}%{then}", j.fraction() * 100.0), false));
        }
        if let UpdateState::Downloading { release, job } = &self.update {
            return Some((format!("Downloading Slate {}… {:.0}%", release.version, job.fraction() * 100.0), false));
        }
        if let Some(j) = &tab.search.job {
            // (a count again after an edit, with the last one still shown, only once it takes a while)
            let slow = tab.search.started.is_some_and(|t| t.elapsed() >= std::time::Duration::from_millis(700));
            if self.find.open && (tab.search.found.is_none() || slow) {
                return Some((format!("Searching… {:.0}%", j.fraction() * 100.0), false));
            }
        }
        if tab.doc.read_errors() > 0 || tab.doc.suspect {
            return Some(("Part of the file couldn't be read (it may have changed on disk).".into(), true));
        }
        None
    }
}

/// What the status bar says (`App::status_items`).
pub struct StatusTexts {
    /// The position with what's selected, and the same without the selection's words and lines (for a narrow window).
    pub pos: String,
    pub pos_short: String,
    /// The items on the right, left to right.
    pub items: Vec<(StatusItem, String)>,
    /// The document's word and character counts (when known), and its size.
    pub counts: Option<String>,
    pub size: String,
}

/// How wide the structure panel can be in a window `w` DIPs wide: up to 60% of it, but in a narrow window no more
/// than half, so the text keeps room for its lines.
pub fn panel_max(w: f32) -> f32 {
    (w - 360.0).clamp(w * 0.5, w * 0.6).max(200.0)
}

pub fn tab_progress(tab: &Tab) -> Option<f32> {
    if let Some(f) = tab.opening() {
        return Some(f);
    }
    if let Some(s) = &tab.save {
        return Some(s.job.fraction());
    }
    if let Some(t) = &tab.task {
        return Some(t.job.fraction());
    }
    if let Some(j) = &tab.index_job {
        return Some(j.fraction());
    }
    None
}

pub fn format_size(n: u64) -> String {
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

/// Where the caret is in its line, for the status bar: its line, the line's start and the column (in characters,
/// from 1; None more than 4 MiB into the line), worked out once per caret place and text, as in a long line the
/// column means reading megabytes (which every frame would cost a millisecond or two).
#[derive(Default)]
pub struct CaretPlace {
    key: Option<(u64, u64, Option<u64>)>,
    start: u64,
    col: Option<u64>,
}

impl CaretPlace {
    pub fn get(&mut self, doc: &Document, caret: u64) -> (Option<u64>, u64, Option<u64>) {
        // (the line is unknown while that part of a big file isn't indexed yet)
        let line = doc.line_of(caret);
        let key = (doc.version, caret, line);
        if self.key != Some(key) {
            // Unknown line: finding the line start could mean reading hundreds of MB.
            self.start = if line.is_some() { doc.line_start_of(caret) } else { caret };
            self.col = (line.is_some() && caret - self.start <= 4 << 20)
                .then(|| bytecount::num_chars(&doc.read(self.start, caret)) as u64 + 1);
            self.key = Some(key);
        }
        (line, self.start, self.col)
    }
}

/// The caret's place ("Ln 3, Col 9") with what's selected, in full and without the selection's words and lines.
fn position_text(
    tab: &Tab,
    sel_counts: Option<Counts>,
    (line, ls, col): (Option<u64>, u64, Option<u64>),
) -> (String, String) {
    let doc = &tab.doc;
    let sel = tab.view.sel;
    let caret = sel.caret;
    // (a tab of matching lines: the line in the file they came from)
    let line = match &tab.filter {
        Some(f) => line.map(|l| f.map.source(l).unwrap_or(l)),
        None => line,
    };
    let s = match (line, col) {
        (Some(l), Some(c)) => format!("Ln {}, Col {}", group(l + 1), group(c)),
        (Some(l), None) => format!("Ln {}, byte {}", group(l + 1), group(caret - ls + 1)),
        (None, _) => format!("Byte {}", group(caret + 1)),
    };
    let s = if tab.view.carets.is_empty() { s } else { format!("{s}  ({} cursors)", group(tab.view.carets.count() as u64)) };
    if sel.is_empty() {
        return (s.clone(), s);
    }
    match sel_counts {
        Some(c) => {
            // (lines: from the line of the start to that of the end)
            let lines = match (doc.line_of(sel.start()), doc.line_of(sel.end())) {
                (Some(a), Some(b)) => b - a + 1,
                _ => 1,
            };
            let words = plural(c.words, "word", "words");
            let chars = group(c.chars);
            let full = if lines > 1 {
                format!("{s}  ({chars} selected, {words}, {} lines)", group(lines))
            } else {
                format!("{s}  ({chars} selected, {words})")
            };
            (full, format!("{s}  ({chars} selected)"))
        }
        None => {
            let s = format!("{s}  ({} selected)", format_size(sel.end() - sel.start()));
            (s.clone(), s)
        }
    }
}

pub fn make_theme(mode: ThemeMode) -> Theme {
    if high_contrast_on() {
        return Theme::high_contrast();
    }
    let dark = match mode {
        ThemeMode::System => system_prefers_dark(),
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
    };
    let accent = system_accent(dark);
    if dark { Theme::dark(accent) } else { Theme::light(accent) }
}

/// Settings → Interface text size (issue #8): the size of Slate's own tabs, menu bar, find bar and status bar, as a
/// factor: the one picked, else Windows' Text size (Settings → Accessibility).
pub fn ui_scale(s: &Settings) -> f32 {
    if s.ui_size >= 100 { s.ui_size.min(200) as f32 / 100.0 } else { crate::theme::windows_text_scale() }
}

fn make_fonts(g: &Gfx, k: f32) -> UiFonts {
    let family = pick_family(&g.dw, &["Segoe UI Variable Text", "Segoe UI"]);
    let icon_family = pick_family(&g.dw, &["Segoe Fluent Icons", "Segoe MDL2 Assets"]);
    UiFonts {
        ui: g.ui_format(&family, (metrics::UI_FONT_SIZE + 0.5) * k, DWRITE_FONT_WEIGHT_NORMAL),
        ui_semibold: g.ui_format(&family, (metrics::UI_FONT_SIZE + 0.5) * k, DWRITE_FONT_WEIGHT_SEMI_BOLD),
        icons: g.ui_format(&icon_family, 14.0 * k, DWRITE_FONT_WEIGHT_NORMAL),
        icons_small: g.ui_format(&icon_family, 10.0 * k, DWRITE_FONT_WEIGHT_NORMAL),
        family,
    }
}

/// A number for a style made anew (`Style::generation`): layouts cached with one are never taken for another's.
pub fn next_generation() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The text's style for the settings, at `look`'s word wrap and zoom (a view of the split's own, or the settings').
pub fn make_style(g: &Gfx, s: &Settings, look: Look, generation: u64) -> Style {
    let size = s.font_size * 96.0 / 72.0 * look.zoom;
    let family = if font_info(&g.dw, &s.font, size).is_some() { s.font.clone() } else { "Consolas".to_string() };
    let info = font_info(&g.dw, &family, size)
        .unwrap_or(super::gfx::FontInfo { line_height: (size * 1.35).round(), baseline: (size * 1.05).round(), monospace: true, bold: true });
    let make = |wrap: bool| {
        let f = g.format(&family, size, DWRITE_FONT_WEIGHT_NORMAL);
        unsafe {
            let _ = f.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP });
            let _ = f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, info.line_height, info.baseline);
        }
        f
    };
    let format_wrap = make(true);
    let format_nowrap = make(false);
    let (char_w, _) = g.measure("0000000000", &format_nowrap);
    let char_w = char_w / 10.0;
    unsafe {
        let _ = format_wrap.SetIncrementalTabStop(char_w * s.tab_size as f32);
        let _ = format_nowrap.SetIncrementalTabStop(char_w * s.tab_size as f32);
    }
    Style {
        format_wrap,
        format_nowrap,
        row_h: info.line_height,
        real_bold: info.bold,
        char_w,
        digit_w: char_w,
        mono: info.monospace,
        wrap: look.wrap,
        tab_size: s.tab_size,
        use_spaces: s.use_spaces,
        line_numbers: s.line_numbers,
        show_whitespace: s.show_whitespace,
        thumb_by_text: s.thumb_by_text,
        generation,
        look,
    }
}

pub fn white() -> u32 {
    rgb(0xFFFFFF)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::document::{EditKind, Sel};

    #[test]
    fn the_status_bar_column_follows_the_caret_and_the_text() {
        // (columns count characters: ç and € take 2 and 3 bytes)
        let mut d = Document::from_text("ab\nçd€x\n".as_bytes());
        let mut p = CaretPlace::default();
        assert_eq!(p.get(&d, 9), (Some(1), 3, Some(4)));
        assert_eq!(p.get(&d, 5), (Some(1), 3, Some(2)));
        // the same place in a changed text: worked out again
        d.begin(EditKind::Other, Sel::at(3));
        d.insert(3, b"12");
        d.end(Sel::at(5));
        assert_eq!(p.get(&d, 5), (Some(1), 3, Some(3)));
        assert_eq!(p.get(&d, 0), (Some(0), 0, Some(1)));
    }
}
