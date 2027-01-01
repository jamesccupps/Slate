//! The Linux window's state and what it does: tabs and their documents, opening and saving (on other threads,
//! through the shared engine), the editing keys, find and replace, line tools and JSON/XML. What needs a dialog
//! (open, save as, an unsaved tab closing, go to line) is queued in `asks` for the window to show; the answers come
//! back as calls.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk4::gdk;

use crate::core::buffer::Snapshot;
use crate::core::document::{Document, EditKind, Sel};
use crate::core::io::{self as fileio, Loading, Opened, SaveError, Saved};
use crate::core::job::{Job, Notify};
use crate::core::search::{self, Found, Matcher, Query};
use crate::core::source::IndexBuilder;
use crate::core::text::{Encoding, Eol};
use crate::core::{csv, json, lines, xml};
use crate::edit::{self, Indent, Sink};
use crate::highlight::Lang;
use crate::settings::{Settings, ThemeMode, ZOOM_STEPS};
use crate::structure::Structure;
use crate::theme::Theme;

use super::session;
use super::view::{Ctx, Geom, Style, View};

/// Documents up to this size are kept in the session as a copy; bigger unsaved ones are asked about on closing.
pub const KEEP_MAX: u64 = 64 << 20;
/// Line tools on the whole document work up to this size.
const LINES_MAX: u64 = 512 << 20;
/// A selection the line tools work on in place.
const SELECTION_MAX: u64 = 16 << 20;
/// How long a message shows in the status bar (as on Windows); then the caret's place again.
const FLASH_FOR: Duration = Duration::from_secs(6);

/// What the window shows for the app (a dialog, the file chooser...), queued while the app is busy.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Open,
    SaveAs { tab: u64, close_after: bool },
    /// The tab has unsaved changes Slate can't keep: save, don't save or cancel (then close it).
    CloseUnsaved { tab: u64 },
    /// Saving in ANSI would turn characters into "?" (or a damaged UTF-16 file can't be saved back as it was).
    Lossy { tab: u64, path: PathBuf, encoding: Encoding, close_after: bool },
    /// Saving would change who owns the file (`fileio::owner_kept`): save anyway?
    Owner { tab: u64, path: PathBuf, encoding: Encoding, close_after: bool },
    /// The new file couldn't get the old one's access list or group (`SaveError::Access`): save anyway?
    Access { tab: u64, path: PathBuf, encoding: Encoding, close_after: bool },
    GotoLine,
    /// Quit once the unsaved tabs that can't be kept are dealt with.
    Quit,
    About,
    Shortcuts,
    /// Settings → Change keyboard shortcuts…: the user's file opened (made the first time).
    ChangeShortcuts,
    /// Make Slate the default app for the file types it opens?
    MakeDefault,
    /// Stop Slate being the default app for them?
    StopDefault,
    /// File → Print: GTK's print dialog (after a question when it's about `pages` pages, a lot).
    Print { pages: u64, preview: bool },
    /// File → Page setup (GTK's dialog).
    PageSetup,
    /// Read the tab's file again and lose its unsaved changes? (`encoding`: read as that: Reopen as.)
    Reload { tab: u64, encoding: Option<Encoding> },
    /// File → Show in folder: the file manager shows the file.
    RevealFile(PathBuf),
    /// Open selected file or link found a web link: the browser opens it.
    OpenLink(String),
    /// F7's next part (`App::f7_slice`), a moment later.
    F7More,
    /// F7 found a word spelled wrong (`App::menu_word`): the text's menu at the caret, with its suggestions.
    SpellMenu,
    /// Format → Convert → SHA-256's answer: of what (the selection, the file), and the hash (Copy, or OK).
    Hash { what: String, hex: String },
    /// A link or a folder opened with the desktop's app for it (Help → Report a problem…, Open settings folder).
    OpenUri(String),
}

/// A menu command or shortcut.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    NewTab,
    /// File → Open selected file or link (`crate::links`, issue #7).
    OpenSelection,
    /// The text's menu's Open “name”: what's at this place (`links::target_in`).
    OpenAt(u64),
    /// Edit → Find in all tabs, Replace in all tabs, Find in files (the find bar's search; `core::many`, issue #15).
    FindInTabs,
    ReplaceInTabs,
    FindInFiles,
    /// Edit → Go back / Go forward: where the caret jumped from (`edit::Nav`, issue #11).
    GoBack,
    GoForward,
    /// Settings → Reopen files where you left them (`Settings::reopen_where_left`).
    ReopenWhereLeft,
    Open,
    Save,
    SaveAs,
    SaveAll,
    Print,
    PrintPreview,
    PageSetup,
    CloseTab,
    ReopenClosed,
    Quit,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Find,
    Replace,
    FindNext,
    FindPrev,
    /// The find bar's next / previous buttons (true: next), and Enter set to Find next / previous: they find without
    /// changing what Enter does.
    FindStep(bool),
    /// The find bar's list: what Enter in the find box does from now on (discussion #19).
    EnterMode(edit::OnEnter),
    /// Edit → Select → Word: the word at the caret (as a double-click selects it).
    SelectWord,
    /// Edit → Select → Line down (true) / Line up: the caret's whole line, then a line further each time.
    SelectLines(bool),
    /// Edit → Insert → File name: the tab's file's name at the caret.
    InsertFileName,
    /// Edit → Search again (F5 in a tab of results or of matching lines): its lines made again (issue #15).
    SearchAgain,
    /// View → Highlight the search (true) / Remove the search's highlight: the find box's Alt+H, either way.
    Highlight(bool),
    ReplaceOne,
    ReplaceAll,
    CloseFind,
    GotoLine,
    /// Edit → Go to matching bracket (Ctrl+M) and Select inside brackets (Ctrl+Shift+M).
    GoToBracket,
    SelectBrackets,
    ToggleComment,
    DuplicateLine,
    DeleteLine,
    /// Edit → Lines → Join (Ctrl+J, issue #28).
    JoinLines,
    /// View → Split (discussion #27): the text in two views (`crate::split`); the keyboard to the other view (F6);
    /// the view with it closed (Ctrl+W with the split does that too) or the other one; the view with it bigger or
    /// smaller.
    Split(crate::split::Dir),
    OtherView,
    /// View → Panes → Move this tab to the other pane, and a tab's menu (a tab bar for each view:
    /// `crate::split::Split::bars`).
    MoveToOtherView,
    /// View → Panes → Two panes (Ctrl+Shift+\): open, as they were last time, or closed; Side by side, One above the
    /// other; Swap sides.
    TwoPanes,
    Panes(crate::split::Dir),
    SwapPanes,
    CloseView,
    CloseOtherView,
    GrowView(bool),
    /// A tab's menu → Close: that tab, split or not.
    CloseThisTab,
    MoveLineUp,
    MoveLineDown,
    Lines(lines::LineOp),
    Case(lines::CaseOp),
    /// Format JSON or XML, whichever the document is (Shift+Alt+F).
    Format,
    JsonFormat,
    JsonMinify,
    JsonCheck,
    CsvCheck,
    /// The rows sorted by the caret's column (Z to A: true).
    CsvSort(bool),
    XmlFormat,
    XmlMinify,
    XmlCheck,
    Wrap,
    /// View → Character at the caret: its code point and bytes in the status bar.
    CharInfo,
    LineNumbers,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Theme(ThemeMode),
    NextTab,
    PrevTab,
    GoTab(usize),
    SetEol(Eol),
    SetLang(Lang),
    /// Format → Language → Always open .x files as … (the current tab's ending and language; issue #13).
    LangForEnding,
    /// Settings → Hide the menu bar (`Settings::hide_menu_bar`, issue #10).
    HideMenuBar,
    /// Settings → Size the scrollbar by the text on screen (`Settings::thumb_by_text`).
    ThumbByText,
    /// Settings → Interface text size: percent, 0 for the desktop's (`Settings::ui_size`, issue #8).
    UiSize(u32),
    /// Settings → Find bar → At the bottom (`Settings::bars_at_bottom`, issue #9).
    BarsAtBottom,
    InsertDateTime,
    About,
    Shortcuts,
    /// Settings → Change keyboard shortcuts… (`crate::shortcuts`).
    ChangeShortcuts,
    MakeDefault,
    StopDefault,
    /// File → Read only: the tab's text can't be changed.
    ToggleReadOnly,
    /// View → Show only matching lines (false) / lines not matching (true): the find bar's search, the lines in a tab
    /// of their own.
    FilterLines(bool),
    /// No search highlighted any more (the find bar's Highlight).
    ClearHighlights,
    SpellCheck,
    TitleBarTabs,
    /// Settings → Close Slate with the last tab (`Settings::close_with_last_tab`).
    CloseWithLastTab,
    /// Settings → Close HTML and XML tags as you type (`Settings::close_tags`).
    CloseTags,
    /// Settings → Drag selected text to move it (`Settings::drag_text`).
    DragText,
    /// Settings → Open results in the other pane (`Settings::results_other_pane`).
    ResultsOtherPane,
    /// Settings → Find bar: Close when you click in the text (`Settings::find_close_on_leave`), One for each tab
    /// (`Settings::find_per_tab`).
    FindCloseOnLeave,
    FindPerTab,
    /// Edit → Multiple cursors (`Settings::multi_cursor`; `edit::Carets`): the setting, and adding and taking away
    /// cursors.
    MultiCursor,
    AddCaretAbove,
    AddCaretBelow,
    AddNextMatch,
    SkipMatch,
    AllMatches,
    LineStartCarets,
    LineEndCarets,
    RemoveLastCaret,
    /// The spell check menu's suggestion (`App::spell_word`).
    Suggestion(u8),
    /// The spell check menu's Change every … to: suggestion `n` for every whole-word, same-case match (issue #12).
    SuggestionAll(u8),
    /// The next word spelled wrong after the caret, with its suggestions (F7, issue #12).
    NextMisspelling,
    AddWord,
    IgnoreWord,
    /// Bookmarks: the caret's line marked or not (Ctrl+F2), the next and previous (F2, Shift+F2), none.
    ToggleBookmark,
    NextBookmark,
    PrevBookmark,
    ClearBookmarks,
    /// File → Reload from disk; Format → Encoding → Reopen as: the file read again (in that encoding).
    Reload,
    ReopenEncoding(Encoding),
    /// Format → Encoding → Save with: how the text is saved from now on.
    SaveEncoding(Encoding),
    /// File → Show in folder, Copy file path.
    RevealFile,
    CopyPath,
    /// Close the other tabs, those to the right of the one shown, the saved ones, all of them (one by one, an
    /// unsaved one asked about first: Cancel stops; `App::close_next`).
    CloseOthers,
    CloseRight,
    CloseSaved,
    CloseAll,
    /// The list of all tabs (when they don't fit): show this one.
    ShowTab(usize),
    /// Settings → Restore last session.
    ToggleRestoreSession,
    /// File → Open recent → Clear list.
    ClearRecent,
    /// Settings → Open settings folder, Help → Report a problem….
    OpenDataFolder,
    ReportProblem,
    /// Format → Indentation: spaces (true) or tabs, for this document (picked: not guessed again) and new ones; how
    /// wide a tab shows, and a level of spaces.
    IndentSpaces(bool),
    TabSize(u32),
    /// Settings → Font: the size in points (the family is the `font` action's).
    FontSize(u8),
    /// Format → Formatting indent: spaces per level when JSON and XML are formatted.
    JsonIndent(u32),
    /// View → Show whitespace.
    ToggleWhitespace,
    /// Insert: typing replaces the characters after the caret (the status bar says OVR).
    ToggleOvertype,
    /// The menu bar's button: the light theme or the dark one.
    ToggleTheme,
    /// View → JSON (XML) structure panel (Ctrl+Shift+O), path bar; the text's menu: Copy JSON (XML) path.
    ToggleStructure,
    TogglePathBar,
    CopyJsonPath,
    /// Format → Convert: Base64, URL encoding, JSON escapes (on the selection, or the whole text), SHA-256.
    Convert(crate::convert::Conv),
}

pub struct SaveTask {
    job: Job<Result<Saved, SaveError>>,
    state: u64,
    version: u64,
    doc: u64,
    path: PathBuf,
    encoding: Encoding,
    close_after: bool,
}

enum TaskResult {
    Content { src: Arc<crate::core::source::Source>, nl: u64, count: u64 },
    /// The lines kept by a filter, for a tab of their own.
    Filtered { src: Arc<crate::core::source::Source>, nl: u64, found: crate::core::search::Filtered, query: String, matcher: Arc<Matcher> },
    /// A tab of matching lines made again: its lines, and which line of the source each one is.
    Refiltered { src: Arc<crate::core::source::Source>, nl: u64, map: crate::core::search::LineMap, found: crate::core::search::Filtered },
    Valid(String),
    FormatError { offset: u64, msg: String },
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

#[derive(Clone, Copy, PartialEq, Debug)]
enum TaskKind {
    Json(json::Mode),
    Xml(json::Mode),
    Lines(lines::LineOp),
    ReplaceAll,
    /// Every line break to this kind.
    Eol(Eol),
    /// Show only matching lines (false), or the lines without a match (true).
    Filter(bool),
    /// A tab of matching lines made again, its source's file read again (`App::filter_again`).
    Refilter,
    /// CSV or TSV: Check.
    CsvCheck(csv::Dialect),
    /// CSV or TSV: the rows sorted by field `col` (from 0), Z to A when `desc`, the first row on top when `header`.
    SortColumn { col: usize, desc: bool, d: csv::Dialect, header: bool },
    /// Format → Convert → SHA-256 of bytes `from..to` (the selection, or all of the text).
    Hash { from: u64, to: u64 },
}

struct Task {
    kind: TaskKind,
    job: Job<TaskResult>,
    version: u64,
}

impl Task {
    /// Whether it replaces the tab's whole text when it's done (`Structure::drop_reads`).
    fn replaces_text(&self) -> bool {
        matches!(
            self.kind,
            TaskKind::Json(json::Mode::Pretty | json::Mode::Minify)
                | TaskKind::Xml(json::Mode::Pretty | json::Mode::Minify)
                | TaskKind::ReplaceAll
                | TaskKind::Eol(_)
                | TaskKind::Lines(_)
                | TaskKind::SortColumn { .. }
        )
    }
}

/// A tab closed lately, for Reopen closed tab: its file, and the language and indentation if the user picked them
/// (kept, as the session keeps them).
#[derive(Clone, Debug, PartialEq)]
pub struct Closed {
    pub path: PathBuf,
    pub lang: Option<Lang>,
    pub indent: Option<Indent>,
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
    /// A find bar for each tab (`Settings::find_per_tab`): this tab's while another one shows (Some(replace): open).
    pub find_bar: Option<bool>,
    pub lang: Lang,
    /// The user picked the language (it's not detected again on saving under another name).
    pub lang_picked: bool,
    /// The tab shown when this one was opened: shown again if its file can't be opened.
    pub opened_from: Option<u64>,
    pub indent: Indent,
    /// The user picked the indentation (Format → Indentation): it's not guessed again when the file is read again.
    pub indent_picked: bool,
    /// What EditorConfig says for a path (its file's, or where it was saved), and a look on another thread for one it
    /// doesn't know yet (`App::editorconfig_for`).
    editorconfig: Option<(PathBuf, crate::editorconfig::Props)>,
    editorconfig_job: Option<(PathBuf, Job<crate::editorconfig::Props>)>,
    load: Option<Job<Opened>>,
    convert: Option<Job<std::io::Result<Document>>>,
    index: Option<Job<bool>>,
    save: Option<SaveTask>,
    task: Option<Task>,
    /// Its tabs of matching lines are to be made again once its lines are counted (`App::filter_again`).
    filter_again: bool,
    /// Shown above the text: why it can't be edited, that its file changed...
    pub notice: Option<String>,
    /// The notice is about a save that failed: it offers Save as….
    pub notice_save_as: bool,
    /// The file the user said to save even though it changes who owns it (`Ask::Owner`).
    pub owner_ok: Option<PathBuf>,
    /// The file the user said to save even though its access list or group couldn't be kept (`Ask::Access`).
    pub access_ok: Option<PathBuf>,
    /// Line (and column) to go to once the document is there (`slate file.txt:120`).
    pub goto: Option<(u64, u64)>,
    /// What was last seen on disk (a change already told about isn't told again).
    pub seen_disk: Option<Option<crate::core::document::DiskInfo>>,
    /// The file looked like a binary one when it was read (its notice says so): no spell check there.
    pub binary: bool,
    /// Where the session keeps its text (its backup file's name), when it does.
    pub backup: Option<String>,
    /// The selection (anchor, caret) and top to go back to once its file is read (a tab from the session).
    pub restore_at: Option<(u64, u64, u64)>,
    /// The document version the session's copy of its text is of (it isn't written again while that's so).
    pub session_version: u64,
    /// The canonical path found when its file was read (another open of the same file comes to this tab).
    pub canon: Option<PathBuf>,
    /// What the tab is called when it isn't a file's (Keyboard shortcuts).
    pub title_override: Option<String>,
    /// A tab of results (Find in all tabs, Find in files): where each of its lines goes (Enter, a double-click).
    pub results: Option<std::sync::Arc<crate::core::many::Results>>,
    /// An unsaved tab's number, as on Windows: "Untitled 2" (1 is plain "Untitled"), the lowest no other unsaved tab
    /// has when it's made.
    pub untitled: u32,
    /// Being read again after another program changed the file: whether the caret was at the end (it stays there,
    /// following a log as it grows).
    reload: Option<bool>,
    /// File → Read only (on by itself for a file this user can't write): the text can't be changed here.
    pub read_only: bool,
    /// A tab of matching lines (View → Show only matching lines): read only, not kept for next time.
    pub filter: Option<FilterOf>,
    /// The bookmarks to put back once its file is read (a tab from the session).
    pub restore_marks: Option<Vec<u64>>,
    /// JSON and XML: the path at the caret and the structure panel's tree.
    pub structure: Structure,
}

/// What a tab of matching lines shows: lines of the tab `source`, `map` saying which line there each line here is.
pub struct FilterOf {
    pub source: u64,
    pub map: Arc<crate::core::search::LineMap>,
    /// The searches it was made with (to make it again when the source's file was read again: `App::filter_again`).
    pub steps: Vec<edit::FilterStep>,
}

impl Tab {
    /// Its file's ending (`highlight::ending_of`), for Format → Language → Always open .x files as ….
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

    pub fn busy(&self) -> bool {
        self.load.is_some() || self.convert.is_some() || self.save.is_some() || self.task.is_some()
    }

    pub fn loading(&self) -> bool {
        self.load.is_some() || self.convert.is_some()
    }

    pub fn saving(&self) -> bool {
        self.save.is_some()
    }

    /// CSV and TSV: the caret's field ("status (4)") for the status bar.
    pub fn field_text(&self) -> Option<String> {
        if !matches!(self.lang, Lang::Csv | Lang::CsvSemi | Lang::Tsv) || !self.doc.is_ready() {
            return None;
        }
        let d = edit::csv_dialect(self.lang, &self.doc)?;
        edit::csv_field(&self.doc, d, self.view.sel.caret).map(|(col, name)| edit::csv_field_text(col, name.as_deref()))
    }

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
            (view.top, view.top_row) = (doc.line_start_of(t), 0);
        }
        if sel {
            if let Some(s) = kept.sel(doc, r, 1, view.sel) {
                view.sel = s;
            }
        }
        if let Some(v) = view2.as_mut() {
            if let Some(t) = kept.spot(doc, r, 3) {
                (v.top, v.top_row) = (doc.line_start_of(t), 0);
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

    /// What its views laid out goes (another text, font, theme or language).
    pub fn clear_caches(&mut self) {
        for v in self.views() {
            v.clear_cache();
        }
    }

    /// Its text was replaced by another (read again, made again): what its views laid out goes, and the second view's
    /// place goes into the new text, never inside a character or a line break (`view`'s is set by whoever replaced it).
    pub fn text_replaced(&mut self) {
        self.clear_caches();
        let len = self.doc.len();
        let Tab { doc, view2, .. } = self;
        if let Some(v) = view2.as_mut() {
            let snap = |p: u64| crate::edit::char_start(doc, p.min(len));
            v.sel = Sel::new(snap(v.sel.anchor), snap(v.sel.caret));
            // (past the end now: from the start, so revealing the caret, there too, scrolls to its page, not one row)
            (v.top, v.top_row) = (if v.top >= len && len > 0 { 0 } else { snap(v.top) }, 0);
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

    /// An untouched empty tab (a new window's): what's opened next takes its place.
    pub fn is_blank(&self) -> bool {
        self.doc.path.is_none() && self.doc.is_empty() && !self.doc.is_dirty() && !self.busy()
    }
}

/// Find and replace.
#[derive(Default)]
pub struct Find {
    pub open: bool,
    pub replace: bool,
    pub query: Query,
    pub replacement: String,
    pub matcher: Option<Matcher>,
    pub error: Option<String>,
    /// All matches of the query in the active document (when counted), for which version.
    pub found: Option<(u64, Found)>,
    count_job: Option<(u64, Job<Found>)>,
    /// The tab the last count was for.
    count_tab: u64,
    find_job: Option<(u64, bool, Sel, Job<Option<(u64, u64)>>)>,
    /// Find next and previous go on through every open tab (`App::find_in_tabs`).
    pub all_tabs: bool,
    /// What Enter in the find box does (the bar's list).
    pub on_enter: edit::OnEnter,
    /// The bar's arrows (or Shift+Enter) searched the tab shown since the search or `on_enter` last changed: it's
    /// searched as the search is typed even when Enter searches elsewhere (`OnEnter::searches_here`, issue #25).
    pub stepped: bool,
    /// That search on another thread: the versions of the texts searched and the selection it went on from.
    find_all: Option<(Vec<(u64, u64)>, Sel, Job<Option<(u64, u64, u64, bool)>>)>,
    /// Up and Down in a box go through its history: where they are in it (None: the text typed, kept in
    /// `history_typed` meanwhile).
    pub history_at: Option<usize>,
    history_typed: String,
    /// What was selected when the bar opened, and the match the search selected last (see `toggle_in_sel`).
    sel_before: Option<(u64, u64)>,
    last_match: Option<(u64, u64)>,
    /// The search as you type going on: the tab and what was selected in it, put back when nothing is found.
    live_from: Option<(u64, Sel)>,
}

/// Spell check's checker (`crate::spell`, Enchant: `super::spell`).
pub enum Spelling {
    NotYet,
    /// Made a moment after the window shows.
    Soon,
    Ready(crate::spell::Speller),
    /// No Enchant, or no dictionary.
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
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// View → Split (discussion #27): what the other view shows, and which has the keyboard (`crate::split`); the tab
    /// the view with the keyboard showed when `split_follow` last looked.
    pub split: Option<crate::split::Split>,
    pub split_shown: u64,
    /// The session had both views showing one tab: where its second view goes once its text is there (tab, anchor,
    /// caret, top).
    pub split_place: Option<(u64, u64, u64, u64)>,
    /// Splits put aside while another tab is shown alone, each back when one of its tabs is shown (`crate::split::
    /// Aside`).
    pub split_asides: Vec<crate::split::Aside>,
    /// The two panes as they were when they closed (View → Panes; each tab's own `Tab::pane`): open again, they're that
    /// way (`crate::split::panes_open`). None while they're open, or never opened.
    pub panes_kept: Option<crate::split::Aside>,
    /// The tab shown where the one pressed on is, before the press showed it: dragged away, that one is shown there again.
    pub tab_from: Option<u64>,
    /// The empty tab two panes opened with (`open_panes`): untouched, it goes once its pane shows another (`tidy_blank`).
    pub split_blank: Option<u64>,
    /// A file opened from a list of results goes into this pane, beside the list (Settings → Open results in the other
    /// pane), while it's being opened.
    open_side: Option<u8>,
    pub settings: Settings,
    pub theme: Theme,
    /// The text's style in the view with the keyboard.
    pub style: Style,
    /// View → Split: the other view's (its own word wrap and zoom: `Split::looks`; `styles_follow` in `mod.rs`).
    pub style2: Option<Style>,
    pub notify: Notify,
    /// What the look at the files on disk wakes when it's done (`Ui::poll_disk`: a refresh only if it found something).
    pub disk_notify: Option<Notify>,
    /// The last look at the files on disk found something to show.
    pub disk_found: bool,
    pub find: Find,
    pub asks: Vec<Ask>,
    /// A message in the status bar (and whether it's bad news), shown for `FLASH_FOR` from `flash_at`.
    pub flash: Option<(String, bool)>,
    pub flash_at: Instant,
    pub caret_on: bool,
    pub focused: bool,
    /// Tabs closed lately, for Reopen closed tab.
    pub closed: Vec<Closed>,
    /// The only tab, which the user is closing with Settings → Close Slate with the last tab on: once it's gone (after
    /// its question, or its save), Slate quits (`remove_tab`).
    pub quit_with_tab: Option<u64>,
    /// The tab the find bar's state (`find.open`, `find.replace`) is about (`follow_find_bar`).
    pub find_owner: u64,
    /// The user's keyboard shortcuts (Settings → Change keyboard shortcuts…), over Slate's own; changed: the window
    /// sets its accelerators again (`set_accels`).
    pub keymap: crate::shortcuts::Keymap,
    pub shortcuts_changed: bool,
    /// The system wants dark (when the theme follows it).
    pub system_dark: bool,
    /// The desktop's high contrast is on (then Slate is drawn in `Theme::high_contrast_fixed`).
    pub system_hc: bool,
    /// The window should be drawn again / its title and menus updated.
    pub dirty_view: bool,
    pub dirty_title: bool,
    /// Text for the clipboard, and a paste asked for (the window does both: GTK's clipboard is the window's).
    pub copy_out: Option<String>,
    pub paste_wanted: bool,
    /// The whole line copied with nothing selected: pasting just that puts it above the caret's line.
    copied_line: Option<String>,
    pub quitting: bool,
    pub session_dirty: bool,
    /// When the session was last written on another thread (`session::due`).
    pub session_started: Instant,
    /// The session being written on another thread (`session::start`).
    pub session_job: Option<Job<session::Outcome>>,
    /// Closing couldn't write the session: every unsaved tab is asked about.
    pub session_failed: bool,
    /// The caret should be shown (scrolled to) once the text is laid out; `reveal_center`: in the middle.
    pub reveal_pending: bool,
    pub reveal_center: bool,
    /// The other view's caret to be shown when it's next drawn (its text got shorter than where it was).
    pub reveal_other: bool,
    /// The font changed (zoom): the style is made again.
    pub restyle: bool,
    next_id: u64,
    disk_job: Option<Job<Vec<(u64, Option<crate::core::document::DiskInfo>)>>>,
    /// Searches kept highlighted in every tab, each in a color of its own (the find bar's Highlight, Alt+H), in the
    /// order they were added.
    pub highlights: Vec<(Query, Matcher)>,
    /// Spell check's checker.
    pub speller: Spelling,
    /// The checker is wanted: the window makes it a moment after it shows (at once in test mode).
    pub speller_wanted: bool,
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
    /// Go back and Go forward's places (Alt+Left, Alt+Right; issue #11).
    pub nav: edit::Nav,
    /// Replace all with this search and replacement instead of the find bar's (a word's spelling changed everywhere).
    pub replace_with: Option<(Matcher, Vec<u8>)>,
    /// Find in all tabs or in files on another thread, and the title of the tab of results it makes (issue #15).
    pub many: Option<crate::core::many::Running>,
    /// Replace in all tabs while its tasks run: the tabs, how many are done, the matches replaced, the tabs that had any.
    pub replacing: Option<crate::core::many::ReplaceInTabs>,
    /// The status bar's column (document version, caret, column) and selection size (version, start, end,
    /// characters), counted once for each.
    pub col_cache: std::cell::Cell<Option<(u64, u64, u64)>>,
    pub sel_cache: std::cell::Cell<Option<(u64, u64, u64, edit::Counts)>>,
    /// CSV and TSV: the caret's field as the status bar says it, for (tab, document version, caret).
    pub field_cache: std::cell::RefCell<Option<((u64, u64, u64), Option<String>)>>,
    /// `slate --wait`: a wait file to delete once all of its tabs are closed (`open_hinted`).
    pub waits: Vec<(PathBuf, Vec<u64>)>,
    /// The tabs Close other / saved / all tabs still has to close (`close_next`).
    pub closing: Vec<u64>,
    /// Insert pressed: typing replaces characters (for every tab, as on Windows).
    pub overtype: bool,
    /// The shown document's characters and words (tab id, document version, counts: `doc_counts_now`), and a count
    /// running on another thread for a bigger one, and since when the text it waits for is as it is.
    pub doc_counts: Option<(u64, u64, edit::Counts)>,
    count_job: Option<(Job<Option<edit::Counts>>, u64, u64)>,
    count_wait: Option<(u64, Instant)>,
}

fn now_text() -> String {
    // (local time, as `date +"%H:%M %Y-%m-%d"` gives it, without starting a program and waiting for it)
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return String::new();
        }
        format!("{:02}:{:02} {:04}-{:02}-{:02}", tm.tm_hour, tm.tm_min, tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
    }
}

impl App {
    pub fn new(settings: Settings, style: Style, notify: Notify, system_dark: bool) -> App {
        let mut app = App {
            tabs: Vec::new(),
            active: 0,
            split: None,
            split_shown: 0,
            split_asides: Vec::new(),
            panes_kept: None,
            tab_from: None,
            split_blank: None,
            open_side: None,
            split_place: None,
            theme: Theme::light(crate::theme::rgb(0x0067C0)),
            settings,
            style,
            style2: None,
            notify,
            disk_notify: None,
            disk_found: false,
            find: Find::default(),
            asks: Vec::new(),
            flash: None,
            flash_at: Instant::now(),
            caret_on: true,
            focused: true,
            closed: Vec::new(),
            quit_with_tab: None,
            find_owner: 0,
            keymap: crate::shortcuts::Keymap::new(&crate::shortcuts::read()),
            shortcuts_changed: false,
            system_dark,
            system_hc: false,
            dirty_view: true,
            dirty_title: true,
            copy_out: None,
            paste_wanted: false,
            copied_line: None,
            quitting: false,
            session_dirty: false,
            session_started: Instant::now(),
            session_job: None,
            session_failed: false,
            reveal_pending: false,
            reveal_center: false,
            reveal_other: false,
            restyle: false,
            next_id: 1,
            disk_job: None,
            highlights: Vec::new(),
            speller: Spelling::NotYet,
            speller_wanted: false,
            spell_word: None,
            menu_word: None,
            f7_wanted: false,
            f7: None,
            change_every_whole: None,
            nav: Default::default(),
            replace_with: None,
            many: None,
            replacing: None,
            col_cache: Default::default(),
            sel_cache: Default::default(),
            field_cache: Default::default(),
            waits: Vec::new(),
            closing: Vec::new(),
            overtype: false,
            doc_counts: None,
            count_job: None,
            count_wait: None,
        };
        app.apply_theme();
        app
    }

    pub fn dark(&self) -> bool {
        match self.settings.theme {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => self.system_dark,
        }
    }

    pub fn apply_theme(&mut self) {
        let accent = crate::theme::rgb(0x3584E4);
        self.theme = if self.system_hc {
            // (the desktop's high contrast wins over Slate's own light or dark, as on Windows: dark if the desktop is)
            Theme::high_contrast_fixed(self.system_dark)
        } else if self.dark() {
            Theme::dark(accent)
        } else {
            Theme::light(accent)
        };
        for t in &mut self.tabs {
            t.clear_caches();
        }
        self.dirty_view = true;
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub fn flash(&mut self, msg: impl Into<String>, bad: bool) {
        self.flash = Some((msg.into(), bad));
        self.flash_at = Instant::now();
        self.dirty_view = true;
    }

    /// What the status bar says in place of the caret's place: a recent message, else the work going on.
    pub fn status_message(&self) -> Option<(String, bool)> {
        if let Some(f) = self.flash.as_ref().filter(|_| self.flash_at.elapsed() < FLASH_FOR) {
            return Some(f.clone());
        }
        if self.tab().task.is_some() {
            return Some(("Working…".into(), false));
        }
        if self.find.find_job.is_some() {
            return Some(("Searching…".into(), false));
        }
        // (Find in all tabs or in files: how far it is, however long it takes)
        if let Some(r) = &self.many {
            return Some((r.status(), false));
        }
        None
    }

    /// Takes away a message that has shown long enough (the window's 2-second timer asks).
    /// Takes away a message shown for `FLASH_FOR`; returns whether it did (the window shows the caret's place again).
    pub fn expire_flash(&mut self) -> bool {
        if self.flash.is_some() && self.flash_at.elapsed() >= FLASH_FOR {
            self.flash = None;
            return true;
        }
        false
    }

    fn make_tab(&mut self, doc: Document) -> Tab {
        let id = self.next_id;
        self.next_id += 1;
        let indent = default_indent(&self.settings);
        let used: Vec<u32> = self.tabs.iter().filter(|t| t.doc.path.is_none()).map(|t| t.untitled).collect();
        let untitled = if doc.path.is_none() { (1..).find(|n| !used.contains(n)).unwrap_or(1) } else { 0 };
        Tab {
            id,
            untitled,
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
            indent,
            indent_picked: false,
            editorconfig: None,
            editorconfig_job: None,
            load: None,
            convert: None,
            index: None,
            save: None,
            task: None,
            filter_again: false,
            notice: None,
            notice_save_as: false,
            owner_ok: None,
            access_ok: None,
            goto: None,
            seen_disk: None,
            binary: false,
            backup: None,
            restore_at: None,
            session_version: 0,
            canon: None,
            title_override: None,
            results: None,
            reload: None,
            read_only: false,
            filter: None,
            restore_marks: None,
            structure: Structure::default(),
        }
    }

    /// `tab` among the tabs: at the end of the tab bar with the keyboard (with a tab bar for each view; else at the
    /// end), a result's file beside the list. Where it went.
    pub fn add_tab(&mut self, tab: Tab) -> usize {
        let side = self.open_side.filter(|_| self.bars()).unwrap_or(self.new_tab_side());
        self.add_tab_in(tab, side)
    }

    /// `tab` at the end of tab bar `side`. Where it went.
    fn add_tab_in(&mut self, mut tab: Tab, side: u8) -> usize {
        tab.side = side;
        let at = self.new_tab_at(side);
        // (into the first bar with the keyboard in the second: the tab shown moves up one)
        if !self.tabs.is_empty() && at <= self.active {
            self.active += 1;
        }
        self.tabs.insert(at, tab);
        at
    }

    pub fn new_untitled(&mut self) -> usize {
        let tab = self.make_tab(Document::new());
        self.active = self.add_tab(tab);
        self.dirty_title = true;
        self.dirty_view = true;
        self.active
    }

    /// A new tab with `text` (from the session), unsaved, its file `path` if it has one.
    pub fn add_text_tab(&mut self, text: &[u8], path: Option<PathBuf>, lang: Option<Lang>) -> usize {
        let mut doc = Document::from_text(text);
        doc.path = path.clone();
        doc.mark_dirty();
        let mut tab = self.make_tab(doc);
        tab.lang = lang.unwrap_or_else(|| detect(path.as_deref(), &tab.doc));
        if let Some(i) = edit::detect_indent(text) {
            tab.indent = i;
        }
        let i = self.add_tab(tab);
        // (EditorConfig's indentation once it's looked up: never on this thread)
        if let Some(p) = path {
            self.editorconfig_for(i, &p);
        }
        i
    }

    /// Opens files (or switches to the tab that has one open already); an untouched empty tab gives way to the
    /// first. One that isn't there is a new file, as on the command line.
    pub fn open_paths(&mut self, paths: &[PathBuf]) {
        self.open_paths_as(paths, true);
    }

    /// `open_paths`; `create`: a file that isn't there is a new one (else it can't be opened, and its tab goes: File →
    /// Open selected and a result of Find in files never make an empty tab of a name that isn't a file).
    pub fn open_paths_as(&mut self, paths: &[PathBuf], create: bool) {
        // (the tab shown changes: a message about the one before goes; see `open_handed`)
        if !paths.is_empty() {
            self.flash = None;
        }
        for p in paths {
            // `notes.txt:120:5`: that file at line 120, when there's no file of that very name. The open finds out,
            // on another thread, as the file system isn't asked here: a network drive that doesn't answer would
            // freeze the window. (Another name for a file open already is found once it's read: `opened`.)
            let suffix = line_suffix(p);
            let names = [Some(p.as_path()), suffix.as_ref().map(|s| s.0.as_path())];
            if let Some(i) = self.tabs.iter().position(|t| t.doc.path.as_deref().is_some_and(|q| names.contains(&Some(q)))) {
                self.active = i;
                if let Some((base, line, col)) = &suffix {
                    if self.tabs[i].doc.path.as_deref() == Some(base.as_path()) {
                        self.tabs[i].goto = Some((*line, *col));
                        self.apply_goto(i);
                    }
                }
                continue;
            }
            let reuse = self.tabs.len() == 1 && self.tabs[0].is_blank();
            let mut doc = Document::new();
            doc.path = Some(p.clone());
            let mut tab = self.make_tab(doc);
            tab.opened_from = self.tabs.get(self.active).map(|t| t.id).filter(|_| !reuse);
            // (where it was left: Settings → Reopen files where you left them)
            tab.restore_at = self.settings.place_of(p).map(|(caret, top)| (caret, caret, top));
            let notify = self.notify.clone();
            let full = p.clone();
            tab.load = Some(match suffix {
                Some((base, line, col)) => {
                    // (the line applies if `base` is what's read: `opened`)
                    tab.goto = Some((line, col));
                    Job::spawn(fileio::OPEN_STEPS, notify.clone(), move |ctx| fileio::open_either(&full, &base, notify, create, ctx))
                }
                None => Job::spawn(fileio::OPEN_STEPS, notify.clone(), move |ctx| fileio::open(&full, notify, create, ctx)),
            });
            if reuse {
                let (old, new) = (self.tabs[0].id, tab.id);
                self.tabs[0] = tab;
                self.active = 0;
                self.split_replaced(old, new);
            } else {
                self.active = self.add_tab(tab);
            }
        }
        self.dirty_title = true;
        self.dirty_view = true;
    }

    /// Opens files named on a command line (Slate's own, or another start's handed over): a message from before stays
    /// (what putting the session back said at the start), unless opening these says something itself.
    pub fn open_handed(&mut self, paths: &[PathBuf]) {
        let said = self.flash.take();
        self.open_paths(paths);
        if self.flash.is_none() {
            self.flash = said;
        }
    }

    /// What another start handed over with a hint (`slate:read-only;wait=<token>;text=<token>;insert=<token>;`:
    /// `mod::run_request`): standard input's text in a new tab (its file in the data folder's `handed` folder, read and
    /// deleted), `--insert`'s text in the tab shown then (`insert-tab=`: in a new tab), the files read only if asked,
    /// and `--wait`'s tabs noted (its wait file goes once they're all closed: `tab_gone`). Any other hint: the files as
    /// they are.
    pub fn open_hinted(&mut self, paths: &[PathBuf], hint: &str) {
        let Some(rest) = hint.strip_prefix("slate:") else { return self.open_handed(paths) };
        let (mut read_only, mut wait, mut text, mut insert) = (false, None, None, None);
        for part in rest.split(';') {
            match part.split_once('=') {
                Some(("wait", t)) => wait = Some(t.to_string()),
                Some(("text", t)) => text = Some(t.to_string()),
                Some(("insert", t)) => insert = Some((t.to_string(), false)),
                Some(("insert-tab", t)) => insert = Some((t.to_string(), true)),
                _ if part == "read-only" => read_only = true,
                _ => {}
            }
        }
        let handed = crate::settings::data_dir().join("handed");
        // (a token is `<pid>-<time>`: nothing that names a file outside that folder)
        let ours = |t: &String| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit() || b == b'-');
        let text_file = text.filter(ours).map(|t| handed.join(format!("stdin-{t}.txt")));
        let insert = insert.filter(|(t, _)| ours(t));
        let insert = insert.map(|(t, new_tab)| (handed.join(format!("insert-{t}.txt")), new_tab));
        let before: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let insert_file = insert.as_ref().map(|i| &i.0);
        let mut files: Vec<PathBuf> =
            paths.iter().filter(|p| Some(*p) != text_file.as_ref() && Some(*p) != insert_file).cloned().collect();
        let said = self.flash.take();
        // (more than a document holds in memory: opened as the file it's in, read on another thread like any big
        // file, never whole into memory; the file goes when its tab is closed, `handed_text`)
        let text_file = match text_file {
            Some(f) if std::fs::metadata(&f).is_ok_and(|m| m.len() > crate::core::io::MEM_LIMIT) => {
                files.push(f);
                None
            }
            other => other,
        };
        if let Some(f) = &text_file {
            if let Ok(bytes) = std::fs::read(f) {
                self.text_tab(&bytes);
            }
            let _ = std::fs::remove_file(f);
        }
        if let Some((f, new_tab)) = &insert {
            if std::fs::metadata(f).is_ok_and(|m| m.len() <= crate::cli::INSERT_MAX) {
                if let Ok(bytes) = std::fs::read(f) {
                    if *new_tab {
                        self.text_tab(&bytes);
                    } else {
                        self.insert_handed(&bytes);
                    }
                }
            }
            let _ = std::fs::remove_file(f);
        }
        if !files.is_empty() {
            self.open_paths(&files);
        }
        if self.flash.is_none() {
            self.flash = said;
        }
        let ids: Vec<u64> = self
            .tabs
            .iter()
            .filter(|t| !before.contains(&t.id) || t.doc.path.as_ref().is_some_and(|p| files.contains(p)))
            .map(|t| t.id)
            .collect();
        if read_only {
            for t in self.tabs.iter_mut().filter(|t| ids.contains(&t.id)) {
                t.read_only = true;
            }
        }
        if let Some(w) = wait.filter(ours) {
            let file = handed.join(format!("wait-{w}"));
            if ids.is_empty() {
                let _ = std::fs::remove_file(&file);
            } else {
                self.waits.push((file, ids));
            }
        }
        self.session_dirty = true;
        self.dirty_title = true;
        self.dirty_view = true;
    }

    /// `text` in a new unsaved tab, shown (in place of an untouched empty one).
    fn text_tab(&mut self, text: &[u8]) {
        let blank = self.tabs.len() == 1 && self.tabs[0].is_blank();
        let i = self.add_text_tab(text, None, None);
        self.active = i;
        if blank {
            // (its split shows the new tab: before the empty one goes, which would end it; "Untitled", its name, is free)
            let (old, new) = (self.tabs[0].id, self.tabs[i].id);
            self.split_replaced(old, new);
            self.remove_tab(0);
            self.tabs[self.active].untitled = 1;
        }
    }

    /// `slate --insert` (another start's, handed over): `text` put in the tab shown as a paste is (over the
    /// selection, at each cursor, into a column selection's lines), one step to undo. A tab that can't take it now
    /// (read only, lines of another tab, still opening...) isn't changed: the text goes in a new tab, saying why.
    pub fn insert_handed(&mut self, text: &[u8]) {
        if text.is_empty() {
            return;
        }
        if self.not_editable().is_none() {
            self.put_text(text, false);
            return;
        }
        self.text_tab(text);
        self.flash("The tab you were in can't be changed now (read only, or busy), so the text went in this new tab.", false);
    }

    /// Tab `id` closed: a `--wait` all of whose tabs are closed now is told (its wait file goes).
    fn tab_gone(&mut self, id: u64) {
        for (_, ids) in self.waits.iter_mut() {
            ids.retain(|&t| t != id);
        }
        self.waits.retain(|(file, ids)| {
            if ids.is_empty() {
                let _ = std::fs::remove_file(file);
            }
            !ids.is_empty()
        });
    }

    /// Every `--wait` is told (the window is closing).
    pub fn end_waits(&mut self) {
        for (file, _) in std::mem::take(&mut self.waits) {
            let _ = std::fs::remove_file(file);
        }
    }

    /// Find in all tabs, Find in files, Show only matching lines / lines not matching, and Find with the bar open
    /// (discussion #19): the find bar, opened with what's selected to search for (or, already open, its search as it
    /// is: the window puts the keyboard back in its box), with Enter set to do it.
    pub fn find_mode(&mut self, m: edit::OnEnter) {
        if self.find.open {
            // (what the user selected since is what Find in selection takes, as when the bar opens)
            let sel = self.tab().view.sel;
            let selected = (!sel.is_empty()).then(|| (sel.start(), sel.end()));
            if !(selected.is_some() && selected == self.find.last_match) {
                self.find.sel_before = selected;
            }
        } else {
            self.exec(Cmd::Find);
        }
        self.set_on_enter(m);
    }

    /// What Enter in the find box does, set: the tab shown is counted again, or not any more (`search_here`).
    pub fn set_on_enter(&mut self, m: edit::OnEnter) {
        let was = self.search_here();
        self.find.on_enter = m;
        self.find.stepped = false;
        if self.search_here() != was {
            self.start_count();
        }
        self.dirty_view = true;
    }

    /// Whether the search typed searches the tab shown as it's typed (its first match selected, its matches counted
    /// and marked): not while Enter searches elsewhere, unless the bar's arrows searched this tab since (issue #25).
    pub fn search_here(&self) -> bool {
        self.find.on_enter.searches_here() || self.find.stepped
    }

    /// Enter in the find box: what the bar's list says. Shift+Enter finds the previous match (or the next, when Enter
    /// finds the previous one).
    pub fn find_enter(&mut self, shift: bool) {
        use edit::OnEnter;
        match (self.find.on_enter, shift) {
            (OnEnter::Prev, s) => self.find_go(s),
            (_, true) => self.find_go(false),
            (OnEnter::Next, _) => self.find_go(true),
            (OnEnter::InTabs, _) => self.list_in_tabs(),
            (OnEnter::InFiles, _) => self.find_in_files(),
            (OnEnter::Filter, _) => self.filter_lines(false),
            (OnEnter::FilterNot, _) => self.filter_lines(true),
        }
    }

    /// Find next (`fwd`) or previous, in this tab or through all of them.
    fn find_go(&mut self, fwd: bool) {
        // (what searching as you type finds isn't kept: only a search gone on with)
        if self.find.matcher.is_some() {
            edit::remember(&mut self.settings.find_history, &self.find.query.text);
            // (the bar's arrows, or Shift+Enter, while Enter searches elsewhere: this tab counted and marked from now
            // on)
            if !self.search_here() {
                self.find.stepped = true;
                self.start_count();
            }
        }
        // (Find in selection keeps to the selection)
        if self.find.all_tabs && self.find.matcher.is_some() && self.tab().view.scope.is_none() && self.tabs.len() > 1 {
            self.find_in_tabs(fwd);
        } else {
            self.find_step(fwd);
        }
    }

    /// No search typed: the find bar opened if it isn't (what Enter does kept as it is), saying to type one and `then`.
    fn type_search_first(&mut self, then: &str) {
        if !self.find.open {
            let m = self.find.on_enter;
            self.exec(Cmd::Find);
            self.set_on_enter(m);
        }
        self.flash(format!("Type what to find, then {then}"), false);
    }

    /// Edit → Select → Word: the word at the caret, as a double-click selects it.
    fn select_word(&mut self) {
        let tab = &mut self.tabs[self.active];
        let (a, b) = tab.doc.word_at(tab.view.sel.caret);
        tab.view.block = None;
        tab.view.sel = Sel::new(a, b);
        tab.view.want_x = None;
        tab.doc.seal();
        self.reveal_pending = true;
    }

    /// Edit → Select → Line down / Line up: the selected lines whole (the caret's line, with nothing selected), the
    /// caret at the end it went to; then the caret's end a whole line further each time, as Shift+Down / Shift+Up
    /// move it (so one gives back what the other took).
    fn select_lines(&mut self, down: bool) {
        let tab = &mut self.tabs[self.active];
        let doc = &tab.doc;
        let sel = tab.view.sel;
        let (a, b) = (sel.start(), sel.end());
        let next = |p: u64| doc.next_newline(p).map_or(doc.len(), |n| n + 1);
        let whole = !sel.is_empty() && doc.line_start_of(a) == a && (b == doc.len() || doc.line_start_of(b) == b);
        tab.view.sel = if whole {
            let c = sel.caret;
            Sel::new(sel.anchor, if down { if c < doc.len() { next(c) } else { c } } else if c > 0 { doc.line_start_of(c - 1) } else { 0 })
        } else {
            // (a selection ending at a line's start doesn't take that line)
            let (a, b) = (doc.line_start_of(a), next(if b > a && doc.line_start_of(b) == b { b - 1 } else { b }));
            if down { Sel::new(a, b) } else { Sel::new(b, a) }
        };
        tab.view.block = None;
        tab.view.want_x = None;
        tab.doc.seal();
        self.reveal_pending = true;
    }

    /// Enter in the find box set to Show only matching lines (or lines not matching): the find bar's search (or the
    /// highlighted ones), the lines in a tab of their own.
    fn filter_lines(&mut self, invert: bool) {
        if self.find.matcher.is_none() && self.highlights.is_empty() {
            match self.find.error.clone() {
                Some(e) => self.flash(e, true),
                None => self.type_search_first("press Enter"),
            }
            return;
        }
        if !self.tab().doc.is_ready() {
            self.flash("Still reading the file's lines — try again in a moment.", true);
            return;
        }
        self.start_task(TaskKind::Filter(invert));
    }

    /// The lines a filter of tab `i` kept, in a tab of their own after it (or what it found when no line is kept).
    fn show_filtered(&mut self, i: usize, step: edit::FilterStep, src: Arc<crate::core::source::Source>, nl: u64, found: crate::core::search::Filtered) {
        let (invert, query) = (step.invert, step.query.as_str());
        let q: String = if query.chars().count() > 40 { query.chars().take(39).collect::<String>() + "…" } else { query.to_string() };
        if found.map.lines == 0 {
            self.flash(if invert { format!("Every line has “{q}”") } else { format!("No line has “{q}”") }, false);
            return;
        }
        // (lines of a tab of lines: of the tab those came from)
        let source = &self.tabs[i];
        let (origin, map, mut steps) = match &source.filter {
            Some(f) => (f.source, found.map.through(&f.map), f.steps.clone()),
            None => (source.id, found.map, Vec::new()),
        };
        steps.push(step.clone());
        let (lang, encoding, eol) = (source.lang, source.doc.encoding, source.doc.eol);
        let from = self.tabs.iter().find(|t| t.id == origin);
        let name = from.map_or_else(|| "the file".to_string(), |t| t.title());
        let total = from.and_then(|t| edit::text_lines(&t.doc));
        let mut doc = Document::from_buffer(crate::core::buffer::Buffer::from_source(src, nl));
        doc.encoding = encoding;
        doc.eol = eol;
        let lines = map.lines;
        let mut tab = self.make_tab(doc);
        // (not one of the untitled tabs: a new one's number doesn't count it)
        tab.untitled = 0;
        tab.lang = lang;
        tab.lang_picked = true;
        tab.filter = Some(FilterOf { source: origin, map: Arc::new(map), steps });
        tab.title_override = Some(if invert { format!("not “{q}” in {name}") } else { format!("“{q}” in {name}") });
        tab.notice = Some(edit::filtered_note(lines, total, &name, &q, invert, found.cut));
        // (beside its source, in its tab bar; or at the end of the other pane's: Settings → Open results in the other
        // pane)
        tab.side = self.results_side(i);
        let at = if tab.side == self.tabs[i].side { (i + 1).min(self.tabs.len()) } else { self.new_tab_at(tab.side) };
        let here = i == self.active;
        let title = tab.title();
        self.tabs.insert(at, tab);
        if here {
            self.active = at;
            self.find.found = None;
        } else {
            // (the user went on to another tab meanwhile: the lines wait behind)
            if self.active >= at {
                self.active += 1;
            }
            self.flash(format!("Found {}: tab {title}", edit::plural(lines, "line", "lines")), false);
        }
        self.dirty_title = true;
        self.dirty_view = true;
    }

    /// Tab `i`'s file was read again (a log that grew): its tabs of matching lines are made again from it, each on
    /// another thread (`refiltered`), once its lines are counted. A tab busy with something else is left as it is.
    fn filter_again(&mut self, i: usize) {
        if !self.tabs[i].doc.is_ready() {
            self.tabs[i].filter_again = true;
            return;
        }
        self.tabs[i].filter_again = false;
        let id = self.tabs[i].id;
        let snap = self.tabs[i].doc.snapshot();
        let notify = self.notify.clone();
        for t in self.tabs.iter_mut().filter(|t| t.task.is_none()) {
            let Some(f) = t.filter.as_ref().filter(|f| f.source == id) else { continue };
            let (steps, snap) = (f.steps.clone(), snap.clone());
            let job = Job::spawn(snap.len(), notify.clone(), move |ctx| match edit::filter_again(&steps, snap, ctx) {
                Ok((src, nl, map, found)) => TaskResult::Refiltered { src, nl, map, found },
                Err(_) if ctx.cancelled() => TaskResult::Cancelled,
                Err(e) => TaskResult::Failed(format!("Couldn't go through the lines again: {e}")),
            });
            t.task = Some(Task { kind: TaskKind::Refilter, job, version: t.doc.version });
        }
    }

    /// The lines of tab `i` (of matching lines) made again: the caret stays on its line, or at the end if it was
    /// there (following a log).
    fn refiltered(&mut self, i: usize, src: Arc<crate::core::source::Source>, nl: u64, map: crate::core::search::LineMap, found: crate::core::search::Filtered) {
        let Some(f) = self.tabs[i].filter.as_ref() else { return };
        let (origin, last) = (f.source, f.steps.last().cloned());
        let from = self.tabs.iter().find(|t| t.id == origin);
        let name = from.map_or_else(|| "the file".to_string(), |t| t.title());
        let total = from.and_then(|t| edit::text_lines(&t.doc));
        let tab = &mut self.tabs[i];
        let at_end = tab.view.sel.caret >= tab.doc.len() && !tab.doc.is_empty();
        let (line, top) = (tab.doc.line_of(tab.view.sel.caret).unwrap_or(0), tab.doc.line_of(tab.view.top).unwrap_or(0));
        let (encoding, eol) = (tab.doc.encoding, tab.doc.eol);
        let mut doc = Document::from_buffer(crate::core::buffer::Buffer::from_source(src, nl));
        doc.encoding = encoding;
        doc.eol = eol;
        let lines = map.lines;
        tab.doc = doc;
        // (the old text's rows and layouts go: the marks drawn next are taken from the rows on screen)
        tab.text_replaced();
        tab.view.bookmarks.clear();
        let len = tab.doc.len();
        let at = if at_end { len } else { tab.doc.line_start(line).unwrap_or(len) };
        tab.view.sel = Sel::at(at);
        tab.view.top = tab.doc.line_start(top).unwrap_or(0).min(at);
        if let Some(f) = tab.filter.as_mut() {
            f.map = Arc::new(map);
        }
        if let Some(step) = last {
            let q: String = if step.query.chars().count() > 40 { step.query.chars().take(39).collect::<String>() + "…" } else { step.query.clone() };
            tab.notice = Some(edit::filtered_note(lines, total, &name, &q, step.invert, found.cut));
        }
        if i == self.active {
            self.find.found = None;
            self.reveal_pending = at_end;
        }
        self.dirty_view = true;
    }

    /// Edit → Find in all tabs (issue #15): the lines the find bar's search matches in every tab (not tabs of matching
    /// lines or of results), listed in a tab of results (`many::in_tabs`).
    fn list_in_tabs(&mut self) {
        let Some(m) = self.search_for_many("press Enter") else { return };
        let query = self.find.query.clone();
        self.look_in_tabs(m, query, None);
    }

    /// Looks for `query` in every tab, into a new tab of results, or (`into`, Search again) the one it was in.
    fn look_in_tabs(&mut self, m: Matcher, query: crate::core::search::Query, into: Option<u64>) {
        use crate::core::many;
        let q = query.text.clone();
        let srcs: Vec<many::TabSource> = self
            .tabs
            .iter_mut()
            .filter(|t| t.filter.is_none() && t.results.is_none() && !t.loading())
            .map(|t| {
                let name = match t.doc.path.as_deref().and_then(|p| p.parent()).filter(|d| !d.as_os_str().is_empty()) {
                    Some(dir) => format!("{}  —  {}", t.title(), dir.display()),
                    None => t.title(),
                };
                (t.id, t.doc.version, name, t.doc.snapshot())
            })
            .collect();
        let job = Job::spawn(srcs.len() as u64, self.notify.clone(), move |ctx| Ok(many::in_tabs(&m, &q, srcs, ctx)));
        let title = format!("Found: {}", short_query(&query.text));
        self.start_many(job, title, "every tab".into(), false, many::Again { query, root: None }, into);
    }

    /// Edit → Find in files (issue #15): the lines the find bar's search matches in the text files in the folder of the
    /// tab's file and the folders in it (`many::in_files`), listed in a tab of results. On another thread: Esc stops it.
    fn find_in_files(&mut self) {
        // (a name given relative to where Slate started: in that folder)
        let root = self.tab().doc.path.as_deref().and_then(|p| p.parent()).map(|d| std::path::absolute(if d.as_os_str().is_empty() { Path::new(".") } else { d }).unwrap_or_else(|_| d.to_path_buf()));
        let Some(root) = root else {
            self.flash("Find in files looks in the folder of the tab's file: save this one first, or go to a tab with a file.", false);
            return;
        };
        let Some(m) = self.search_for_many("press Enter") else { return };
        let query = self.find.query.clone();
        self.look_in_files(m, query, root, None);
    }

    /// Looks for `query` in the files in `root` and its folders, into a new tab of results, or (`into`, Search again)
    /// the one it was in.
    fn look_in_files(&mut self, m: Matcher, query: crate::core::search::Query, root: PathBuf, into: Option<u64>) {
        use crate::core::many;
        let q = query.text.clone();
        let name = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
        let at = root.clone();
        let job = Job::spawn(1, self.notify.clone(), move |ctx| Ok(many::in_files_results(&m, &q, &at, ctx)));
        let title = format!("Found in files: {}", short_query(&query.text));
        self.start_many(job, title, format!("the files in {name}"), true, many::Again { query, root: Some(root) }, into);
    }

    /// Find in all tabs or in files started: kept running (`many::Running`), the status bar saying so until it ends.
    fn start_many(&mut self, job: Job<Result<crate::core::many::Results, String>>, title: String, what: String, files: bool, again: crate::core::many::Again, into: Option<u64>) {
        let from = (self.tab().id, self.tab().doc.version);
        // (no message of its own: the status bar's count shows at once, `status_message`)
        self.flash = None;
        self.many = Some(crate::core::many::Running { job, title, what, files, stopping: false, from, again: Some(again), into });
        self.dirty_view = true;
    }

    /// Search again (F5 in a tab of results or of matching lines, or Edit → Search again; Gavin's ask on issue #15):
    /// the lines made again from the same search, in the same tab, the caret on its line.
    fn search_again(&mut self) {
        let tab = self.tab();
        if let Some(src) = tab.filter.as_ref().map(|f| f.source) {
            match self.tabs.iter().position(|t| t.id == src) {
                Some(i) => {
                    self.filter_again(i);
                    self.flash("Going through the lines again…", false);
                }
                None => self.flash("The tab these lines came from is closed.", false),
            }
            return;
        }
        let Some(again) = tab.results.as_ref().and_then(|r| r.again.clone()) else {
            self.flash("Search again is for a tab of results or of matching lines (Find in all tabs, Find in files, Show only matching lines).", false);
            return;
        };
        if self.many.is_some() {
            self.flash("Still looking (Esc stops it)", true);
            return;
        }
        let m = match Matcher::new(&again.query) {
            Ok(m) => m,
            Err(e) => return self.flash(e, true),
        };
        let id = tab.id;
        match again.root {
            Some(root) => self.look_in_files(m, again.query, root, Some(id)),
            None => self.look_in_tabs(m, again.query, Some(id)),
        }
    }

    /// The find bar's search for Find in all tabs and the like, or None with the find bar opened to type one (`then`:
    /// what to do after that).
    fn search_for_many(&mut self, then: &str) -> Option<Matcher> {
        if self.many.is_some() {
            self.flash("Still looking (Esc stops it)", true);
            return None;
        }
        match (self.find.matcher.clone(), self.find.error.clone()) {
            (Some(m), _) => {
                edit::remember(&mut self.settings.find_history, &self.find.query.text.clone());
                Some(m)
            }
            (None, Some(e)) => {
                self.flash(e, true);
                None
            }
            (None, None) => {
                self.type_search_first(then);
                None
            }
        }
    }

    /// Esc: Find in all tabs or in files stops (what it found so far is still listed). False if none runs.
    pub fn stop_many(&mut self) -> bool {
        let Some(r) = self.many.as_mut() else { return false };
        if !r.stop() {
            return false;
        }
        let s = r.status();
        self.flash(s, false);
        true
    }

    /// Find in all tabs or in files finished: its results in a tab of their own (read only, not kept in the session),
    /// shown unless the user went on with something else meanwhile. While it runs, the status bar counts.
    fn poll_many(&mut self) -> bool {
        let Some(running) = self.many.as_mut() else { return false };
        let Some(r) = running.job.take() else {
            // (the status bar's count)
            if self.flash.is_none() || self.flash_at.elapsed() >= Duration::from_millis(1500) {
                self.dirty_view = true;
            }
            return true;
        };
        let Some(running) = self.many.take() else { return false };
        match r {
            Ok(results) if results.stopped && results.lines == 0 => self.flash("Stopped: nothing found until then", false),
            Ok(mut results) => {
                results.again = running.again.clone();
                let (stopped, lines) = (results.stopped, results.lines);
                // Search again: the same tab, its caret on its line (or the last)
                if let Some(k) = running.into.and_then(|id| self.tabs.iter().position(|t| t.id == id && t.results.is_some())) {
                    let tab = &mut self.tabs[k];
                    let (line, top) = (tab.doc.line_of(tab.view.sel.caret).unwrap_or(0), tab.doc.line_of(tab.view.top).unwrap_or(0));
                    let mut doc = Document::from_text(results.text.as_bytes());
                    doc.mark_saved();
                    tab.doc = doc;
                    tab.results = Some(std::sync::Arc::new(results));
                    // (the old text's rows and layouts go: the marks drawn next are taken from the rows on screen)
                    tab.text_replaced();
                    tab.view.bookmarks.clear();
                    let last = tab.doc.line_count().unwrap_or(1).saturating_sub(1);
                    let at = tab.doc.line_start(line.min(last)).unwrap_or(0);
                    tab.view.sel = Sel::at(at);
                    tab.view.top = tab.doc.line_start(top.min(last)).unwrap_or(0).min(at);
                    if k == self.active {
                        self.find.found = None;
                    }
                    let found = edit::plural(lines, "line", "lines");
                    self.flash(if stopped { format!("Stopped: {found} found until then") } else { format!("Searched again: {found}") }, false);
                    self.dirty_view = true;
                    return false;
                }
                let shown = (self.tab().id, self.tab().doc.version);
                let mut doc = Document::from_text(results.text.as_bytes());
                doc.mark_saved();
                let mut tab = self.make_tab(doc);
                tab.title_override = Some(running.title.clone());
                tab.untitled = 0;
                tab.read_only = true;
                tab.lang = Lang::Results;
                tab.lang_picked = true;
                tab.results = Some(std::sync::Arc::new(results));
                let at = self.add_tab_in(tab, self.results_side(self.active));
                let found = edit::plural(lines, "line", "lines");
                if running.may_show(shown) {
                    self.active = at;
                    self.flash(if stopped { format!("Stopped: {found} found until then") } else { "Enter or a double-click on a line goes there (F5 searches again)".to_string() }, false);
                } else {
                    // (the user went on meanwhile: the tab waits behind)
                    self.flash(format!("Found {found}: tab “{}”", running.title), false);
                }
                self.dirty_title = true;
                self.dirty_view = true;
            }
            Err(e) => self.flash(e, false),
        }
        false
    }

    /// Edit → Replace in all tabs (issue #15): the find bar's search replaced with its replacement in every tab that can
    /// be edited, each as its own Replace all (one undo step in each tab). Only with the replace box on screen: the
    /// replacement is what it shows.
    fn replace_in_tabs(&mut self) {
        self.replaced_check();
        if self.replacing.is_some() {
            self.flash("Still replacing (Esc stops it in the tab shown)", true);
            return;
        }
        if !(self.find.open && self.find.replace) {
            self.exec(Cmd::Replace);
            self.flash("Type what to find and its replacement, then Edit → Replace in all tabs", false);
            return;
        }
        let Some(m) = self.search_for_many("Edit → Replace in all tabs") else { return };
        let typed = self.find.replacement.clone();
        edit::remember(&mut self.settings.replace_history, &typed);
        let mut b = crate::core::many::ReplaceInTabs { replacement: typed.clone(), ..Default::default() };
        let mut ids = Vec::new();
        for t in &self.tabs {
            if t.read_only || t.filter.is_some() || t.results.is_some() {
                b.read_only += 1;
            } else if t.loading() || !t.doc.is_ready() {
                b.opening += 1;
            } else if t.task.is_some() {
                b.busy += 1;
            } else {
                ids.push(t.id);
            }
        }
        if ids.is_empty() {
            self.flash(format!("No tab to replace in: {}", b.message().trim_start_matches("No matches to replace in any tab; ")), false);
            return;
        }
        b.pending = ids.clone();
        self.replacing = Some(b);
        for id in ids {
            let Some(i) = self.tabs.iter().position(|t| t.id == id) else { continue };
            let replacement = edit::replacement(&typed, self.find.query.regex, self.tabs[i].doc.eol.as_bytes());
            self.replace_with = Some((m.clone(), replacement));
            self.start_task_in(i, TaskKind::ReplaceAll);
            // (a task that didn't start: done at once)
            if self.replace_with.take().is_some() || self.tabs[i].task.is_none() {
                if let Some(b) = self.replacing.as_mut() {
                    b.finished(id, 0, true);
                }
            }
        }
        self.flash("Replacing in every tab…", false);
        self.replaced_check();
    }

    /// One tab's Replace all of Replace in all tabs finished: its text changed (no message of its own).
    fn replaced_in(&mut self, i: usize, kind: TaskKind, version: u64, r: TaskResult) {
        let id = self.tabs[i].id;
        let (count, applied) = match &r {
            TaskResult::Content { count, .. } => (*count, self.tabs[i].doc.version == version),
            _ => (0, true),
        };
        if (count > 0 && applied) || !matches!(r, TaskResult::Content { .. }) {
            self.finish_task(i, kind, version, r);
        }
        if let Some(b) = self.replacing.as_mut() {
            b.finished(id, count, applied);
        }
        self.replaced_check();
    }

    /// Replace in all tabs: once every tab's is done (or its tab closed), what it did.
    pub fn replaced_check(&mut self) {
        let Some(b) = self.replacing.as_mut() else { return };
        let tabs = &self.tabs;
        b.prune(|id| tabs.iter().any(|t| t.id == id && t.task.is_some()));
        if b.done() {
            let msg = b.message();
            self.replacing = None;
            self.flash(msg, false);
        }
    }

    /// Enter or a double-click in a tab of matching lines: the caret's line, in the tab the lines came from. In a tab of
    /// results (Find in all tabs, Find in files): that result's tab or file, at its line (a file that isn't there any
    /// more isn't made anew).
    pub fn go_to_source(&mut self) {
        let tab = self.tab();
        if let Some(r) = tab.results.clone() {
            use crate::core::many::Place;
            let Some(place) = tab.doc.line_of(tab.view.sel.caret).and_then(|l| r.place(l).cloned()) else { return };
            match place {
                Place::Tab(id, line) => {
                    let Some(i) = self.tabs.iter().position(|t| t.id == id) else {
                        self.flash("That tab is closed.", true);
                        return;
                    };
                    let moved = r.moved(&Place::Tab(id, line), self.tabs[i].doc.version);
                    self.active = i;
                    self.find.found = None;
                    self.tabs[i].goto = Some((line + 1, 1));
                    self.goto_now(i);
                    self.dirty_title = true;
                    if moved {
                        self.flash(format!("The text changed since the search: line {} may be another now", edit::group(line + 1)), false);
                    }
                }
                // (`open_paths_as` takes `name:line`, and goes to the tab that has it if one does)
                Place::File(p, line) => {
                    // (in the other pane, beside the list: Settings → Open results in the other pane)
                    self.open_side = self.split.filter(|s| s.bars && self.settings.results_other_pane).map(|s| 1 - s.side());
                    self.open_paths_as(&[PathBuf::from(format!("{}:{}", p.display(), line + 1))], false);
                    self.open_side = None;
                }
            }
            return;
        }
        let Some(f) = &tab.filter else { return };
        let Some(line) = tab.doc.line_of(tab.view.sel.caret).and_then(|l| f.map.source(l)) else { return };
        let source = f.source;
        let Some(i) = self.tabs.iter().position(|t| t.id == source) else {
            self.flash("The tab these lines came from is closed.", true);
            return;
        };
        self.active = i;
        self.find.found = None;
        self.tabs[i].goto = Some((line + 1, 1));
        self.goto_now(i);
        self.dirty_title = true;
    }

    /// File → Print: GTK's print dialog for the tab (`Ask::Print`), unless it's far too long; `preview`: File →
    /// Print preview.
    fn print(&mut self, preview: bool) {
        let tab = self.tab();
        if tab.busy() {
            self.flash("Still working on the previous task (Esc cancels it).", true);
            return;
        }
        let Some(lines) = tab.doc.line_count() else {
            self.flash("Print works once the file's lines are counted (a moment).", true);
            return;
        };
        // (a selection can be printed instead, chosen in the dialog)
        let pages = if tab.view.sel.is_empty() { crate::print::estimate_pages(tab.doc.len(), lines) } else { 0 };
        if pages > crate::print::PAGES_MAX {
            let msg = format!("That's about {} pages: select the part to print, then print the selection.", crate::edit::group(pages));
            self.flash(msg, true);
            return;
        }
        self.asks.push(Ask::Print { pages, preview });
    }

    /// Whether anything runs in the background (test mode's `jobs` waits for it). Not the status bar's word count,
    /// which nothing waits for (as Windows' test mode: the same benchmarks timed it on Linux only); `counting`.
    pub fn busy(&self) -> bool {
        self.tabs.iter().any(|t| {
            t.busy() || t.index.is_some() || t.structure.busy() || t.structure.pausing() || t.editorconfig_job.is_some()
        }) || self.find_running()
            || self.disk_job.is_some()
            || self.session_job.is_some()
            || self.many.is_some()
            || self.f7.is_some()
    }

    /// The status bar's word count runs (test mode's `jobs:counts` waits for it too).
    pub fn counting(&self) -> bool {
        self.count_job.is_some()
    }

    /// Goes to the line asked for (`Tab::goto`) in tab `i` now, and shows it.
    pub fn goto_now(&mut self, i: usize) {
        // The view stays where it is when the line is in it (as on Windows); revealing scrolls it there otherwise.
        let (top, row) = (self.tabs[i].view.top, self.tabs[i].view.top_row);
        self.apply_goto(i);
        self.tabs[i].view.top = top;
        self.tabs[i].view.top_row = row;
        self.reveal_pending = true;
        self.reveal_center = true;
    }

    fn apply_goto(&mut self, i: usize) {
        let tab = &mut self.tabs[i];
        if tab.loading() || !tab.doc.is_ready() {
            return;
        }
        let Some((line, col)) = tab.goto.take() else { return };
        // (the column in characters, as the status bar counts them, not bytes: never inside one)
        let pos = edit::line_col_pos(&tab.doc, line, Some(col)).unwrap_or(tab.doc.len());
        tab.view.sel = Sel::at(pos);
        tab.view.want_x = None;
        tab.view.top = tab.doc.line_start_of(pos);
        tab.view.top_row = 0;
        self.dirty_view = true;
    }

    // ---- background work ----

    /// Picks up finished background work (called when a job says it's done, and by a timer while any runs).
    /// Returns whether anything still runs.
    /// Keeps the JSON or XML path (and the panel's rows, when it shows) up to date with the caret. Returns whether it
    /// waits for the typing to pause (to be looked at again after `structure::PAUSE`), and whether the panel's
    /// selected row changed (to be scrolled to).
    pub fn update_structure(&mut self, path_bar: bool, panel: bool) -> (bool, bool) {
        let notify = self.notify.clone();
        let tab = &mut self.tabs[self.active];
        if !tab.lang.has_structure() || !(path_bar || panel) {
            return (false, false);
        }
        // (every edit told to the structure before its rows are made again)
        tab.sync_view();
        let caret = tab.view.sel.caret;
        tab.structure.set_lang(tab.lang);
        if tab.task.as_ref().is_some_and(Task::replaces_text) {
            // (its text is about to be replaced: read once the new one is in)
            tab.structure.drop_reads();
            return (false, false);
        }
        if tab.structure.waiting(&tab.doc) {
            return (true, false);
        }
        tab.structure.follow = panel;
        let before = tab.structure.selected;
        tab.structure.update_path(&mut tab.doc, caret, &notify);
        if panel {
            tab.structure.rows(&mut tab.doc, &notify);
        }
        (false, tab.structure.selected != before)
    }

    /// Moves to a JSON or XML value: selects a small scalar, else puts the caret at its start (on a character's
    /// start either way: a selection ending inside one would let typing split it).
    fn jump_to_value(&mut self, start: u64, end: u64, container: bool) {
        let tab = &mut self.tabs[self.active];
        let len = tab.doc.len();
        let doc = &tab.doc;
        let on_char = |mut p: u64| {
            p = p.min(len);
            let from = p;
            while p > 0 && from - p < 3 && doc.byte_at(p).is_some_and(|b| b & 0xC0 == 0x80) {
                p -= 1;
            }
            p
        };
        let (start, end) = (on_char(start), on_char(end));
        tab.view.sel = if !container && end > start && end - start <= 64 * 1024 { Sel::new(start, end) } else { Sel::at(start) };
        tab.view.block = None;
        tab.view.want_x = None;
        tab.doc.seal();
        self.reveal_pending = true;
        self.reveal_center = true;
        self.caret_on = true;
        self.dirty_view = true;
    }

    /// Go to line with a JSON or XML path (`data[3].name`, `/catalog/book[3]`): its value.
    pub fn go_to_path(&mut self, text: &str) {
        let notify = self.notify.clone();
        let tab = &mut self.tabs[self.active];
        tab.structure.set_lang(tab.lang);
        match tab.structure.find_path(&mut tab.doc, text, &notify) {
            crate::structure::PathFound::At(a, b, container) => self.jump_to_value(a, b, container),
            crate::structure::PathFound::NotFound(why) => self.flash(why, true),
            crate::structure::PathFound::Reading => self.flash("Still reading the structure — try again in a moment.", true),
        }
    }

    /// A click on the path bar's segment `i`: its value.
    pub fn jump_path(&mut self, i: usize) {
        let tab = self.tab();
        if !tab.structure.path_current(&tab.doc) {
            self.flash("The path is being worked out again after your change — try again in a moment.", false);
            return;
        }
        if let Some(st) = tab.structure.path.as_ref().and_then(|p| p.get(i)).cloned() {
            let first = tab.doc.byte_at(st.start).unwrap_or(0);
            self.jump_to_value(st.start, st.end, matches!(first, b'{' | b'[' | b'<'));
        }
    }

    /// A click on the panel's row `i` (on its chevron, or a double-click: opened or closed).
    pub fn struct_click(&mut self, i: usize, chevron: bool, double: bool) {
        let Some(row) = self.tab().structure.rows.get(i).cloned() else { return };
        self.dirty_view = true;
        if row.expandable && (chevron || double) {
            self.tabs[self.active].structure.toggle(row.key);
        }
        if !chevron && row.end > row.start {
            // (rows from before a change: their places in the text now)
            let Some((start, end)) = self.tab().structure.place_now(&self.tab().doc, row.start, row.end) else {
                self.flash("The structure is being updated after your change — try again in a moment.", false);
                return;
            };
            self.tabs[self.active].structure.selected = Some(row.key);
            self.jump_to_value(start, end, row.kind.is_none_or(|k| k.is_container()));
        }
    }

    /// Counts the shown document's characters and words for the status bar: at once when it's small, on another
    /// thread up to 64 MiB once the typing pauses (meanwhile the tab's last count stands), not for a bigger one or
    /// one still being read. Returns whether it should be looked at again in a moment (a count waits or runs).
    pub fn doc_counts_now(&mut self) -> bool {
        // (at once, on every key, only this much: more waits for the typing to pause, as below)
        const AT_ONCE: u64 = 64 << 10;
        const MAX: u64 = 64 << 20;
        let tab = &self.tabs[self.active];
        let (id, version, len) = (tab.id, tab.doc.version, tab.doc.len());
        let last = self.doc_counts.filter(|c| c.0 == id);
        if last.is_some_and(|c| c.1 == version) || !tab.doc.is_ready() || tab.loading() || len > MAX {
            return false;
        }
        if len <= AT_ONCE {
            self.doc_counts = Some((id, version, edit::count(&tab.doc.read(0, len))));
            return false;
        }
        if self.count_job.is_some() {
            return true;
        }
        // (counting again after an edit waits until the typing stops a moment: the count's snapshot of the text ends
        // the piece the typing goes into)
        if last.is_some() {
            match self.count_wait {
                Some((v, at)) if v == version && at.elapsed() >= Duration::from_millis(700) => {}
                Some((v, _)) if v == version => return true,
                _ => {
                    self.count_wait = Some((version, Instant::now()));
                    return true;
                }
            }
        }
        let snap = self.tabs[self.active].doc.snapshot();
        let job = Job::spawn(len, self.notify.clone(), move |ctx| {
            let mut c = edit::Counter::default();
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
        true
    }

    /// The document's counts for the status bar (the tab's last, while it's counted again).
    pub fn counts_shown(&self) -> Option<edit::Counts> {
        self.doc_counts.filter(|c| c.0 == self.tab().id).map(|c| c.2)
    }

    pub fn poll_jobs(&mut self) -> bool {
        let mut running = false;
        if let Some((job, id, version)) = self.count_job.as_mut() {
            match job.take() {
                Some(r) => {
                    if let Some(c) = r {
                        self.doc_counts = Some((*id, *version, c));
                    }
                    self.count_job = None;
                    self.dirty_view = true;
                }
                None => running = true,
            }
        }
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        for id in ids {
            if let Some(i) = self.index_of(id) {
                running |= self.poll_tab(i);
            }
        }
        running |= self.poll_find();
        running |= self.poll_many();
        running |= self.poll_disk();
        running |= session::poll(self);
        running
    }

    /// What EditorConfig says for `path` (tab `i`'s file, or where it's being saved), if it's known yet: a file read
    /// brings it (`Opened::editorconfig`); else it's looked up on another thread (a folder on a share that dropped can
    /// take a minute to answer), and the indentation follows it once it's there.
    fn editorconfig_for(&mut self, i: usize, path: &Path) -> Option<crate::editorconfig::Props> {
        let notify = self.notify.clone();
        let t = &mut self.tabs[i];
        if let Some((p, props)) = &t.editorconfig {
            if p == path {
                return Some(*props);
            }
        }
        if !t.editorconfig_job.as_ref().is_some_and(|(p, _)| p == path) {
            let p = path.to_path_buf();
            t.editorconfig_job = Some((p.clone(), Job::spawn(0, notify, move |_| crate::editorconfig::for_file(&p))));
        }
        None
    }

    /// EditorConfig's answer for tab `i`'s file came: its indentation (unless the user picked one), and for an empty
    /// new document its line endings and encoding.
    fn apply_editorconfig(&mut self, i: usize) {
        let tab = &mut self.tabs[i];
        let Some((p, props)) = tab.editorconfig.as_ref().filter(|(p, _)| Some(p) == tab.doc.path.as_ref()) else { return };
        let _ = p;
        let (ec, eol, charset) = edit::editorconfig_of(props, self.settings.tab_size);
        if tab.doc.is_empty() && !tab.doc.is_dirty() {
            if let Some(e) = eol {
                tab.doc.eol = e;
            }
            if let Some(c) = charset {
                tab.doc.encoding = c;
                tab.doc.bom = matches!(c, Encoding::Utf8Bom | Encoding::Utf16Le | Encoding::Utf16Be);
            }
        }
        if let Some(ind) = ec.filter(|_| !tab.indent_picked) {
            tab.indent = ind;
        }
        self.dirty_view = true;
    }

    fn poll_tab(&mut self, i: usize) -> bool {
        let mut running = false;
        if let Some((path, job)) = self.tabs[i].editorconfig_job.as_mut() {
            match job.take() {
                Some(props) => {
                    let path = path.clone();
                    self.tabs[i].editorconfig_job = None;
                    self.tabs[i].editorconfig = Some((path, props));
                    self.apply_editorconfig(i);
                }
                None => running = true,
            }
        }
        if let Some(job) = self.tabs[i].load.as_mut() {
            match job.take() {
                Some(opened) => {
                    self.tabs[i].load = None;
                    if !self.opened(i, opened) {
                        // (the tab is gone: the rest isn't its own any more)
                        return false;
                    }
                }
                None => running = true,
            }
        }
        if let Some(job) = self.tabs[i].convert.as_mut() {
            match job.take() {
                Some(Ok(doc)) => {
                    self.tabs[i].convert = None;
                    self.loaded(i, doc, None);
                }
                Some(Err(e)) => {
                    self.tabs[i].convert = None;
                    self.tabs[i].notice = Some(format!("Couldn't read this file: {}", fileio::friendly_io(&e)));
                }
                None => running = true,
            }
        }
        if let Some(job) = self.tabs[i].index.as_mut() {
            match job.take() {
                Some(_) => {
                    let tab = &mut self.tabs[i];
                    tab.index = None;
                    tab.doc.poll_index();
                    tab.clear_caches();
                    let again = tab.filter_again;
                    if let Some(why) = tab.doc.index_error() {
                        tab.notice = Some(format!(
                            "Slate couldn't read all of this file ({why}), so line numbers and editing are off."
                        ));
                    }
                    self.apply_goto(i);
                    if again {
                        self.filter_again(i);
                    }
                    self.dirty_view = true;
                }
                None => running = true,
            }
        }
        if let Some(st) = self.tabs[i].save.as_mut() {
            match st.job.take() {
                Some(r) => {
                    let st = self.tabs[i].save.take().unwrap();
                    if !self.finish_save(i, st, r) {
                        // (the tab was closed: the rest isn't its own any more, and `i` may be past the end)
                        return false;
                    }
                    running |= self.tabs[i].save.is_some(); // saving again
                }
                None => running = true,
            }
        }
        // JSON and XML structure scans (and Format's caret, waiting for one)
        if self.tabs[i].structure.busy() && !self.tabs[i].structure.poll() {
            running = true;
        } else if self.tabs[i].format_at.is_some() {
            running |= self.format_path_back(i);
        }
        if let Some(t) = self.tabs.get_mut(i).and_then(|t| t.task.as_mut()) {
            match t.job.take() {
                Some(r) => {
                    let task = self.tabs[i].task.take().unwrap();
                    let id = self.tabs[i].id;
                    if task.kind == TaskKind::ReplaceAll && self.replacing.as_ref().is_some_and(|b| b.pending.contains(&id)) {
                        self.replaced_in(i, task.kind, task.version, r);
                    } else {
                        self.finish_task(i, task.kind, task.version, r);
                    }
                }
                None => running = true,
            }
        }
        running
    }

    /// Tab `i`'s file was read, or couldn't be. Returns false if the tab is gone: its file couldn't be opened, or
    /// another tab has that file open already (under another name: a link, `..`), which is shown instead.
    fn opened(&mut self, i: usize, opened: Opened) -> bool {
        self.dirty_title = true;
        self.dirty_view = true;
        if !opened.path.as_os_str().is_empty() {
            self.tabs[i].editorconfig = Some((opened.path.clone(), opened.editorconfig));
        }
        let id = self.tabs[i].id;
        let reading_again = self.tabs[i].reload.is_some();
        if opened.loading.is_ok() {
            let dup = opened.canon.as_ref().and_then(|c| self.tabs.iter().position(|t| t.id != id && t.canon.as_ref() == Some(c)));
            if let Some(k) = dup {
                // (a `--wait` for this tab waits for that one)
                let other = self.tabs[k].id;
                for (_, ids) in self.waits.iter_mut().filter(|(_, ids)| ids.contains(&id)) {
                    ids.retain(|&t| t != id);
                    ids.push(other);
                }
                let goto = self.tabs[i].goto.take().filter(|_| self.tabs[i].doc.path.as_deref() != Some(opened.path.as_path()));
                self.bars_losing(i);
                self.tabs.remove(i);
                let k = if k > i { k - 1 } else { k };
                self.active = k;
                if let Some(g) = goto {
                    self.tabs[k].goto = Some(g);
                    self.goto_now(k);
                }
                return false;
            }
            let tab = &mut self.tabs[i];
            if opened.canon.is_some() {
                tab.canon = opened.canon.clone();
            }
            if opened.read_only && !reading_again {
                tab.read_only = true;
            }
            if tab.doc.path.as_deref() == Some(opened.path.as_path()) {
                // (a file of that very name, colons and all: no line to go to)
                tab.goto = None;
            } else {
                // `notes.txt:120` was `notes.txt`
                tab.doc.path = Some(opened.path.clone());
            }
            if !reading_again {
                self.settings.add_recent(&opened.path);
                super::note_recent(&opened.path);
            }
        }
        match opened.loading {
            Ok(Loading::Ready(doc)) => self.loaded(i, doc, None),
            Ok(Loading::Indexing(doc, job)) => self.loaded(i, doc, Some(job)),
            Ok(Loading::Converting(job)) => self.tabs[i].convert = Some(job),
            Err(_) if opened.creatable => {
                // a new file: saving creates it
                let (ec, eol, charset) = edit::editorconfig_of(&opened.editorconfig, self.settings.tab_size);
                let tab = &mut self.tabs[i];
                tab.doc.path = Some(opened.path.clone());
                tab.lang = detect(Some(&opened.path), &tab.doc);
                // (as EditorConfig says, if it does)
                if let Some(e) = eol {
                    tab.doc.eol = e;
                }
                if let Some(c) = charset {
                    tab.doc.encoding = c;
                    tab.doc.bom = matches!(c, Encoding::Utf8Bom | Encoding::Utf16Le | Encoding::Utf16Be);
                }
                if let Some(ind) = ec.filter(|_| !tab.indent_picked) {
                    tab.indent = ind;
                }
                let name = tab.title();
                self.flash(format!("{name} is a new file: saving creates it."), false);
            }
            Err(e) => {
                // (the file looked for: not `name:line` as it was asked for)
                let name = opened.path.display().to_string();
                if reading_again {
                    // (the text as it was stays)
                    self.tabs[i].reload = None;
                    self.flash(format!("Couldn't read {name} again: {}", fileio::friendly_io(&e)), true);
                    return true;
                }
                self.flash(format!("Couldn't open {name}: {}", fileio::friendly_io(&e)), true);
                // the tab goes (unless it's the only one); the tab shown stays shown
                if self.tabs.len() > 1 {
                    // (back to the tab it was opened from, not whichever is beside it)
                    let back = self.tabs[i].opened_from.filter(|_| i == self.active);
                    let then = self.bars_losing(i);
                    self.tabs.remove(i);
                    self.keep_shown(i);
                    let at = |id: Option<u64>| id.and_then(|b| self.tabs.iter().position(|t| t.id == b));
                    if let Some(k) = at(back).or_else(|| at(then)) {
                        self.active = k;
                    }
                    self.tab_gone(id);
                    return false;
                }
                let tab = &mut self.tabs[i];
                tab.doc = Document::new();
                // (an untitled tab from now on, the only one)
                tab.untitled = 1;
                tab.goto = None;
            }
        }
        self.tabs[i].binary = opened.binary;
        if opened.binary {
            self.tabs[i].notice = Some("This looks like a binary file (a program, an image...): shown as text.".into());
        }
        true
    }

    fn loaded(&mut self, i: usize, mut doc: Document, index: Option<Job<bool>>) {
        let active = i == self.active;
        let tab = &mut self.tabs[i];
        if doc.path.is_none() {
            doc.path = tab.doc.path.clone();
        }
        tab.lang = if tab.lang_picked { tab.lang } else { detect(doc.path.as_deref(), &doc) };
        // EditorConfig first, the project's own rule (and for a new file, its line endings and encoding): what the file
        // read brought (`opened`)
        let props = tab.editorconfig.as_ref().filter(|(p, _)| Some(p) == doc.path.as_ref()).map(|(_, e)| *e).unwrap_or_default();
        let (ec, eol, charset) = edit::editorconfig_of(&props, self.settings.tab_size);
        if doc.is_empty() && !doc.is_dirty() {
            if let Some(e) = eol {
                doc.eol = e;
            }
            if let Some(c) = charset {
                doc.encoding = c;
                doc.bom = matches!(c, Encoding::Utf8Bom | Encoding::Utf16Le | Encoding::Utf16Be);
            }
        }
        let head = doc.read(0, (64 << 10).min(doc.len()));
        if let Some(ind) = ec.or_else(|| edit::detect_indent(&head)).filter(|_| !tab.indent_picked) {
            tab.indent = ind;
        }
        tab.doc = doc;
        tab.index = index;
        tab.structure = Structure::default();
        // (a shorter text than the other view showed: its caret's page too, when it's drawn)
        let len = tab.doc.len();
        if tab.view2.as_ref().is_some_and(|v| v.top >= len) && len > 0 {
            self.reveal_other = true;
        }
        let tab = &mut self.tabs[i];
        tab.text_replaced();
        let old = std::mem::take(&mut tab.view);
        // (the bookmarks stay: on line starts of the text as it is now)
        let mut marks = tab.restore_marks.take().unwrap_or(old.bookmarks.clone());
        edit::tidy_marks(&mut marks, &tab.doc);
        tab.view.bookmarks = marks;
        tab.seen_disk = None;
        let len = tab.doc.len();
        if let Some(follow_end) = tab.reload.take() {
            // read again after another program changed it: the view stays where it was (at the end, if the caret was:
            // a log that grows is followed)
            // (never inside a character or a line break: the text there may be another now)
            let snap = |p: u64| crate::edit::char_start(&tab.doc, p.min(len));
            let sel = if follow_end { Sel::at(len) } else { Sel::new(snap(old.sel.anchor), snap(old.sel.caret)) };
            // (a shorter text than the view showed: the caret's page, not an empty one past the end; from the start,
            // so revealing the caret, there too, scrolls to its page)
            let past = old.top >= len && len > 0;
            let top = if past { 0 } else { snap(old.top) };
            let v = &mut tab.view;
            v.sel = sel;
            v.top = top;
            v.scroll_x = old.scroll_x;
            if (follow_end || past) && active {
                self.reveal_pending = true;
            }
            // (this tab shown in the other view only: there, when it's drawn)
            let id = self.tabs[i].id;
            if (follow_end || past) && !active && self.split.is_some_and(|s| s.other == id) {
                self.reveal_other = true;
            }
            self.filter_again(i);
        } else if let Some((anchor, caret, top)) = tab.restore_at.take() {
            // (the file may have changed since: never inside a character or a line break, as Windows' Goto::Place)
            let snap = |p: u64| crate::edit::char_start(&tab.doc, p.min(len));
            tab.view.sel = Sel::new(snap(anchor), snap(caret));
            tab.view.top = snap(top);
        }
        self.apply_goto(i);
        self.dirty_title = true;
        self.dirty_view = true;
    }

    // ---- saving ----

    pub fn exec_save(&mut self, i: usize, close_after: bool) {
        match self.tabs[i].doc.path.clone() {
            Some(p) => {
                let enc = self.tabs[i].doc.encoding;
                self.start_save(i, p, enc, close_after, false);
            }
            None => {
                let tab = self.tabs[i].id;
                self.asks.push(Ask::SaveAs { tab, close_after });
            }
        }
    }

    pub fn start_save(&mut self, i: usize, path: PathBuf, encoding: Encoding, close_after: bool, lossy_ok: bool) {
        let notify = self.notify.clone();
        let final_newline = self.editorconfig_for(i, &path).and_then(|p| p.final_newline) == Some(true);
        let tab = &mut self.tabs[i];
        if tab.save.is_some() {
            self.flash("Still saving — try again when it's done.", true);
            return;
        }
        if !tab.doc.is_ready() || tab.loading() {
            self.flash("Still opening the file — try saving again in a moment.", true);
            return;
        }
        // (EditorConfig's insert_final_newline, if it's known for that file yet)
        let eol = tab.doc.eol.as_bytes().to_vec();
        if !tab.read_only && tab.filter.is_none() && edit::final_newline(&mut tab.doc, final_newline, &eol) {
            tab.sync_view();
        }
        let snap = tab.doc.snapshot();
        let state = tab.doc.state_id();
        let version = tab.doc.version;
        let bom = tab.doc.bom;
        let p = path.clone();
        let damaged = (tab.doc.bad_units > 0 || tab.doc.suspect) && !lossy_ok;
        let owner_ok = tab.owner_ok.as_deref() == Some(path.as_path());
        let access_ok = tab.access_ok.as_deref() == Some(path.as_path());
        // (to its own file: unless another program changed it just now, unseen by the look every 2 s)
        let looked = (tab.doc.path.as_deref() == Some(path.as_path())).then_some((tab.doc.disk, tab.seen_disk));
        let job = Job::spawn(snap.len(), notify, move |ctx| {
            if damaged {
                return Err(SaveError::Lossy);
            }
            if let Some(now) = looked.and_then(|(old, seen)| fileio::changed_outside(&p, old, seen)) {
                return Err(SaveError::Outside(now));
            }
            if !owner_ok && !fileio::owner_kept(&p) {
                return Err(SaveError::Owner);
            }
            fileio::save(&snap, &p, encoding, bom, lossy_ok, access_ok, ctx)
        });
        let doc = tab.doc.id();
        tab.save = Some(SaveTask { job, state, version, doc, path, encoding, close_after });
        tab.doc.seal();
        self.dirty_view = true;
    }

    /// The shortcuts file was saved: its keys count from now (the window sets them: `shortcuts_changed`), and what
    /// couldn't be used is said on its tab. Returns whether it was that file.
    fn shortcuts_saved(&mut self, i: usize, path: &Path) -> bool {
        if !crate::shortcuts::is_file(Some(path)) {
            return false;
        }
        let user = crate::shortcuts::read();
        self.keymap = crate::shortcuts::Keymap::new(&user);
        self.shortcuts_changed = true;
        if user.problems.is_empty() {
            self.flash("Saved — Slate uses these shortcuts now", false);
        } else {
            self.tabs[i].notice = Some(format!("Saved, but not all of it can be used: {}", user.problems.join("; ")));
            self.tabs[i].notice_save_as = false;
            self.flash("Saved, but not all of it can be used (see above the text)", true);
        }
        true
    }

    /// Tab `i`'s save ended. Returns false if the tab is gone: it was closed once saved (`close_after`).
    fn finish_save(&mut self, i: usize, st: SaveTask, r: Result<Saved, SaveError>) -> bool {
        match r {
            Ok(saved) => {
                let tab = &mut self.tabs[i];
                if tab.doc.id() != st.doc {
                    self.flash("Saved", false);
                    if self.quitting && self.tabs.iter().all(|t| t.save.is_none()) {
                        self.asks.push(Ask::Quit);
                    }
                    return true;
                }
                let ext = |p: &Path| p.extension().map(|e| e.to_ascii_lowercase());
                let renamed = tab.doc.path.as_deref().map(ext) != Some(ext(&st.path));
                let moved = tab.doc.path.as_deref() != Some(st.path.as_path());
                tab.doc.path = Some(st.path.clone());
                // (another open of the file it is now finds this tab; the shortcuts tab saved as a file is that file)
                tab.canon = saved.canon;
                tab.title_override = None;
                // (a tab of results saved as a file is that file now: a tab like any other, kept in the session)
                if tab.results.take().is_some() {
                    tab.read_only = false;
                    tab.lang_picked = false;
                }
                tab.doc.encoding = st.encoding;
                tab.doc.disk = saved.disk;
                tab.doc.mark_saved_at(st.state);
                tab.doc.bad_units = 0;
                tab.doc.suspect = false;
                tab.seen_disk = None;
                if let Some((src, start, nl)) = saved.rebase {
                    if tab.doc.version == st.version {
                        tab.doc.rebase_on(src, start, nl);
                    }
                }
                if renamed && !tab.lang_picked {
                    tab.lang = detect(Some(&st.path), &tab.doc);
                    tab.clear_caches();
                }
                tab.notice = None;
                tab.notice_save_as = false;
                let name = tab.title();
                self.settings.add_recent(&st.path);
                super::note_recent(&st.path);
                self.session_dirty = true;
                // (a file somewhere new, a new tab's first save: EditorConfig's rule there, which may have come back
                // before the save gave the tab that path)
                if moved {
                    self.apply_editorconfig(i);
                }
                if saved.lossy && st.encoding == Encoding::Ansi {
                    self.flash("Some characters can't be stored in ANSI and were saved as \"?\".", true);
                } else if saved.lossy {
                    self.flash(format!("Bytes that weren't text were saved in {} as \"\u{FFFD}\".", st.encoding.label()), true);
                } else if !self.shortcuts_saved(i, &st.path) {
                    self.flash(format!("Saved {name}"), false);
                }
                let closed = st.close_after && !self.tabs[i].doc.is_dirty();
                if closed {
                    self.remove_tab(i);
                }
                // (closing waited for this save: it carries on)
                if self.quitting && self.tabs.iter().all(|t| t.save.is_none()) {
                    self.asks.push(Ask::Quit);
                }
                if closed {
                    self.dirty_title = true;
                    self.dirty_view = true;
                    return false;
                }
            }
            Err(SaveError::Lossy) => {
                let tab = self.tabs[i].id;
                self.asks.push(Ask::Lossy { tab, path: st.path, encoding: st.encoding, close_after: st.close_after });
            }
            Err(SaveError::Owner) => {
                let tab = self.tabs[i].id;
                self.asks.push(Ask::Owner { tab, path: st.path, encoding: st.encoding, close_after: st.close_after });
            }
            Err(SaveError::Access) => {
                let tab = self.tabs[i].id;
                self.asks.push(Ask::Access { tab, path: st.path, encoding: st.encoding, close_after: st.close_after });
            }
            Err(SaveError::Cancelled) => {
                self.flash("Saving was cancelled.", false);
                self.quitting = false;
            }
            Err(e @ SaveError::Outside(now)) => {
                // (told now: saving again keeps the user's version, as after the look's own notice)
                let tab = &mut self.tabs[i];
                tab.seen_disk = Some(Some(now));
                tab.notice = Some(e.to_string());
                tab.notice_save_as = false;
                self.flash("Not saved: another program changed the file (see above the text).", true);
                self.quitting = false;
            }
            Err(e) => {
                let tab = &mut self.tabs[i];
                tab.notice = Some(format!("Couldn't save {}: {e}", st.path.display()));
                tab.notice_save_as = true;
                self.flash("Couldn't save (see above the text).", true);
                self.quitting = false;
            }
        }
        self.dirty_title = true;
        self.dirty_view = true;
        true
    }

    // ---- tabs ----

    /// Closes tab `i`: right away when it has nothing unsaved (or the session keeps its text: no, a closed tab's
    /// text isn't kept anywhere, so unsaved changes are asked about).
    /// Ctrl+W, a tab's ×: `close_tab`; with Settings → Close Slate with the last tab on, Slate quits once the only tab is
    /// gone (after its question, or its save).
    pub fn close_tab_by_user(&mut self, i: usize) {
        let last = self.settings.close_with_last_tab && self.tabs.len() == 1;
        self.quit_with_tab = self.tabs.get(i).filter(|_| last).map(|t| t.id);
        self.close_tab(i);
    }

    pub fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return; // (an index from the tab strip as it was last drawn)
        }
        if let Some(st) = self.tabs[i].save.as_mut() {
            // (when nothing was typed since, it closes once saved; otherwise closing it again asks)
            st.close_after = true;
            self.flash("Saving… the tab closes once that's done.", false);
            return;
        }
        if self.tabs[i].doc.is_dirty() {
            let tab = self.tabs[i].id;
            self.asks.push(Ask::CloseUnsaved { tab });
            return;
        }
        self.remove_tab(i);
    }

    /// Closes the tabs `closing` lists (Close other / saved / all tabs) one after another; an unsaved one is asked
    /// about first, and its answer carries on (Cancel stops: `closing` is emptied).
    pub fn close_next(&mut self) {
        while let Some(&id) = self.closing.first() {
            let Some(i) = self.index_of(id) else {
                self.closing.remove(0);
                continue;
            };
            if self.tabs[i].doc.is_dirty() && !self.tabs[i].saving() {
                self.asks.push(Ask::CloseUnsaved { tab: id });
                return;
            }
            self.closing.remove(0);
            self.close_tab(i);
        }
    }

    /// Reads tab `i`'s file again (in `force`'s encoding, else as it's found to be), the view where it was (at the
    /// end if the caret was there); what wasn't saved goes.
    pub fn reload(&mut self, i: usize, force: Option<Encoding>) {
        let notify = self.notify.clone();
        let tab = &mut self.tabs[i];
        let Some(path) = tab.doc.path.clone() else { return };
        if tab.save.is_some() || tab.task.is_some() {
            // (what's read now could be from before the save, which then lands on another document)
            self.flash("Still busy with this tab — reload when it's done.", true);
            return;
        }
        if tab.reload.is_none() || tab.load.is_none() {
            tab.reload = Some(tab.view.sel.caret >= tab.doc.len() && !tab.doc.is_empty());
        }
        tab.goto = None;
        tab.notice = None;
        tab.notice_save_as = false;
        tab.convert = None;
        tab.seen_disk = None;
        let prev = tab.doc.buffer().sources().iter().find(|s| s.file_path() == Some(path.as_path())).cloned();
        tab.load = Some(Job::spawn(fileio::OPEN_STEPS, notify.clone(), move |ctx| fileio::reload(&path, notify, prev, force, ctx)));
        self.session_dirty = true;
        self.dirty_view = true;
    }

    pub fn remove_tab(&mut self, i: usize) {
        // (a tab bar for each view: what its view shows then, worked out while it's still there)
        let then = self.bars_closing(i);
        let tab = self.tabs.remove(i);
        let id = tab.id;
        if !self.waits.is_empty() {
            self.tab_gone(tab.id);
        }
        // (a tab Replace in all tabs was replacing in: done, as closed)
        if self.replacing.is_some() {
            self.replaced_check();
        }
        match tab.doc.path.clone() {
            // (big piped-in text, opened as the file it was put in: that goes with its tab, and can't be reopened)
            Some(p) if handed_text(&p) => {
                drop(tab);
                let _ = std::fs::remove_file(&p);
            }
            Some(p) => {
                if tab.doc.disk.is_some() {
                    self.settings.remember_place(&p, tab.view.sel.caret, tab.view.top);
                }
                self.closed.retain(|c| c.path != p);
                let lang = tab.lang_picked.then_some(tab.lang);
                let indent = tab.indent_picked.then_some(tab.indent);
                self.closed.push(Closed { path: p, lang, indent });
                if self.closed.len() > 20 {
                    self.closed.remove(0);
                }
            }
            None => {}
        }
        if self.tabs.is_empty() {
            self.new_untitled();
            // (the user closed the last tab, and Slate goes with it: Settings → Close Slate with the last tab)
            if self.quit_with_tab.take() == Some(id) && self.settings.close_with_last_tab {
                self.asks.push(Ask::Quit);
            }
        }
        self.keep_shown(i);
        if let Some(k) = then.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
            self.active = k;
        }
        self.session_dirty = true;
        self.dirty_title = true;
        self.dirty_view = true;
    }

    /// Tab `removed` was taken out: the tab shown stays the one shown (the next, if it was that one).
    fn keep_shown(&mut self, removed: usize) {
        if self.active > removed || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1).min(self.tabs.len() - 1);
        }
    }

    pub fn activate(&mut self, i: usize) {
        if i < self.tabs.len() && i != self.active {
            self.active = i;
            // (a message belongs to the tab it was about: it stood where the caret's place shows)
            self.flash = None;
            self.find.found = None;
            self.dirty_title = true;
            self.dirty_view = true;
        }
    }

    // ---- editing ----

    pub fn editable(&mut self) -> bool {
        match self.not_editable() {
            Some((why, bad)) => {
                self.flash(why, bad);
                false
            }
            None => true,
        }
    }

    /// Why the tab shown can't be edited now (and whether that's said as a problem), if it can't.
    fn not_editable(&self) -> Option<(&'static str, bool)> {
        let tab = &self.tabs[self.active];
        if tab.filter.is_some() {
            Some(("These are lines of another tab, to look through: Enter or a double-click goes to one there.", false))
        } else if tab.read_only {
            Some(("This tab is read only: click “Read only” on the right (or File → Read only) to edit it.", true))
        } else if tab.loading() {
            Some(("Still opening the file…", false))
        } else if !tab.doc.is_ready() {
            Some(("Still reading this file's lines — editing is on once that's done.", false))
        } else if tab.task.is_some() {
            Some(("Still working on this file…", false))
        } else {
            None
        }
    }

    /// After the text changed: the view takes the changes, the caret is shown (a column selection ends: what keeps
    /// one sets it again after this).
    pub fn after_edit(&mut self, cx_reveal: bool) {
        let tab = &mut self.tabs[self.active];
        tab.view.block = None;
        tab.sync_view();
        tab.view.want_x = None;
        // (with the find bar open the last count stays shown until `keep_count`'s next one is in, so its message and
        // the matches on screen don't blink with every key)
        if !self.find.open {
            self.find.found = None;
        }
        self.session_dirty = true;
        self.dirty_title = true;
        self.dirty_view = true;
        self.caret_on = true;
        if cx_reveal {
            self.reveal_pending = true;
        }
    }

    // ---- spell check ----

    /// Words spelled wrong on screen, but not one the caret is at the end of while the text has the keyboard (being
    /// typed); none in tabs that can't be edited. The first time, the checker is asked for (`speller_wanted`).
    pub fn misspelled(&mut self, g: &Geom, focused: bool) -> Vec<(u64, u64)> {
        let tab = self.tab();
        if !self.settings.spell_check
            || tab.read_only
            || tab.binary
            || tab.filter.is_some()
            || !crate::spell::checks(tab.lang)
            || crate::shortcuts::is_file(tab.doc.path.as_deref())
        {
            return Vec::new();
        }
        let caret = tab.view.sel.caret;
        if matches!(self.speller, Spelling::NotYet) {
            self.speller = Spelling::Soon;
            self.speller_wanted = true;
        }
        if !matches!(self.speller, Spelling::Ready(_)) {
            return Vec::new();
        }
        let words = self.with_view(g, |v, cx| {
            v.layout_rows(cx);
            v.spell_words(cx)
        });
        let Spelling::Ready(s) = &mut self.speller else { return Vec::new() };
        words.into_iter().filter(|(_, b, w)| (*b != caret || !focused) && s.wrong(w)).map(|(a, b, _)| (a, b)).collect()
    }

    /// Makes spell check's checker (Enchant: `super::spell`).
    pub fn make_speller(&mut self, scripted: bool) {
        self.speller = super::spell::speller(scripted).map_or(Spelling::Unavailable, Spelling::Ready);
    }

    /// A word spelled wrong at (`x`, `y`) in the text area: what it may have been meant to be, with the word noted for
    /// the menu's commands (`spell_word`). None: not one there.
    pub fn spelling_at(&mut self, g: &Geom, x: f64, y: f64) -> Option<Vec<String>> {
        self.spell_word = None;
        // (F7's word is for this menu only, whatever it shows)
        let menu_word = self.menu_word.take();
        let tab = self.tab();
        if !self.settings.spell_check || tab.read_only || tab.filter.is_some() || tab.results.is_some() || !matches!(self.speller, Spelling::Ready(_)) {
            return None;
        }
        // (F7's word: by where it is, as the rows on screen may not be laid out for it yet)
        let (pos, words) = match menu_word {
            Some(p) => (p, self.with_view(g, |v, cx| v.words_at(cx, p).1)),
            None => self.with_view(g, |v, cx| (v.pos_at(cx, x, y), v.spell_words(cx))),
        };
        let (start, end, word) = words.into_iter().find(|&(a, b, _)| a <= pos && pos <= b)?;
        let Spelling::Ready(s) = &mut self.speller else { return None };
        if !s.wrong(&word) {
            return None;
        }
        let suggestions = s.suggest(&word);
        let tab = self.tab();
        self.spell_word = Some(SpellWord { tab: tab.id, version: tab.doc.version, start, end, word, suggestions: suggestions.clone() });
        Some(suggestions)
    }

    /// Puts suggestion `i` in place of the word the menu was for (while the text is as it was).
    fn spell_replace(&mut self, i: usize) {
        let Some(w) = self.spell_word.take() else { return };
        let Some(s) = w.suggestions.get(i) else { return };
        if self.tab().id != w.tab || self.tab().doc.version != w.version || !self.editable() {
            return;
        }
        let tab = &mut self.tabs[self.active];
        tab.doc.seal();
        tab.view.sel = edit::replace_selection(&mut tab.doc, Sel { anchor: w.start, caret: w.end }, s.as_bytes(), EditKind::Other);
        tab.doc.seal();
        self.after_edit(true);
    }

    /// Go back's places follow the caret (`edit::Nav`): after each change (`Ui::with`).
    pub fn note_spot(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let now = edit::Spot { tab: tab.id, pos: tab.view.sel.caret };
        // (a screenful of lines, as Page Down moves: not a jump)
        self.nav.note_in(now, &tab.doc, tab.view.rows.len());
    }

    /// Edit → Go back (`back`) or Go forward (issue #11): to the tab and place the caret jumped from.
    fn go_nav(&mut self, back: bool) {
        let tab = self.tab();
        let now = edit::Spot { tab: tab.id, pos: tab.view.sel.caret };
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        match self.nav.go(back, now, |t| ids.contains(&t)) {
            Some(s) => {
                if let Some(k) = self.tabs.iter().position(|t| t.id == s.tab) {
                    self.activate(k);
                }
                let tab = &mut self.tabs[self.active];
                let pos = edit::char_start(&tab.doc, s.pos.min(tab.doc.len()));
                tab.view.block = None;
                tab.view.sel = Sel::at(pos);
                tab.view.want_x = None;
                tab.doc.seal();
                self.reveal_pending = true;
                self.reveal_center = true;
            }
            None => self.flash(if back { "Nothing to go back to" } else { "Nothing to go forward to" }, false),
        }
    }

    /// Notes where each tab's file was left (Settings → Reopen files where you left them), as Slate closes.
    pub fn remember_places(&mut self) {
        let places: Vec<(PathBuf, u64, u64)> = self
            .tabs
            .iter()
            .filter(|t| t.doc.disk.is_some())
            .filter_map(|t| Some((t.doc.path.clone()?, t.view.sel.caret, t.view.top)))
            .collect();
        for (p, caret, top) in places.into_iter().rev() {
            self.settings.remember_place(&p, caret, top);
        }
    }

    /// File → Open selected file or link (issue #7; `at`: the text's menu's place, see `links::target_in`): a file in a
    /// tab of its own (at its line, for `name:12`), opened as Open does it; a web link in the browser. Never runs a
    /// program.
    fn open_selection(&mut self, at: Option<u64>) {
        use crate::links::Target;
        let tab = self.tab();
        match crate::links::target_in(&tab.doc, tab.view.sel, at, false) {
            Ok(Target::Link(url)) => {
                self.flash(format!("Opening {url} in your browser"), false);
                self.asks.push(Ask::OpenLink(url));
            }
            Ok(Target::File(p, at)) => {
                // (`open_paths` takes `name:line:column` as Slate's command line does; a name that isn't a file is
                // no new file)
                let p = match at {
                    Some((l, c)) => PathBuf::from(format!("{}:{l}:{c}", p.display())),
                    None => p,
                };
                self.open_paths_as(&[p], false);
            }
            Err(e) => self.flash(e, false),
        }
    }

    /// The spell check menu's Change every … to: suggestion `i` in place of the word everywhere the spell check would
    /// mark it (`spell::places_of`: not in code, a file name or a link, which it passes over), one undo step. A text
    /// over `CHANGE_EVERY_MAX` (too much to look through here) gets a whole-word Replace all on a job. Issue #12.
    pub fn spell_replace_all(&mut self, g: &Geom, i: usize) {
        let Some(w) = self.spell_word.take() else { return };
        let Some(s) = w.suggestions.get(i).cloned() else { return };
        if self.tab().id != w.tab || !self.editable() {
            return;
        }
        let len = self.tab().doc.len();
        if len <= crate::spell::CHANGE_EVERY_MAX {
            let places = self.with_view(g, |v, cx| crate::spell::places_of(&w.word, len, |p| v.words_at(cx, p)));
            if places.is_empty() {
                return;
            }
            let tab = &mut self.tabs[self.active];
            tab.doc.seal();
            tab.view.sel = edit::replace_places(&mut tab.doc, &places, s.as_bytes(), tab.view.sel);
            tab.doc.seal();
            self.after_edit(true);
            self.flash(format!("Changed “{}” to “{s}” in {}", w.word, edit::plural(places.len() as u64, "place", "places")), false);
            return;
        }
        // (its message says it was every whole word this time)
        self.change_every_whole = Some(self.tab().id);
        let q = Query { text: w.word.clone(), match_case: true, whole_word: true, regex: false };
        match Matcher::new(&q) {
            Ok(m) => {
                self.replace_with = Some((m, s.as_bytes().to_vec()));
                self.start_task(TaskKind::ReplaceAll);
                // (not taken if the task didn't start)
                self.replace_with = None;
            }
            Err(e) => self.flash(e, true),
        }
    }

    /// F7: the next word spelled wrong after the caret (round to the start), selected, with the spell check menu
    /// open at it (issue #12). Looks through `LOOK` bytes at a time.
    pub fn next_misspelling(&mut self, g: &Geom) {
        let tab = self.tab();
        if !self.settings.spell_check {
            self.flash("Spell check is off (View → Spell check)", false);
            return;
        }
        if tab.read_only || tab.results.is_some() {
            self.flash("This tab is read only: F7 finds words to correct", false);
            return;
        }
        if tab.binary || tab.filter.is_some() || !crate::spell::checks(tab.lang) {
            let what = if tab.binary {
                "binary files".to_string()
            } else if tab.filter.is_some() {
                "a tab of matching lines".to_string()
            } else {
                format!("{} files", tab.lang.label())
            };
            self.flash(format!("Slate doesn't check the spelling in {what}"), false);
            return;
        }
        match &self.speller {
            Spelling::Ready(_) => {}
            Spelling::Unavailable => {
                self.flash("There's no spell checker: Slate uses Enchant, with a dictionary for your language", true);
                return;
            }
            other => {
                // (made a moment after it's asked for; F7 again by itself once it's ready)
                if matches!(other, Spelling::NotYet) {
                    self.speller = Spelling::Soon;
                }
                self.speller_wanted = true;
                self.f7_wanted = true;
                self.flash("Spell check is starting…", false);
                return;
            }
        }
        // (F7 again while one goes round in this text: it goes on; else one starts at the selection's end)
        let (id, version, from) = (tab.id, tab.doc.version, tab.view.sel.end());
        if !self.f7.is_some_and(|r| r.tab == id && r.version == version) {
            self.f7 = Some(crate::spell::Round::new(id, version, from));
        }
        self.f7_slice(g);
    }

    /// A part of F7's round (`spell::Round`, `F7_TIME` long): the word it finds selected with its menu, "No words spelled
    /// wrong" back where it began, else how far it is, and the next part a moment later (`Ask::F7More`: the window
    /// answers in between). Another tab or an edit ends it.
    pub fn f7_slice(&mut self, g: &Geom) {
        use crate::spell::Step;
        let Some(mut round) = self.f7.take() else { return };
        let tab = self.tab();
        if tab.id != round.tab || tab.doc.version != round.version {
            return;
        }
        let len = tab.doc.len();
        let mut sp = match std::mem::replace(&mut self.speller, Spelling::Unavailable) {
            Spelling::Ready(sp) => sp,
            other => {
                self.speller = other;
                return;
            }
        };
        let until = std::time::Instant::now() + crate::spell::F7_TIME;
        let step = self.with_view(g, |v, cx| round.step(&mut sp, len, until, |p| v.words_at(cx, p)));
        self.speller = Spelling::Ready(sp);
        match step {
            Step::Found(a, b) => {
                let tab = &mut self.tabs[self.active];
                tab.view.block = None;
                tab.view.sel = Sel { anchor: a, caret: b };
                tab.view.want_x = None;
                tab.doc.seal();
                self.reveal_pending = true;
                self.menu_word = Some(a);
                self.asks.push(Ask::SpellMenu);
            }
            Step::Done => self.flash("No words spelled wrong", false),
            Step::More(pct) => {
                self.f7 = Some(round);
                self.flash(format!("Looking for words spelled wrong… {pct}% (Esc stops)"), false);
                self.asks.push(Ask::F7More);
            }
        }
    }

    /// Esc before anything else: F7 going round, Find in all tabs or in files, or the tab shown's part of Replace in all
    /// tabs (whose replace box is open) stops. True if one did.
    pub fn stop_first(&mut self) -> bool {
        if self.f7.take().is_some() {
            self.flash("Stopped looking for words spelled wrong", false);
            return true;
        }
        if self.stop_many() {
            return true;
        }
        if let Some(t) = self.tabs[self.active].task.as_ref().filter(|_| self.replacing.is_some()) {
            t.job.cancel();
            self.flash("Cancelling…", false);
            return true;
        }
        false
    }

    // ---- input methods ----

    /// An input method starts composing (its "preedit"): from now on what it composes shows at the caret, and a
    /// selection goes, as typing over it would take it. Where the text can't be typed in, the reason shows instead.
    pub fn ime_start(&mut self) {
        if !self.editable() {
            return;
        }
        let tab = &mut self.tabs[self.active];
        if tab.view.block.is_none() && !tab.view.sel.is_empty() {
            tab.view.sel = edit::replace_selection(&mut tab.doc, tab.view.sel, b"", EditKind::Other);
            self.after_edit(true);
        }
        self.tabs[self.active].view.set_composing(Some(edit::Composing::default()));
    }

    /// What the input method composes now (what it chooses comes as typed text: `insert_text`).
    pub fn ime_preedit(&mut self, c: edit::Composing) {
        if self.tab().view.composing.is_none() && !c.text.is_empty() {
            self.ime_start();
        }
        let v = &mut self.tabs[self.active].view;
        if v.composing.is_some() {
            v.set_composing(Some(c));
        }
    }

    /// The input method is done composing.
    pub fn ime_end(&mut self) {
        for v in self.tabs.iter_mut().flat_map(Tab::views) {
            v.set_composing(None);
        }
    }

    pub fn insert_text(&mut self, text: &str) {
        if text.is_empty() || !self.editable() {
            return;
        }
        if let Some(b) = self.tab().view.block {
            self.block_edit(b, edit::BlockEdit::Put(vec![text.as_bytes()]));
            return;
        }
        if !self.tab().view.carets.is_empty() {
            let fixed = edit::normalize_eols(text.as_bytes(), self.tab().doc.eol.as_bytes());
            let kind = if fixed.len() > 1 { EditKind::Other } else { EditKind::Typing };
            self.multi_edit(edit::MultiEdit::Put(vec![&fixed[..]]), kind);
            return;
        }
        let overtype = self.overtype;
        let tab = &mut self.tabs[self.active];
        let sel = tab.view.sel;
        let bytes = text.as_bytes();
        let new = if overtype && !text.contains(['\r', '\n']) {
            edit::overtype(&mut tab.doc, sel, bytes)
        } else if bytes.len() == 1 && matches!(bytes[0], b'}' | b']' | b')') {
            edit::close_bracket(&mut tab.doc, sel, bytes[0])
                .unwrap_or_else(|| edit::replace_selection(&mut tab.doc, sel, bytes, EditKind::Typing))
        } else {
            let fixed = edit::normalize_eols(bytes, tab.doc.eol.as_bytes());
            let kind = if fixed.len() > 1 { EditKind::Other } else { EditKind::Typing };
            edit::replace_selection(&mut tab.doc, sel, &fixed, kind)
        };
        tab.view.sel = new;
        // (Settings → Close HTML and XML tags as you type)
        if self.settings.close_tags && (text == ">" || text == "/") && matches!(tab.lang, Lang::Html | Lang::Xml) {
            let (lang, at) = (tab.lang, new.caret);
            let (doc, view) = (&mut tab.doc, &mut tab.view);
            let st = |d: &crate::core::document::Document, p: u64| view.state_at(d, lang, p);
            if let Some(new) = edit::close_tag_typed(doc, at, bytes[0], lang == Lang::Html, st) {
                view.sel = new;
            }
        }
        self.after_edit(true);
    }

    /// An edit at every cursor (multiple cursors: `edit::multi_edit`).
    fn multi_edit(&mut self, what: edit::MultiEdit, kind: EditKind) {
        if !self.editable() {
            return;
        }
        let tab = &mut self.tabs[self.active];
        let mut main = tab.view.sel;
        edit::multi_edit(&mut tab.doc, &mut main, &mut tab.view.carets, what, kind);
        tab.view.sel = main;
        self.after_edit(true);
    }

    /// Keys with multiple cursors: Backspace, Delete, Enter and Tab edit at each; the arrows, Home and End move them
    /// all (`move_carets`: Left and Right the others, the main one then moving as always; they're tidied at the end of
    /// `on_key`); Esc leaves only the main one, as do the keys that don't work with several (Page Up, Ctrl+Home…).
    /// None: the key goes on as usual.
    fn carets_key(&mut self, key: gdk::Key, ctrl: bool, shift: bool) -> Option<bool> {
        use edit::{CaretMove, MultiEdit};
        use gdk::Key;
        let how = match key {
            Key::Left | Key::KP_Left => Some(if ctrl { CaretMove::WordLeft } else { CaretMove::Left }),
            Key::Right | Key::KP_Right => Some(if ctrl { CaretMove::WordRight } else { CaretMove::Right }),
            Key::Up | Key::KP_Up if !ctrl => Some(CaretMove::Up),
            Key::Down | Key::KP_Down if !ctrl => Some(CaretMove::Down),
            Key::Home | Key::KP_Home if !ctrl => Some(CaretMove::Home),
            Key::End | Key::KP_End if !ctrl => Some(CaretMove::End),
            _ => None,
        };
        if let Some(how) = how {
            let ts = self.settings.tab_size;
            let tab = &mut self.tabs[self.active];
            let mut main = tab.view.sel;
            if edit::move_carets(&tab.doc, &mut main, &mut tab.view.carets, how, shift, ts) {
                // (Up, Down, Home and End: the main one by the others' rule, so they all go the same way; tidied as
                // at the end of `on_key`)
                let v = &mut tab.view;
                v.block = None;
                v.set_caret(main.caret, shift);
                v.want_x = None;
                let mut main = v.sel;
                v.carets.tidy(&mut main);
                v.sel = main;
                self.reveal_pending = true;
                self.dirty_view = true;
                return Some(true);
            }
            return None;
        }
        let unit = self.tab().indent.unit();
        let edit = match key {
            Key::BackSpace => Some((MultiEdit::Delete { back: true, word: ctrl }, if ctrl { EditKind::Other } else { EditKind::Backspace })),
            Key::Delete | Key::KP_Delete if !shift => {
                Some((MultiEdit::Delete { back: false, word: ctrl }, if ctrl { EditKind::Other } else { EditKind::DeleteForward }))
            }
            Key::Return | Key::KP_Enter if !ctrl && self.tab().filter.is_none() => Some((MultiEdit::Newline, EditKind::Other)),
            Key::Tab if !ctrl && !shift => Some((MultiEdit::Put(vec![&unit[..]]), EditKind::Typing)),
            _ => None,
        };
        if let Some((what, kind)) = edit {
            self.multi_edit(what, kind);
            return Some(true);
        }
        if key == Key::Escape {
            self.tabs[self.active].view.carets.clear();
            self.dirty_view = true;
            return Some(true);
        }
        // (Ctrl+Up / Down only scroll: the cursors stay, as with the wheel)
        if matches!(key, Key::Page_Up | Key::KP_Page_Up | Key::Page_Down | Key::KP_Page_Down | Key::Home | Key::KP_Home | Key::End | Key::KP_End | Key::Tab | Key::ISO_Left_Tab | Key::Return | Key::KP_Enter) {
            self.tabs[self.active].view.carets.clear();
        }
        None
    }

    /// Edit → Multiple cursors' commands (`edit`); with the setting off, only how to turn it on.
    fn caret_cmd(&mut self, cmd: Cmd) {
        if !self.settings.multi_cursor {
            self.flash("Multiple cursors are off: Edit → Multiple cursors → Use multiple cursors turns them on.", false);
            return;
        }
        let ts = self.settings.tab_size;
        let tab = &mut self.tabs[self.active];
        tab.view.block = None;
        tab.doc.seal();
        let (doc, view) = (&tab.doc, &mut tab.view);
        let mut main = view.sel;
        let c = &mut view.carets;
        let r: Result<Option<String>, &str> = match cmd {
            Cmd::AddCaretAbove => edit::add_caret_line(doc, &mut main, c, false, ts).map(|_| None),
            Cmd::AddCaretBelow => edit::add_caret_line(doc, &mut main, c, true, ts).map(|_| None),
            Cmd::AddNextMatch => edit::add_next_match(doc, &mut main, c, false).map(|_| None),
            Cmd::SkipMatch => edit::add_next_match(doc, &mut main, c, true).map(|_| None),
            Cmd::AllMatches => edit::all_matches(doc, &mut main, c).map(|n| Some(format!("{} cursors", edit::group(n as u64)))),
            Cmd::LineStartCarets => edit::carets_on_lines(doc, &mut main, c, false).map(|_| None),
            Cmd::LineEndCarets => edit::carets_on_lines(doc, &mut main, c, true).map(|_| None),
            _ => {
                edit::remove_last_caret(&mut main, c);
                Ok(None)
            }
        };
        view.sel = main;
        view.want_x = None;
        match r {
            Ok(Some(msg)) => self.flash(msg, false),
            Ok(None) => {}
            Err(e) => self.flash(e, true),
        }
        self.reveal_pending = true;
        self.dirty_view = true;
    }

    /// Ctrl+click with multiple cursors on: a cursor added at `pos`, or the one there taken away.
    pub fn toggle_caret(&mut self, pos: u64) {
        let tab = &mut self.tabs[self.active];
        let mut main = tab.view.sel;
        let before = tab.view.carets.count();
        let r = edit::toggle_caret(&tab.doc, &mut main, &mut tab.view.carets, pos);
        tab.view.sel = main;
        tab.view.want_x = None;
        // (a cursor added: dragging from it selects, the others kept; issue #30)
        if tab.view.carets.count() > before {
            tab.view.drag = Some(super::view::Drag::Chars);
        }
        tab.doc.seal();
        if let Err(e) = r {
            self.flash(e, true);
        }
        self.dirty_view = true;
    }

    /// Ctrl+double-click (`line`: triple) with multiple cursors on: `edit::add_caret_word`.
    pub fn add_caret_word(&mut self, pos: u64, line: bool) {
        let tab = &mut self.tabs[self.active];
        let mut main = tab.view.sel;
        let r = edit::add_caret_word(&tab.doc, &mut main, &mut tab.view.carets, pos, line);
        tab.view.sel = main;
        tab.view.want_x = None;
        tab.doc.seal();
        if let Err(e) = r {
            self.flash(e, true);
        }
        self.dirty_view = true;
    }

    /// `edit::block_edit` on the tab shown, the column selection after it kept.
    pub fn block_edit(&mut self, b: edit::Block, what: edit::BlockEdit) {
        if !self.editable() {
            return;
        }
        let ts = self.settings.tab_size;
        let tab = &mut self.tabs[self.active];
        let after = edit::block_edit(&mut tab.doc, &b, ts, what);
        tab.view.sel = Sel::at(edit::pos_at_col(&tab.doc, after.caret.0, after.caret.1, ts));
        self.after_edit(true);
        self.tabs[self.active].view.block = Some(after);
    }

    pub fn paste_text(&mut self, text: &str) {
        // (nothing to paste: what's selected stays)
        if text.is_empty() || !self.editable() {
            return;
        }
        let line = self.copied_line.as_deref() == Some(text);
        self.put_text(text.as_bytes(), line);
    }

    /// Text put in the tab shown as a paste: `line`, a whole line copied with nothing selected (above the caret's).
    /// The views' places and the bookmarks are kept as `exec` keeps them (a paste over everything selected).
    fn put_text(&mut self, text: &[u8], line: bool) {
        let (id, kept) = {
            let t = &mut self.tabs[self.active];
            (t.id, t.keep_places())
        };
        self.put_text_now(text, line);
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.sync_view();
            t.put_places_back(&kept, false, true);
        }
    }

    fn put_text_now(&mut self, text: &[u8], line: bool) {
        if !self.tab().view.carets.is_empty() {
            // (a line each when it has as many as there are cursors, else all of it at each)
            let fixed = edit::normalize_eols(text, self.tab().doc.eol.as_bytes());
            let n = self.tab().view.carets.count();
            self.tabs[self.active].doc.seal();
            self.multi_edit(edit::MultiEdit::Put(edit::paste_parts(&fixed, n)), EditKind::Other);
            self.tabs[self.active].doc.seal();
            return;
        }
        if let Some(b) = self.tab().view.block {
            // into every line: a line of the text each when it has as many as the selection, else all of it
            let fixed = edit::normalize_eols(text, b"\n");
            let fixed = fixed.strip_suffix(b"\n").unwrap_or(&fixed);
            let lines: Vec<&[u8]> = fixed.split(|&c| c == b'\n').collect();
            let (first, last) = b.lines();
            let parts = if lines.len() as u64 == last - first + 1 { lines } else { vec![fixed] };
            self.block_edit(b, edit::BlockEdit::Put(parts));
            return;
        }
        let tab = &mut self.tabs[self.active];
        let mut fixed = edit::normalize_eols(text, tab.doc.eol.as_bytes());
        // (pasted into an empty new tab: colored like what it looks like, JSON, XML, a script..., as on Windows)
        let guess = tab.doc.is_empty() && tab.doc.path.is_none() && tab.lang == Lang::Plain && !tab.lang_picked;
        if line && tab.view.sel.is_empty() {
            // a whole line (copied with nothing selected) goes above the caret's line, the caret staying where it is
            // (the text's last line had no line break of its own: one added)
            if !fixed.ends_with(b"\n") {
                fixed.extend_from_slice(tab.doc.eol.as_bytes());
            }
            let sel = tab.view.sel;
            let at = tab.doc.line_start_of(sel.caret);
            let new = Sel::at(sel.caret + fixed.len() as u64);
            tab.doc.seal();
            tab.doc.begin(EditKind::Other, sel);
            tab.doc.insert(at, &fixed);
            tab.doc.end(new);
            tab.doc.seal();
            tab.view.sel = new;
            self.after_edit(true);
            return;
        }
        let new = edit::replace_selection(&mut tab.doc, tab.view.sel, &fixed, EditKind::Other);
        tab.doc.seal();
        tab.view.sel = new;
        if guess {
            tab.lang = detect(None, &tab.doc);
            if let Some(i) = edit::detect_indent(&fixed).filter(|_| !tab.indent_picked) {
                tab.indent = i;
            }
        }
        self.after_edit(true);
    }

    /// Format, Minify done: the caret back in the value it was in (`format_path`), once the structure has the path's
    /// containers (a big text's are read in the background first: `poll_tab` asks again when a read is done). Not if
    /// the text changed or the caret moved meanwhile. Returns whether it's still waiting.
    fn format_path_back(&mut self, i: usize) -> bool {
        let notify = self.notify.clone();
        let tab = &mut self.tabs[i];
        let (Some(path), Some((version, caret))) = (tab.format_path.clone(), tab.format_at) else { return false };
        if tab.doc.version != version || tab.view.sel != Sel::at(caret) {
            (tab.format_path, tab.format_at) = (None, None);
            return false;
        }
        tab.structure.set_lang(tab.lang);
        let a = match tab.structure.find_path(&mut tab.doc, &path, &notify) {
            crate::structure::PathFound::At(a, _, _) => a.min(tab.doc.len()),
            crate::structure::PathFound::Reading => return true,
            crate::structure::PathFound::NotFound(_) => {
                (tab.format_path, tab.format_at) = (None, None);
                return false;
            }
        };
        (tab.format_path, tab.format_at) = (None, None);
        tab.view.sel = Sel::at(a);
        // (Redo after an Undo puts it there too)
        tab.doc.set_last_after(Sel::at(a));
        if self.active == i {
            (self.reveal_pending, self.reveal_center) = (true, true);
        }
        self.dirty_view = true;
        false
    }

    fn selected_text(&self) -> Option<String> {
        let tab = self.tab();
        let sel = tab.view.sel;
        if sel.is_empty() {
            // the whole line, with its line break
            let a = tab.doc.line_start_of(sel.caret);
            let b = tab.doc.next_newline(a).map_or(tab.doc.len(), |p| p + 1);
            if b - a > edit::COPY_MAX {
                return None;
            }
            return Some(String::from_utf8_lossy(&tab.doc.read(a, b)).into_owned());
        }
        if sel.end() - sel.start() > 256 << 20 {
            return None;
        }
        Some(String::from_utf8_lossy(&tab.doc.read(sel.start(), sel.end())).into_owned())
    }

    /// The word wrap and zoom of the view with the keyboard (`other`: of View → Split's other view): a split's view's
    /// own (issue #32), else the settings'.
    pub fn look(&self, other: bool) -> crate::split::Look {
        self.split.map_or_else(|| crate::split::Look::of(&self.settings), |s| s.look(other))
    }

    /// View → Word wrap, or a zoom step, in the view with the keyboard (`other`: the other view's, the wheel with Ctrl
    /// over it). A split's view changes alone (the session keeps it); one view alone changes the settings, as always.
    /// The styles follow at the next refresh (`styles_follow`).
    pub fn set_look(&mut self, other: bool, f: impl FnOnce(&mut crate::split::Look)) {
        match self.split.as_mut() {
            Some(s) => {
                f(s.look_mut(other));
                self.session_dirty = true;
            }
            None => {
                let mut l = crate::split::Look::of(&self.settings);
                f(&mut l);
                (self.settings.wrap, self.settings.zoom) = (l.wrap, l.zoom);
            }
        }
        self.dirty_view = true;
    }

    /// Zoom in, Zoom out, Reset zoom: in the view with the keyboard (`other`: the other view, the wheel with Ctrl over
    /// it); in a split, that view's alone (issue #32).
    pub fn zoom_step(&mut self, cmd: Cmd, other: bool) {
        let z = self.look(other).zoom;
        let z = match cmd {
            Cmd::ZoomIn => ZOOM_STEPS.iter().copied().find(|&s| s > z + 0.001).unwrap_or(5.0),
            Cmd::ZoomOut => ZOOM_STEPS.iter().rev().copied().find(|&s| s < z - 0.001).unwrap_or(0.5),
            _ => 1.0,
        };
        self.set_look(other, |l| l.zoom = z);
        self.flash(format!("Zoom {}%", (z * 100.0).round()), false);
    }

    /// Runs `f` with the active tab's view and what it needs to lay the text out (`g`: the text area).
    pub fn with_view<R>(&mut self, g: &Geom, f: impl FnOnce(&mut View, &Ctx) -> R) -> R {
        let App { tabs, active, style, theme, .. } = self;
        let tab = &mut tabs[*active];
        let cx = Ctx {
            doc: &tab.doc,
            lang: tab.lang,
            style,
            theme,
            pango: &g.pango,
            width: g.width,
            height: g.height,
        };
        f(&mut tab.view, &cx)
    }

    /// The editing and moving keys (the rest are menu shortcuts); `g` is the text area. Returns whether it was one
    /// of them.
    pub fn on_key(&mut self, g: &Geom, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        use gdk::Key;
        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        let alt = mods.contains(gdk::ModifierType::ALT_MASK);
        self.caret_on = true;
        let moving = |app: &mut App, f: &mut dyn FnMut(&mut View, &Ctx)| {
            app.with_view(g, |v, c| {
                v.block = None;
                f(v, c)
            });
            app.reveal_pending = true;
            app.dirty_view = true;
        };
        let ts = self.settings.tab_size;
        let arrows = matches!(key, Key::Up | Key::KP_Up | Key::Down | Key::KP_Down | Key::Left | Key::KP_Left | Key::Right | Key::KP_Right);
        if alt && shift && !ctrl && arrows {
            // a column selection made or grown
            let tab = &mut self.tabs[self.active];
            tab.view.carets.clear();
            let caret = tab.view.sel.caret;
            let doc = &tab.doc;
            let mut b = match tab.view.block {
                Some(b) => b,
                None => match edit::block_at(doc, caret, ts) {
                    Ok(b) => b,
                    Err(e) => {
                        self.flash(e, true);
                        return true;
                    }
                },
            };
            let last = doc.line_of(doc.len()).unwrap_or(0);
            let (line, col) = b.caret;
            b.caret = match key {
                Key::Up | Key::KP_Up => (line.saturating_sub(1), col),
                Key::Down | Key::KP_Down => ((line + 1).min(last), col),
                Key::Left | Key::KP_Left => (line, col.saturating_sub(1)),
                _ => (line, (col + 1).min(edit::BLOCK_COLS_MAX)),
            };
            if b.caret.0.abs_diff(b.anchor.0) < edit::BLOCK_LINES_MAX {
                tab.view.sel = Sel::at(edit::pos_at_col(doc, b.caret.0, b.caret.1, ts));
                tab.view.block = Some(b);
            }
            self.reveal_pending = true;
            self.dirty_view = true;
            return true;
        }
        if !self.tab().view.carets.is_empty() && !alt {
            if let Some(used) = self.carets_key(key, ctrl, shift) {
                return used;
            }
        }
        if let Some(b) = self.tab().view.block {
            match key {
                Key::BackSpace | Key::Delete | Key::KP_Delete if !ctrl && !(shift && key != Key::BackSpace) => {
                    self.block_edit(b, edit::BlockEdit::Delete { back: key == Key::BackSpace });
                    return true;
                }
                Key::Escape if !self.find.open => {
                    self.tabs[self.active].view.block = None;
                    self.dirty_view = true;
                    return true;
                }
                _ => {}
            }
        }
        match key {
            Key::Left | Key::KP_Left if !alt => {
                moving(self, &mut |v, c| {
                    let pos = if !shift && !v.sel.is_empty() {
                        v.sel.start()
                    } else if ctrl {
                        c.doc.word_left(v.sel.caret)
                    } else {
                        edit::prev_cluster(c.doc, v.sel.caret)
                    };
                    v.set_caret(pos, shift);
                    v.want_x = None;
                });
            }
            Key::Right | Key::KP_Right if !alt => {
                moving(self, &mut |v, c| {
                    let pos = if !shift && !v.sel.is_empty() {
                        v.sel.end()
                    } else if ctrl {
                        c.doc.word_right(v.sel.caret)
                    } else {
                        edit::next_cluster(c.doc, v.sel.caret)
                    };
                    v.set_caret(pos, shift);
                    v.want_x = None;
                });
            }
            // (Ctrl+Up / Down scroll the text by a row and leave the caret where it is, off screen too, as on
            // Windows: a move would bring it back into view and undo the scroll)
            Key::Up | Key::KP_Up | Key::Down | Key::KP_Down if ctrl => {
                let n = if matches!(key, Key::Up | Key::KP_Up) { -1 } else { 1 };
                self.with_view(g, |v, c| v.scroll_rows(c, n));
                self.dirty_view = true;
            }
            Key::Up | Key::KP_Up => moving(self, &mut |v, c| v.move_rows(c, -1, shift)),
            Key::Down | Key::KP_Down => moving(self, &mut |v, c| v.move_rows(c, 1, shift)),
            // (Ctrl+PgUp / PgDn switch tabs: the menu's shortcuts)
            Key::Page_Up | Key::KP_Page_Up if !ctrl => moving(self, &mut |v, c| v.page(c, false, shift)),
            Key::Page_Down | Key::KP_Page_Down if !ctrl => moving(self, &mut |v, c| v.page(c, true, shift)),
            Key::Home | Key::KP_Home if ctrl => moving(self, &mut |v, _| {
                v.set_caret(0, shift);
                v.want_x = None;
            }),
            Key::End | Key::KP_End if ctrl => moving(self, &mut |v, c| {
                v.set_caret(c.doc.len(), shift);
                v.want_x = None;
            }),
            Key::Home | Key::KP_Home => moving(self, &mut |v, c| {
                v.home(c, shift);
                v.want_x = None;
            }),
            Key::End | Key::KP_End => moving(self, &mut |v, c| {
                v.end(c, shift);
                v.want_x = None;
            }),
            Key::BackSpace => {
                if self.editable() {
                    let tab = &mut self.tabs[self.active];
                    tab.view.sel = edit::backspace(&mut tab.doc, tab.view.sel, ctrl);
                    self.after_edit(true);
                }
            }
            Key::Delete | Key::KP_Delete if shift && !ctrl => self.exec(Cmd::Cut),
            Key::Delete | Key::KP_Delete => {
                if self.editable() {
                    let tab = &mut self.tabs[self.active];
                    tab.view.sel = edit::delete_forward(&mut tab.doc, tab.view.sel, ctrl);
                    self.after_edit(true);
                }
            }
            Key::Return | Key::KP_Enter if !ctrl && !alt && (self.tab().filter.is_some() || self.tab().results.is_some()) => self.go_to_source(),
            Key::Return | Key::KP_Enter if !ctrl && !alt => {
                if self.editable() {
                    let unit = self.tabs[self.active].indent.unit();
                    let tab = &mut self.tabs[self.active];
                    tab.view.sel = edit::newline(&mut tab.doc, tab.view.sel, &unit);
                    self.after_edit(true);
                }
            }
            Key::Tab | Key::ISO_Left_Tab if !ctrl && !alt => {
                if self.editable() {
                    let (ind, ts) = (self.tabs[self.active].indent, self.settings.tab_size);
                    let tab = &mut self.tabs[self.active];
                    let sel = tab.view.sel;
                    let multi = !sel.is_empty() && tab.doc.line_start_of(sel.start()) != tab.doc.line_start_of(sel.end());
                    let outdent = shift || key == Key::ISO_Left_Tab;
                    if multi || outdent {
                        // (the lines' places kept, as for the other edits that rewrite many lines: `exec`)
                        let kept = tab.keep_places();
                        match edit::indent_lines(&mut tab.doc, sel, ind, ts, outdent) {
                            Ok(s) => {
                                tab.view.sel = s;
                                tab.sync_view();
                                tab.put_places_back(&kept, false, true);
                            }
                            Err(e) => {
                                self.flash(e, true);
                                return true;
                            }
                        }
                    } else {
                        let text = edit::tab_text(&tab.doc, sel.start(), ind, ts);
                        // (a step of its own to undo, not one with what's typed before and after it)
                        tab.doc.seal();
                        tab.view.sel = edit::replace_selection(&mut tab.doc, sel, &text, EditKind::Other);
                    }
                    self.after_edit(true);
                }
            }
            Key::Insert | Key::KP_Insert if !ctrl && !shift && !alt => self.exec(Cmd::ToggleOvertype),
            // (as on Windows: Ctrl+Insert copies, Shift+Insert pastes)
            Key::Insert | Key::KP_Insert if ctrl && !shift && !alt => self.exec(Cmd::Copy),
            Key::Insert | Key::KP_Insert if shift && !ctrl && !alt => self.exec(Cmd::Paste),
            Key::Escape => {
                // (F7, Find in all tabs or in files, or Replace in all tabs stops first: the find bar is usually open)
                if self.stop_first() {
                } else if self.find.open {
                    self.exec(Cmd::CloseFind);
                } else if let Some(t) = self.tabs[self.active].task.as_ref() {
                    t.job.cancel();
                    self.flash("Cancelling…", false);
                } else if !self.tabs[self.active].view.sel.is_empty() {
                    let c = self.tabs[self.active].view.sel.caret;
                    self.tabs[self.active].view.sel = Sel::at(c);
                    self.dirty_view = true;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
        // (cursors that met as they moved become one)
        let view = &mut self.tabs[self.active].view;
        if !view.carets.is_empty() {
            let mut main = view.sel;
            view.carets.tidy(&mut main);
            view.sel = main;
        }
        true
    }

    // ---- commands ----

    /// Runs `cmd`. An edit that may replace a range holding the views' places or the bookmarks (Undo and Redo, case,
    /// comments, the line tools, Join, Convert) puts them back where they were after it (`edit::Places`): the other
    /// view of the tab doesn't jump to the top, nor do bookmarks pile up on line 1. (Paste comes later, when GTK has
    /// the clipboard's text: `put_text` does the same; Tab on many lines: the key's own code.)
    pub fn exec(&mut self, cmd: Cmd) {
        let wraps = matches!(
            cmd,
            Cmd::Undo | Cmd::Redo | Cmd::Case(_) | Cmd::ToggleComment | Cmd::Lines(_) | Cmd::JoinLines | Cmd::Convert(_)
        );
        let kept = (wraps && self.active < self.tabs.len()).then(|| {
            let t = &mut self.tabs[self.active];
            (t.id, t.keep_places())
        });
        self.exec_now(cmd);
        if let Some((id, kept)) = kept {
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                t.put_places_back(&kept, false, true);
            }
        }
    }

    fn exec_now(&mut self, cmd: Cmd) {
        self.caret_on = true;
        self.dirty_view = true;
        // (multiple cursors: what works with several keeps them; anything else leaves the main one)
        let keeps = matches!(
            cmd,
            Cmd::Copy
                | Cmd::Cut
                | Cmd::Paste
                | Cmd::MultiCursor
                | Cmd::AddCaretAbove
                | Cmd::AddCaretBelow
                | Cmd::AddNextMatch
                | Cmd::SkipMatch
                | Cmd::AllMatches
                | Cmd::LineStartCarets
                | Cmd::LineEndCarets
                | Cmd::RemoveLastCaret
                | Cmd::Find
                | Cmd::Replace
                | Cmd::ZoomIn
                | Cmd::ZoomOut
                | Cmd::ZoomReset
                | Cmd::Wrap
                | Cmd::LineNumbers
                | Cmd::ToggleWhitespace
                | Cmd::CharInfo
        );
        if !keeps {
            self.tabs[self.active].view.carets.clear();
        }
        match cmd {
            Cmd::Copy if !self.tab().view.carets.is_empty() => {
                let tab = self.tab();
                match edit::multi_text(&tab.doc, tab.view.sel, &tab.view.carets) {
                    Some(t) => {
                        self.copied_line = None;
                        self.copy_out = Some(String::from_utf8_lossy(&t).into_owned());
                    }
                    None => self.flash("Nothing is selected at the cursors (or it's more than 16 MB).", true),
                }
            }
            Cmd::Cut if !self.tab().view.carets.is_empty() => {
                if !self.editable() {
                    return;
                }
                self.copy_out = None;
                self.exec(Cmd::Copy);
                if self.copy_out.is_some() {
                    self.multi_edit(edit::MultiEdit::Put(vec![b""]), EditKind::Other);
                }
            }
            Cmd::MultiCursor => {
                self.settings.multi_cursor = !self.settings.multi_cursor;
                // (its keys are set only while it's on: `set_accels`)
                self.shortcuts_changed = true;
                if !self.settings.multi_cursor {
                    for v in self.tabs.iter_mut().flat_map(Tab::views) {
                        v.carets.clear();
                    }
                }
                self.flash(
                    if self.settings.multi_cursor {
                        "Multiple cursors on: Ctrl+click adds or takes away one (Edit → Multiple cursors has the rest)"
                    } else {
                        "Multiple cursors off"
                    },
                    false,
                );
                self.settings.save();
            }
            Cmd::AddCaretAbove
            | Cmd::AddCaretBelow
            | Cmd::AddNextMatch
            | Cmd::SkipMatch
            | Cmd::AllMatches
            | Cmd::LineStartCarets
            | Cmd::LineEndCarets
            | Cmd::RemoveLastCaret => self.caret_cmd(cmd),
            Cmd::OpenSelection => self.open_selection(None),
            // (the bar, to type the search; Enter runs it: discussion #19)
            Cmd::FindInTabs => self.find_mode(edit::OnEnter::InTabs),
            Cmd::ReplaceInTabs => self.replace_in_tabs(),
            Cmd::FindInFiles => self.find_mode(edit::OnEnter::InFiles),
            Cmd::GoBack => self.go_nav(true),
            Cmd::GoForward => self.go_nav(false),
            Cmd::ReopenWhereLeft => {
                // (off: what was kept goes too)
                self.settings.reopen_where_left = !self.settings.reopen_where_left;
                if !self.settings.reopen_where_left {
                    self.settings.places.clear();
                }
                self.settings.save();
            }
            Cmd::OpenAt(p) => self.open_selection(Some(p)),
            Cmd::NewTab => {
                self.new_untitled();
            }
            Cmd::Open => self.asks.push(Ask::Open),
            Cmd::Save => self.exec_save(self.active, false),
            Cmd::SaveAs => {
                let tab = self.tab().id;
                self.asks.push(Ask::SaveAs { tab, close_after: false });
            }
            Cmd::SaveAll => {
                for i in 0..self.tabs.len() {
                    if self.tabs[i].doc.is_dirty() {
                        self.exec_save(i, false);
                    }
                }
            }
            // (Ctrl+W with the split: the view with the keyboard closes, not its tab; Gavin's ask in discussion #27)
            Cmd::CloseTab => {
                self.split_follow();
                if self.ctrl_w_closes_view() { self.close_view() } else { self.close_tab_by_user(self.active) }
            }
            Cmd::CloseThisTab => self.close_tab_by_user(self.active),
            Cmd::Split(dir) => self.split_view(dir),
            Cmd::OtherView if self.split.is_none() => {
                self.flash(crate::split::ONE_VIEW, false)
            }
            Cmd::OtherView => self.focus_other_view(),
            Cmd::TwoPanes => self.two_panes(),
            Cmd::Panes(dir) => self.panes_way(dir),
            Cmd::SwapPanes => self.swap_panes(),
            Cmd::CloseView => self.close_view(),
            Cmd::CloseOtherView => self.close_other_view(),
            Cmd::GrowView(bigger) => self.grow_view(bigger),
            Cmd::ReopenClosed => {
                if let Some(c) = self.closed.pop() {
                    let before: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
                    self.open_paths(std::slice::from_ref(&c.path));
                    // A new tab (not one with that file open already): the language and indentation the user picked
                    // for it, which its file, read later, doesn't guess again.
                    let tab = &mut self.tabs[self.active];
                    if !before.contains(&tab.id) {
                        if let Some(lang) = c.lang {
                            tab.lang = lang;
                            tab.lang_picked = true;
                        }
                        if let Some(ind) = c.indent {
                            tab.indent = ind;
                            tab.indent_picked = true;
                        }
                    }
                }
            }
            Cmd::Quit => self.asks.push(Ask::Quit),
            Cmd::Undo | Cmd::Redo => {
                if !self.editable() {
                    return;
                }
                let tab = &mut self.tabs[self.active];
                let r = if cmd == Cmd::Undo { tab.doc.undo() } else { tab.doc.redo() };
                match r {
                    Some(mut sel) => {
                        edit::carets_after_undo(&tab.doc, &mut sel, &mut tab.view.carets, cmd == Cmd::Undo);
                        tab.view.sel = sel;
                        self.after_edit(true);
                        self.reveal_center = true;
                    }
                    None => self.flash(if cmd == Cmd::Undo { "Nothing to undo" } else { "Nothing to redo" }, false),
                }
            }
            Cmd::Copy if self.tab().view.block.is_some() => {
                let tab = self.tab();
                match edit::block_text(&tab.doc, &tab.view.block.unwrap(), self.settings.tab_size, tab.doc.eol.as_bytes()) {
                    Ok(text) => {
                        self.copied_line = None;
                        self.copy_out = Some(String::from_utf8_lossy(&text).into_owned());
                    }
                    Err(e) => self.flash(e, true),
                }
            }
            Cmd::Cut if self.tab().view.block.is_some() => {
                self.copy_out = None;
                self.exec(Cmd::Copy);
                // (what wasn't copied isn't cut)
                if self.copy_out.is_none() {
                    return;
                }
                let b = self.tab().view.block.unwrap();
                if b.cols().0 < b.cols().1 {
                    self.block_edit(b, edit::BlockEdit::Delete { back: false });
                }
            }
            Cmd::Copy => match self.selected_text() {
                // (an empty last line: nothing to copy, what's on the clipboard stays)
                Some(t) if t.is_empty() => {}
                Some(t) => {
                    self.copied_line = self.tab().view.sel.is_empty().then(|| t.clone());
                    self.copy_out = Some(t);
                }
                None => self.flash("That's too much text to copy.", true),
            },
            Cmd::Cut => {
                if !self.editable() {
                    return;
                }
                let Some(t) = self.selected_text() else {
                    self.flash("That's too much text to cut.", true);
                    return;
                };
                // (as Copy)
                if t.is_empty() {
                    return;
                }
                self.copied_line = self.tab().view.sel.is_empty().then(|| t.clone());
                self.copy_out = Some(t);
                let tab = &mut self.tabs[self.active];
                let sel = tab.view.sel;
                let (a, b) = if sel.is_empty() {
                    let a = tab.doc.line_start_of(sel.caret);
                    (a, tab.doc.next_newline(a).map_or(tab.doc.len(), |p| p + 1))
                } else {
                    (sel.start(), sel.end())
                };
                // (Undo puts the caret back where it was in the line, not the line selected)
                tab.doc.begin(EditKind::Other, sel);
                tab.doc.delete(a, b);
                tab.doc.end(Sel::at(a));
                tab.view.sel = Sel::at(a);
                self.after_edit(true);
            }
            Cmd::Paste => self.paste_wanted = true,
            Cmd::SelectAll => {
                let tab = &mut self.tabs[self.active];
                tab.view.block = None;
                tab.view.sel = Sel::new(0, tab.doc.len());
            }
            // (Find and Replace with the bar open, as the other searches: the keyboard back in its box, its search as it
            // is, not the match it selected (a regex's, or another case's), discussion #19)
            Cmd::Find | Cmd::Replace if self.find.open => {
                self.find.replace = cmd == Cmd::Replace;
                self.find_mode(edit::OnEnter::Next);
            }
            Cmd::Find | Cmd::Replace => {
                // (Enter finds the next match again)
                self.set_on_enter(edit::OnEnter::Next);
                self.find.open = true;
                self.find.replace = cmd == Cmd::Replace;
                let sel = self.tab().view.sel;
                self.find.sel_before = (!sel.is_empty()).then(|| (sel.start(), sel.end()));
                // the selection (one line of it) is what to find
                let tab = self.tab();
                if !sel.is_empty() && sel.end() - sel.start() < 512 {
                    let t = tab.doc.read(sel.start(), sel.end());
                    if !t.contains(&b'\n') {
                        self.find.query.text = String::from_utf8_lossy(&t).into_owned();
                        self.query_changed();
                    }
                }
            }
            Cmd::CloseFind => {
                self.find.open = false;
                self.find.found = None;
                self.find.history_at = None;
                edit::remember(&mut self.settings.find_history, &self.find.query.text.clone());
                self.tabs[self.active].view.scope = None;
            }
            // (and Enter in the find box does the same from now on)
            Cmd::FindNext | Cmd::FindPrev => {
                self.set_on_enter(if cmd == Cmd::FindNext { edit::OnEnter::Next } else { edit::OnEnter::Prev });
                self.find_go(cmd == Cmd::FindNext);
            }
            Cmd::FindStep(fwd) => self.find_go(fwd),
            Cmd::EnterMode(m) => self.set_on_enter(m),
            Cmd::SelectWord => self.select_word(),
            Cmd::SelectLines(down) => self.select_lines(down),
            Cmd::InsertFileName => {
                match self.tab().doc.path.as_deref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()) {
                    Some(name) => self.insert_text(&name),
                    None => self.flash("This tab has no file yet: save it first.", false),
                }
            }
            Cmd::Highlight(on) => self.set_highlight(on),
            Cmd::SearchAgain => self.search_again(),
            Cmd::ReplaceOne => self.replace_one(),
            Cmd::ReplaceAll => self.start_task(TaskKind::ReplaceAll),
            Cmd::GotoLine => self.asks.push(Ask::GotoLine),
            Cmd::Print => self.print(false),
            Cmd::PrintPreview => self.print(true),
            Cmd::PageSetup => self.asks.push(Ask::PageSetup),
            Cmd::ToggleComment => {
                let tab = self.tab();
                let Some(style) = edit::comment_style(&tab.doc, tab.lang, tab.view.sel.start()) else {
                    self.flash(format!("{} has no comments", self.tab().lang.label()), true);
                    return;
                };
                if !self.editable() {
                    return;
                }
                let tab = &mut self.tabs[self.active];
                match edit::toggle_comment(&mut tab.doc, tab.view.sel, style) {
                    Ok(s) => {
                        tab.view.sel = s;
                        self.after_edit(true);
                    }
                    Err(e) => self.flash(e, true),
                }
            }
            Cmd::DuplicateLine | Cmd::MoveLineUp | Cmd::MoveLineDown => {
                if !self.editable() {
                    return;
                }
                let tab = &mut self.tabs[self.active];
                let r = match cmd {
                    Cmd::DuplicateLine => edit::duplicate(&mut tab.doc, tab.view.sel),
                    _ => edit::move_lines(&mut tab.doc, tab.view.sel, cmd == Cmd::MoveLineDown),
                };
                match r {
                    Ok(s) => {
                        tab.view.sel = s;
                        self.after_edit(true);
                    }
                    Err(e) => self.flash(e, true),
                }
            }
            Cmd::DeleteLine => {
                if !self.editable() {
                    return;
                }
                let tab = &mut self.tabs[self.active];
                if let Some(s) = edit::delete_lines(&mut tab.doc, tab.view.sel) {
                    tab.view.sel = s;
                    self.after_edit(true);
                }
            }
            Cmd::JoinLines => {
                if !self.editable() {
                    return;
                }
                let tab = &mut self.tabs[self.active];
                match edit::join_lines(&mut tab.doc, tab.view.sel) {
                    Ok((s, breaks)) => {
                        tab.view.sel = s;
                        self.after_edit(true);
                        // (said only for more than two: two lines joined show for themselves; "Nothing to join" from
                        // before goes)
                        self.flash = None;
                        if breaks > 1 {
                            self.flash(format!("Joined {}", edit::plural(breaks + 1, "line", "lines")), false);
                        }
                    }
                    Err(e) => self.flash(e, true),
                }
            }
            Cmd::Lines(op) => self.lines_op(op),
            Cmd::Case(op) => self.case_op(op),
            Cmd::JsonFormat => self.start_task(TaskKind::Json(json::Mode::Pretty)),
            Cmd::JsonMinify => self.start_task(TaskKind::Json(json::Mode::Minify)),
            Cmd::JsonCheck => self.start_task(TaskKind::Json(json::Mode::Validate)),
            Cmd::CharInfo => {
                let tab = self.tab();
                match edit::char_info(&tab.doc, tab.view.sel.caret, tab.doc.encoding) {
                    Some(s) => self.flash(s, false),
                    None => self.flash("The caret is at the end of the text: no character there.", false),
                }
            }
            Cmd::CsvCheck => match edit::csv_dialect(self.tab().lang, &self.tab().doc) {
                Some(d) => self.start_task(TaskKind::CsvCheck(d)),
                None => self.flash("Check works for JSON, XML, CSV and TSV files (the language is in the status bar).", true),
            },
            Cmd::CsvSort(desc) => {
                let tab = self.tab();
                let Some(d) = edit::csv_dialect(tab.lang, &tab.doc) else {
                    self.flash("Sort by this column works in CSV and TSV files (the language is in the status bar).", true);
                    return;
                };
                if !tab.doc.is_ready() {
                    self.flash("Still reading the file's lines — try again in a moment.", true);
                    return;
                }
                let Some((col, _)) = edit::csv_field(&tab.doc, d, tab.view.sel.caret) else {
                    self.flash("Put the caret in the column to sort by (nearer its line's start).", true);
                    return;
                };
                let (_, header) = edit::csv_header(&tab.doc, d);
                self.start_task(TaskKind::SortColumn { col, desc, d, header });
            }
            Cmd::XmlFormat => self.start_task(TaskKind::Xml(json::Mode::Pretty)),
            Cmd::XmlMinify => self.start_task(TaskKind::Xml(json::Mode::Minify)),
            Cmd::Format => match self.tab().lang {
                Lang::Json => self.start_task(TaskKind::Json(json::Mode::Pretty)),
                Lang::Xml => self.start_task(TaskKind::Xml(json::Mode::Pretty)),
                _ => self.flash("Formatting works for JSON and XML files (the language is in the status bar).", true),
            },
            Cmd::XmlCheck => self.start_task(TaskKind::Xml(json::Mode::Validate)),
            Cmd::Wrap => {
                // (in a split, the view with the keyboard's alone: issue #32)
                let wrap = !self.look(false).wrap;
                if self.split.is_some() {
                    let v = &mut self.tabs[self.active].view;
                    v.scroll_x = 0.0;
                    v.top_row = 0;
                } else {
                    for v in self.tabs.iter_mut().flat_map(Tab::views) {
                        v.scroll_x = 0.0;
                        v.top_row = 0;
                    }
                }
                self.set_look(false, |l| l.wrap = wrap);
            }
            Cmd::LineNumbers => {
                self.settings.line_numbers = !self.settings.line_numbers;
                self.style.line_numbers = self.settings.line_numbers;
                if let Some(s) = self.style2.as_mut() {
                    s.line_numbers = self.settings.line_numbers;
                }
            }
            Cmd::SpellCheck => {
                self.settings.spell_check = !self.settings.spell_check;
                self.settings.save();
            }
            Cmd::CloseWithLastTab => {
                self.settings.close_with_last_tab = !self.settings.close_with_last_tab;
                self.settings.save();
            }
            Cmd::CloseTags => {
                self.settings.close_tags = !self.settings.close_tags;
                self.settings.save();
            }
            Cmd::DragText => {
                self.settings.drag_text = !self.settings.drag_text;
                self.settings.save();
            }
            Cmd::ResultsOtherPane => {
                self.settings.results_other_pane = !self.settings.results_other_pane;
                self.settings.save();
            }
            Cmd::FindCloseOnLeave => {
                self.settings.find_close_on_leave = !self.settings.find_close_on_leave;
                self.settings.save();
            }
            Cmd::FindPerTab => {
                self.settings.find_per_tab = !self.settings.find_per_tab;
                // (from now: the tabs' kept states were from the last time it was on)
                for t in &mut self.tabs {
                    t.find_bar = None;
                }
                self.find_owner = self.tabs[self.active].id;
                self.settings.save();
            }
            Cmd::TitleBarTabs => {
                // (GTK makes a window's title bar as it's shown: the next start has it)
                self.settings.tabs_in_title_bar = !self.settings.tabs_in_title_bar;
                self.settings.save();
                let where_ = if self.settings.tabs_in_title_bar { "in the title bar" } else { "under the menu bar" };
                self.flash(format!("The tabs go {where_} from the next start."), false);
            }
            Cmd::Suggestion(i) => self.spell_replace(i as usize),
            // (with the view's size: `Ui::command`)
            Cmd::SuggestionAll(_) => {}
            // (`Ui::command` calls `next_misspelling` with the view's geometry)
            Cmd::NextMisspelling => {}
            Cmd::AddWord | Cmd::IgnoreWord => {
                if let (Some(w), Spelling::Ready(s)) = (self.spell_word.take(), &mut self.speller) {
                    s.accept(&w.word, cmd == Cmd::AddWord);
                }
            }
            Cmd::ZoomIn | Cmd::ZoomOut | Cmd::ZoomReset => self.zoom_step(cmd, false),
            Cmd::Theme(m) => {
                self.settings.theme = m;
                self.apply_theme();
            }
            Cmd::NextTab | Cmd::PrevTab => {
                // (a tab bar for each view: in the bar with the keyboard)
                let bar = self.bar_tabs(self.new_tab_side() as usize);
                let (n, k) = (bar.len().max(1), self.active.saturating_sub(bar.start));
                let k = if cmd == Cmd::NextTab { (k + 1) % n } else { (k + n - 1) % n };
                self.activate(bar.start + k);
            }
            Cmd::GoTab(k) => {
                let bar = self.bar_tabs(self.new_tab_side() as usize);
                let last = bar.len().saturating_sub(1);
                let i = if k >= 9 { last } else { k.saturating_sub(1).min(last) };
                self.activate(bar.start + i);
            }
            Cmd::MoveToOtherView => {
                let i = self.active;
                self.move_to_other_view(i, None);
            }
            Cmd::SetEol(e) => {
                // every line break in the text (as on Windows), and the ones typed from now on
                let tab = &mut self.tabs[self.active];
                if tab.doc.is_empty() {
                    tab.doc.eol = e;
                } else {
                    self.start_task(TaskKind::Eol(e));
                }
            }
            Cmd::SetLang(l) => {
                let tab = &mut self.tabs[self.active];
                tab.lang = l;
                tab.lang_picked = true;
                tab.clear_caches();
            }
            Cmd::BarsAtBottom => {
                self.settings.bars_at_bottom = !self.settings.bars_at_bottom;
                self.settings.save();
            }
            Cmd::UiSize(n) => {
                self.settings.ui_size = n;
                self.settings.save();
            }
            Cmd::ThumbByText => {
                self.settings.thumb_by_text = !self.settings.thumb_by_text;
                self.style.thumb_by_text = self.settings.thumb_by_text;
                if let Some(s) = self.style2.as_mut() {
                    s.thumb_by_text = self.settings.thumb_by_text;
                }
                self.dirty_view = true;
                self.settings.save();
            }
            Cmd::HideMenuBar => {
                self.settings.hide_menu_bar = !self.settings.hide_menu_bar;
                self.settings.save();
                if self.settings.hide_menu_bar {
                    self.flash("The menu bar shows when you press Alt (Settings → Hide the menu bar brings it back)", false);
                }
            }
            Cmd::LangForEnding => {
                let Some(k) = self.tab().lang_key() else { return };
                let lang = self.tab().lang;
                let (msg, on) = self.settings.toggle_lang_for(&k, lang);
                if on {
                    // (the other tabs of that ending or name follow, unless their language was picked by hand)
                    for t in self.tabs.iter_mut().filter(|t| !t.lang_picked && t.lang != lang && t.lang_key().as_ref() == Some(&k)) {
                        t.lang = lang;
                        t.clear_caches();
                    }
                }
                self.settings.save();
                self.flash(msg, false);
            }
            // (F5 in a tab of results or of matching lines, read only: Search again there)
            Cmd::InsertDateTime if self.tab().results.is_some() || self.tab().filter.is_some() => self.search_again(),
            Cmd::InsertDateTime => self.insert_text(&now_text()),
            Cmd::About => self.asks.push(Ask::About),
            Cmd::Shortcuts => self.asks.push(Ask::Shortcuts),
            Cmd::ChangeShortcuts => self.asks.push(Ask::ChangeShortcuts),
            Cmd::MakeDefault => self.asks.push(Ask::MakeDefault),
            Cmd::StopDefault => self.asks.push(Ask::StopDefault),
            Cmd::ToggleReadOnly => {
                let tab = &mut self.tabs[self.active];
                if tab.filter.is_some() || tab.results.is_some() {
                    self.flash("A tab of matching lines or results stays read only.", false);
                } else {
                    tab.read_only = !tab.read_only;
                    let on = tab.read_only;
                    self.session_dirty = true;
                    self.flash(if on { "Read only: the text can't be changed (File → Read only)" } else { "Editable" }, false);
                }
            }
            Cmd::FilterLines(invert) => self.find_mode(if invert { edit::OnEnter::FilterNot } else { edit::OnEnter::Filter }),
            Cmd::ClearHighlights => {
                self.highlights.clear();
                self.dirty_view = true;
            }
            Cmd::ToggleBookmark => {
                let tab = &mut self.tabs[self.active];
                let caret = tab.view.sel.caret;
                edit::toggle_mark(&mut tab.view.bookmarks, &tab.doc, caret);
                self.session_dirty = true;
            }
            Cmd::GoToBracket | Cmd::SelectBrackets => {
                let tab = &mut self.tabs[self.active];
                let sel = tab.view.sel;
                let to = if cmd == Cmd::GoToBracket {
                    edit::bracket_jump(&tab.doc, sel.caret).map(Sel::at)
                } else {
                    edit::bracket_select(&tab.doc, sel.start(), sel.end()).map(|(a, b)| Sel::new(a, b))
                };
                match to {
                    Some(s) => {
                        tab.view.block = None;
                        tab.view.sel = s;
                        tab.view.want_x = None;
                        tab.doc.seal();
                        self.reveal_pending = true;
                    }
                    None => self.flash("No brackets around the caret.", false),
                }
            }
            Cmd::NextBookmark | Cmd::PrevBookmark => {
                let tab = &mut self.tabs[self.active];
                match edit::next_mark(&tab.view.bookmarks, &tab.doc, tab.view.sel.caret, cmd == Cmd::NextBookmark) {
                    Some(p) => {
                        tab.view.sel = Sel::at(p);
                        tab.view.want_x = None;
                        self.reveal_pending = true;
                        self.reveal_center = true;
                    }
                    None => self.flash("No bookmarks in this tab: Ctrl+F2 bookmarks the caret's line.", false),
                }
            }
            Cmd::ClearBookmarks => {
                self.tabs[self.active].view.bookmarks.clear();
                self.session_dirty = true;
            }
            Cmd::Reload | Cmd::ReopenEncoding(_) => {
                let force = match cmd {
                    Cmd::ReopenEncoding(e) => Some(e),
                    _ => None,
                };
                let tab = self.tab();
                if tab.doc.path.is_none() {
                    return;
                }
                if tab.doc.is_dirty() && !tab.saving() {
                    let tab = tab.id;
                    self.asks.push(Ask::Reload { tab, encoding: force });
                    return;
                }
                self.reload(self.active, force);
            }
            Cmd::SaveEncoding(e) => {
                let tab = &mut self.tabs[self.active];
                if tab.doc.encoding != e {
                    tab.doc.encoding = e;
                    tab.doc.bom = matches!(e, Encoding::Utf8Bom | Encoding::Utf16Le | Encoding::Utf16Be);
                    tab.doc.mark_dirty();
                    self.session_dirty = true;
                    self.flash(format!("Will be saved as {}", e.label()), false);
                }
            }
            Cmd::RevealFile => {
                if let Some(p) = self.tab().doc.path.clone() {
                    self.asks.push(Ask::RevealFile(p));
                }
            }
            Cmd::CopyPath => {
                if let Some(p) = self.tab().doc.path.clone() {
                    self.copied_line = None;
                    self.copy_out = Some(p.to_string_lossy().into_owned());
                    self.flash("Path copied", false);
                }
            }
            Cmd::CloseOthers | Cmd::CloseRight | Cmd::CloseSaved | Cmd::CloseAll => {
                let (active, keep) = (self.active, self.tab().id);
                // (a tab bar for each view: Close others and Close tabs to the right in the bar the tab is in)
                let bar = self.bar_tabs(self.new_tab_side() as usize);
                self.closing = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(i, t)| match cmd {
                        Cmd::CloseOthers => t.id != keep && bar.contains(i),
                        Cmd::CloseRight => *i > active && bar.contains(i),
                        // (not those with unsaved changes, nor those still busy opening, saving or converting)
                        Cmd::CloseSaved => !(t.doc.is_dirty() || t.busy()),
                        _ => true,
                    })
                    .map(|(_, t)| t.id)
                    .collect();
                self.close_next();
            }
            Cmd::ShowTab(i) => self.activate(i.min(self.tabs.len() - 1)),
            Cmd::ToggleRestoreSession => {
                self.settings.restore_session = !self.settings.restore_session;
                self.settings.save();
                self.session_dirty = true;
                let msg = if self.settings.restore_session {
                    "Slate will open with these tabs (and their unsaved changes) next time"
                } else {
                    "Slate will open with a new tab next time; closing asks about unsaved changes"
                };
                self.flash(msg, false);
            }
            Cmd::ClearRecent => {
                self.settings.recent.clear();
                self.settings.save();
            }
            Cmd::OpenDataFolder => {
                let d = crate::settings::data_dir();
                let _ = std::fs::create_dir_all(&d);
                if let Ok(uri) = gtk4::glib::filename_to_uri(&d, None) {
                    self.asks.push(Ask::OpenUri(uri.to_string()));
                }
            }
            Cmd::ReportProblem => self.asks.push(Ask::OpenUri(report_url())),
            Cmd::IndentSpaces(spaces) => {
                let tab = &mut self.tabs[self.active];
                tab.indent = match (spaces, tab.indent) {
                    (false, _) => Indent::Tabs,
                    (true, Indent::Spaces(n)) => Indent::Spaces(n),
                    (true, Indent::Tabs) => Indent::Spaces(self.settings.tab_size),
                };
                tab.indent_picked = true;
                self.settings.use_spaces = spaces;
                self.settings.save();
            }
            Cmd::TabSize(n) => {
                let tab = &mut self.tabs[self.active];
                if let Indent::Spaces(_) = tab.indent {
                    tab.indent = Indent::Spaces(n);
                    tab.indent_picked = true;
                }
                self.settings.tab_size = n;
                self.settings.save();
                self.restyle = true;
            }
            Cmd::FontSize(n) => {
                self.settings.font_size = n as f32;
                self.settings.save();
                self.restyle = true;
            }
            Cmd::ToggleWhitespace => {
                self.settings.show_whitespace = !self.settings.show_whitespace;
                self.style.show_whitespace = self.settings.show_whitespace;
                if let Some(s) = self.style2.as_mut() {
                    s.show_whitespace = self.settings.show_whitespace;
                }
                self.settings.save();
            }
            Cmd::ToggleStructure => {
                self.settings.structure_panel = !self.settings.structure_panel;
                if self.settings.structure_panel && !self.tab().lang.has_structure() {
                    self.flash("The structure panel shows JSON, XML, HTML and Markdown files (Format → Language).", false);
                }
                self.tabs[self.active].structure.mark_dirty();
                self.settings.save();
            }
            Cmd::TogglePathBar => {
                self.settings.path_bar = !self.settings.path_bar;
                self.settings.save();
            }
            Cmd::CopyJsonPath => {
                let notify = self.notify.clone();
                let tab = &mut self.tabs[self.active];
                let caret = tab.view.sel.caret;
                tab.structure.set_lang(tab.lang);
                let p = tab.structure.path_at_caret(&mut tab.doc, caret, &notify);
                // (Markdown: the headings around the caret, from a key the user gave it)
                let (what, none) = match () {
                    _ if tab.structure.is_xml() => ("XML", "No XML path here"),
                    _ if tab.structure.is_html() => ("HTML", "No heading above the cursor"),
                    _ if tab.structure.is_markdown() => ("Markdown", "No heading above the cursor"),
                    _ => ("JSON", "No JSON path here"),
                };
                match p {
                    Some(p) if !p.is_empty() => {
                        let s = tab.structure.path_text(&p);
                        self.copied_line = None;
                        self.flash(format!("Copied {s}"), false);
                        self.copy_out = Some(s);
                    }
                    Some(_) => self.flash(none, true),
                    None => self.flash(format!("Still reading the {what} structure — try again in a moment."), true),
                }
            }
            Cmd::Convert(crate::convert::Conv::Sha256) => {
                let tab = self.tab();
                let sel = tab.view.sel;
                let (from, to) = if sel.is_empty() { (0, tab.doc.len()) } else { (sel.start(), sel.end()) };
                self.start_task(TaskKind::Hash { from, to });
            }
            Cmd::Convert(c) => {
                if !self.editable() {
                    return;
                }
                let tab = &mut self.tabs[self.active];
                let sel = tab.view.sel;
                let (a, b) = if sel.is_empty() { (0, tab.doc.len()) } else { (sel.start(), sel.end()) };
                if b - a > crate::convert::CONVERT_MAX {
                    self.flash("Select up to 16 MB to convert.", true);
                    return;
                }
                if a == b {
                    self.flash("Nothing to convert: select some text (or have some in the tab).", false);
                    return;
                }
                let text = tab.doc.read(a, b);
                match c.apply(&text) {
                    Ok(out) => {
                        tab.view.block = None;
                        tab.view.sel = edit::replace_range(&mut tab.doc, sel, a, b, &out);
                        self.after_edit(true);
                        self.flash(c.done(out.len() as u64), false);
                    }
                    Err(why) => self.flash(why, true),
                }
            }
            Cmd::ToggleTheme => {
                let to = if self.theme.dark { ThemeMode::Light } else { ThemeMode::Dark };
                self.exec(Cmd::Theme(to));
                self.flash(if to == ThemeMode::Dark { "Dark theme" } else { "Light theme" }, false);
            }
            Cmd::ToggleOvertype => {
                self.overtype = !self.overtype;
                let msg = if self.overtype { "Overtype: typing replaces characters (Insert turns it off)" } else { "Overtype off" };
                self.flash(msg, false);
            }
            Cmd::JsonIndent(n) => {
                self.settings.json_indent = n.clamp(1, 8);
                self.settings.save();
                let n = self.settings.json_indent as u64;
                self.flash(format!("Formatting indents by {}", edit::plural(n, "space", "spaces")), false);
            }
        }
        self.dirty_title = true;
    }

    fn lines_op(&mut self, op: lines::LineOp) {
        if !self.editable() {
            return;
        }
        let tab = &mut self.tabs[self.active];
        let sel = tab.view.sel;
        if sel.is_empty() || (sel.start() == 0 && sel.end() == tab.doc.len()) {
            self.start_task(TaskKind::Lines(op));
            return;
        }
        let a = tab.doc.line_start_of(sel.start());
        let last = if sel.end() > a && tab.doc.line_start_of(sel.end()) == sel.end() { sel.end() - 1 } else { sel.end() };
        let b = tab.doc.line_end_of(last).max(a);
        if b - a > SELECTION_MAX {
            self.flash("Select less text (up to 16 MB), or select nothing to do the whole file.", true);
            return;
        }
        let text = tab.doc.read(a, b);
        let (out, count) = lines::apply(op, &text);
        if count == 0 {
            self.flash(edit::nothing_to_clean(op), false);
            return;
        }
        tab.view.sel = edit::replace_range(&mut tab.doc, sel, a, b, &out);
        self.after_edit(true);
        self.flash(edit::lines_done(op, count), false);
    }

    fn case_op(&mut self, op: lines::CaseOp) {
        if !self.editable() {
            return;
        }
        let tab = &mut self.tabs[self.active];
        let mut sel = tab.view.sel;
        if sel.is_empty() {
            let (wa, wb) = tab.doc.word_at(sel.caret);
            if wa == wb {
                return;
            }
            sel = Sel::new(wa, wb);
        }
        if sel.end() - sel.start() > SELECTION_MAX {
            self.flash("Select less text (up to 16 MB).", true);
            return;
        }
        let text = tab.doc.read(sel.start(), sel.end());
        let out = lines::change_case(&text, op);
        // (nothing to change, no letters or in that case already: no edit, as on Windows)
        if out == text {
            return;
        }
        let new = edit::replace_range(&mut tab.doc, tab.view.sel, sel.start(), sel.end(), &out);
        // (the selection's direction kept)
        tab.view.sel = if sel.anchor > sel.caret { Sel::new(new.end(), new.start()) } else { new };
        self.after_edit(true);
    }

    fn start_task(&mut self, kind: TaskKind) {
        self.start_task_in(self.active, kind);
    }

    /// `start_task` in tab `i` (Replace in all tabs: another than the one shown, its editing checked before).
    fn start_task_in(&mut self, i: usize, kind: TaskKind) {
        let notify = self.notify.clone();
        let changes = !matches!(
            kind,
            TaskKind::Json(json::Mode::Validate) | TaskKind::Xml(json::Mode::Validate) | TaskKind::Filter(_) | TaskKind::CsvCheck(_) | TaskKind::Hash { .. }
        );
        if changes && i == self.active && !self.editable() {
            return;
        }
        // (Format, Minify: the caret's place by its path, to come back to: `format_path`)
        let tab = &mut self.tabs[i];
        tab.format_path = None;
        if matches!(kind, TaskKind::Json(json::Mode::Pretty | json::Mode::Minify) | TaskKind::Xml(json::Mode::Pretty | json::Mode::Minify)) {
            let caret = tab.view.sel.caret;
            tab.structure.set_lang(tab.lang);
            let path = tab.structure.path_known(&mut tab.doc, caret, &notify).filter(|p| !p.is_empty());
            tab.format_path = path.map(|p| tab.structure.path_text(&p));
            tab.format_at = None;
        }
        let indent = vec![b' '; self.settings.json_indent as usize];
        let mut query = self.find.query.text.clone();
        let matcher = match kind {
            // (with highlighted searches, the lines with any of them, or with this one)
            TaskKind::Filter(_) if !self.highlights.is_empty() => {
                let mut qs: Vec<Query> = self.highlights.iter().map(|(q, _)| q.clone()).collect();
                if self.find.matcher.is_some() && !qs.contains(&self.find.query) {
                    qs.push(self.find.query.clone());
                }
                query = qs.iter().map(|q| q.text.as_str()).collect::<Vec<_>>().join("” or “");
                match Matcher::any(&qs) {
                    Ok(m) => Some(m),
                    Err(e) => {
                        self.flash(e, true);
                        return;
                    }
                }
            }
            // (a word's spelling changed everywhere: its own search and replacement, not the find bar's)
            TaskKind::ReplaceAll if self.replace_with.is_some() => self.replace_with.as_ref().map(|(m, _)| m.clone()),
            TaskKind::ReplaceAll | TaskKind::Filter(_) => match self.find.matcher.clone() {
                Some(m) => Some(m),
                None => {
                    self.flash("Type something to find first", true);
                    return;
                }
            },
            _ => None,
        };
        let mut replacement = edit::replacement(&self.find.replacement, self.find.query.regex, self.tabs[i].doc.eol.as_bytes());
        let mut scope = self.tabs[i].view.scope;
        match self.replace_with.take().filter(|_| kind == TaskKind::ReplaceAll) {
            Some((_, r)) => (replacement, scope) = (r, None),
            None if kind == TaskKind::ReplaceAll => {
                let typed = self.find.replacement.clone();
                edit::remember(&mut self.settings.replace_history, &typed);
                edit::remember(&mut self.settings.find_history, &self.find.query.text.clone());
            }
            None => {}
        }
        let tab = &mut self.tabs[i];
        if tab.task.is_some() {
            self.flash("Still working on the previous task (Esc cancels it).", true);
            return;
        }
        let snap = tab.doc.snapshot();
        let version = tab.doc.version;
        let eol = tab.doc.eol.as_bytes().to_vec();
        let len = snap.len();
        if let TaskKind::Lines(_) | TaskKind::SortColumn { .. } = kind {
            if len > LINES_MAX || tab.doc.line_count().unwrap_or(0) > lines::COUNT_MAX {
                self.flash("Sorting and cleaning up lines works for files up to 512 MB and 32 million lines.", true);
                return;
            }
        }
        let day_first = crate::core::os::day_first();
        let job = Job::spawn(len, notify, move |ctx| {
            guarded(&snap, || match kind {
                TaskKind::Json(mode) | TaskKind::Xml(mode) if mode != json::Mode::Validate => {
                    let hint = if mode == json::Mode::Pretty { len.saturating_mul(3) } else { len };
                    let mut sink = match Sink::limited(hint, edit::transform_max(len)) {
                        Ok(s) => s,
                        Err(e) => return TaskResult::Failed(format!("Couldn't create a temporary file: {e}")),
                    };
                    let mut idx = IndexBuilder::new();
                    let (w, ix) = (Some(&mut sink as &mut dyn std::io::Write), Some(&mut idx));
                    let r = if matches!(kind, TaskKind::Json(_)) {
                        json::run(&snap, mode, &indent, &eol, w, ix, ctx).map(|_| ()).map_err(|e| (e.offset, e.msg))
                    } else {
                        xml::run(&snap, mode, &indent, &eol, w, ix, ctx).map(|_| ()).map_err(|e| (e.offset, e.msg))
                    };
                    match r {
                        Ok(()) => match sink.finish(idx) {
                            Ok((src, nl)) => TaskResult::Content { src, nl, count: 0 },
                            Err(e) => TaskResult::Failed(format!("Couldn't write the result: {e}")),
                        },
                        Err(_) if ctx.cancelled() => TaskResult::Cancelled,
                        // (the result, not the text: a full disk, or far too big)
                        Err((_, msg)) if msg.starts_with(json::WRITE_FAILED) => {
                            match edit::format_stopped(matches!(kind, TaskKind::Xml(_)), &snap, msg, ctx) {
                                Ok(msg) => TaskResult::Failed(msg),
                                Err((offset, msg)) => TaskResult::FormatError { offset, msg },
                            }
                        }
                        Err((offset, msg)) => TaskResult::FormatError { offset, msg },
                    }
                }
                TaskKind::Json(_) => match json::run(&snap, json::Mode::Validate, b"", b"\n", None, None, ctx) {
                    Ok(s) if s.values > 1 => TaskResult::Valid(format!("Valid JSON Lines: {} values", s.values)),
                    Ok(s) => TaskResult::Valid(format!("Valid JSON (nesting depth {})", s.max_depth)),
                    Err(_) if ctx.cancelled() => TaskResult::Cancelled,
                    Err(e) => TaskResult::FormatError { offset: e.offset, msg: e.msg },
                },
                TaskKind::Xml(_) => match xml::run(&snap, json::Mode::Validate, b"", b"\n", None, None, ctx) {
                    Ok(s) => TaskResult::Valid(format!("Valid XML: {} elements (nesting depth {})", s.elements, s.max_depth)),
                    Err(_) if ctx.cancelled() => TaskResult::Cancelled,
                    Err(e) => TaskResult::FormatError { offset: e.offset, msg: e.msg },
                },
                TaskKind::Hash { from, to } => match crate::convert::sha256_of(&snap, from, to, ctx) {
                    Some(d) => TaskResult::Hash(d),
                    None => TaskResult::Cancelled,
                },
                TaskKind::CsvCheck(d) => match csv::check(&snap, d, ctx) {
                    Ok(s) => TaskResult::Valid(edit::csv_valid(d, s)),
                    Err(_) if ctx.cancelled() => TaskResult::Cancelled,
                    Err(e) => TaskResult::FormatError { offset: e.offset, msg: e.msg },
                },
                TaskKind::SortColumn { col, desc, d, header } => {
                    let mut buf = Vec::new();
                    let text = snap.slice(0, snap.len(), &mut buf);
                    let mut sink = match Sink::new(text.len() as u64) {
                        Ok(s) => s,
                        Err(e) => return TaskResult::Failed(format!("Couldn't create a temporary file: {e}")),
                    };
                    let mut idx = IndexBuilder::new();
                    let sorted = match csv::sort_by_column(text, d, col, desc, day_first, header, &mut |piece| {
                        idx.push(piece);
                        std::io::Write::write_all(&mut sink, piece)
                    }) {
                        Ok(s) => s,
                        Err(e) => return TaskResult::Failed(format!("Couldn't write the result: {e}")),
                    };
                    drop(buf);
                    match sink.finish(idx) {
                        Ok((src, nl)) => TaskResult::Content { src, nl, count: sorted.rows },
                        Err(e) => TaskResult::Failed(format!("Couldn't write the result: {e}")),
                    }
                }
                TaskKind::Lines(op) => {
                    let mut buf = Vec::new();
                    let text = snap.slice(0, snap.len(), &mut buf);
                    let mut sink = match Sink::new(text.len() as u64) {
                        Ok(s) => s,
                        Err(e) => return TaskResult::Failed(format!("Couldn't create a temporary file: {e}")),
                    };
                    let mut idx = IndexBuilder::new();
                    let count = match lines::apply_to(op, text, &mut |piece| {
                        idx.push(piece);
                        std::io::Write::write_all(&mut sink, piece)
                    }) {
                        Ok(count) => count,
                        Err(e) => return TaskResult::Failed(format!("Couldn't write the result: {e}")),
                    };
                    drop(buf);
                    match sink.finish(idx) {
                        Ok((src, nl)) => TaskResult::Content { src, nl, count },
                        Err(e) => TaskResult::Failed(format!("Couldn't write the result: {e}")),
                    }
                }
                TaskKind::ReplaceAll => {
                    let m = matcher.unwrap();
                    let mut sink = match Sink::new(len) {
                        Ok(s) => s,
                        Err(e) => return TaskResult::Failed(format!("Couldn't create a temporary file: {e}")),
                    };
                    let mut idx = IndexBuilder::new();
                    match m.replace_all_to(&snap, &replacement, &mut sink, &mut idx, scope, ctx) {
                        Ok(count) => match sink.finish(idx) {
                            Ok((src, nl)) => TaskResult::Content { src, nl, count },
                            Err(e) => TaskResult::Failed(format!("Couldn't write the result: {e}")),
                        },
                        Err(_) if ctx.cancelled() => TaskResult::Cancelled,
                        Err(e) => TaskResult::Failed(format!("Couldn't replace: {e}")),
                    }
                }
                TaskKind::Filter(invert) => {
                    let m = matcher.unwrap();
                    let mut sink = match Sink::new(len) {
                        Ok(s) => s,
                        Err(e) => return TaskResult::Failed(format!("Couldn't create a temporary file: {e}")),
                    };
                    let mut idx = IndexBuilder::new();
                    match m.filter_lines_to(&snap, invert, &mut sink, &mut idx, ctx) {
                        Ok(found) => match sink.finish(idx) {
                            Ok((src, nl)) => TaskResult::Filtered { src, nl, found, query, matcher: Arc::new(m) },
                            Err(e) => TaskResult::Failed(format!("Couldn't write the lines: {e}")),
                        },
                        Err(_) if ctx.cancelled() => TaskResult::Cancelled,
                        Err(e) => TaskResult::Failed(format!("Couldn't go through the lines: {e}")),
                    }
                }
                // (started by `filter_again`)
                TaskKind::Refilter => TaskResult::Cancelled,
                TaskKind::Eol(e) => {
                    let mut sink = match Sink::new(len + len / 16) {
                        Ok(s) => s,
                        Err(e) => return TaskResult::Failed(format!("Couldn't create a temporary file: {e}")),
                    };
                    let mut idx = IndexBuilder::new();
                    match edit::convert_eol(&snap, e == Eol::Crlf, &mut sink, &mut idx, ctx) {
                        Ok(count) => match sink.finish(idx) {
                            Ok((src, nl)) => TaskResult::Content { src, nl, count },
                            Err(e) => TaskResult::Failed(format!("Couldn't write the result: {e}")),
                        },
                        Err(_) if ctx.cancelled() => TaskResult::Cancelled,
                        Err(e) => TaskResult::Failed(format!("Couldn't convert: {e}")),
                    }
                }
            })
        });
        tab.task = Some(Task { kind, job, version });
        // (the status bar says "Working…" while the task runs: `status_message`; not after it)
        self.flash = None;
        self.dirty_view = true;
    }

    /// A check or format of tab `i` went through: the note about an error an earlier one found goes.
    fn clear_check_error(&mut self, i: usize) {
        let tab = &mut self.tabs[i];
        if tab.notice.as_deref().is_some_and(|n| n.starts_with("Not valid ") || n.starts_with("Couldn't format: not valid ")) {
            tab.notice = None;
        }
    }

    fn finish_task(&mut self, i: usize, kind: TaskKind, version: u64, r: TaskResult) {
        match r {
            TaskResult::Content { src, nl, count } => {
                let tab = &mut self.tabs[i];
                if tab.doc.version != version {
                    self.flash("The text changed while working, so nothing was changed. Try again.", true);
                    return;
                }
                if kind == TaskKind::ReplaceAll && count == 0 {
                    self.flash("No matches to replace", true);
                    return;
                }
                if let TaskKind::Lines(op) = kind {
                    if count == 0 {
                        self.flash(edit::nothing_to_clean(op), false);
                        return;
                    }
                }
                if matches!(kind, TaskKind::SortColumn { .. }) && count == 0 {
                    self.flash("The rows are already in that order", false);
                    return;
                }
                self.session_dirty = true;
                self.dirty_title = true;
                if let TaskKind::Eol(e) = kind {
                    tab.doc.eol = e;
                    if count == 0 {
                        // (only the kind typed from now on changed)
                        self.flash(format!("Line endings are {}", e.short()), false);
                        return;
                    }
                }
                let sel = tab.view.sel;
                let new_len = src.len();
                let places = matches!(kind, TaskKind::Eol(_)).then(|| (tab.doc.place_of(sel.caret), tab.doc.place_of(tab.view.top)));
                // (bookmarks stay on their lines where the lines stay what they were; elsewhere they go)
                let marks =
                    matches!(kind, TaskKind::Eol(_) | TaskKind::ReplaceAll).then(|| edit::marks_as_lines(&tab.view.bookmarks, &tab.doc));
                let (scope, old_len) = (tab.view.scope, tab.doc.len());
                let kept = tab.keep_places();
                tab.doc.begin(EditKind::Other, sel);
                tab.doc.replace_all_with(src, nl);
                let keep = matches!(kind, TaskKind::ReplaceAll | TaskKind::Lines(_) | TaskKind::Eol(_) | TaskKind::SortColumn { .. });
                // (the caret on its line, where the undo step records it too: Redo puts it there, not at the byte
                // offset it had)
                let all = crate::core::document::Change { at: 0, del: old_len, ins: new_len };
                let new_sel = match places {
                    Some((caret, _)) => Sel::at(caret.and_then(|p| tab.doc.offset_of_place(p)).unwrap_or(0)),
                    None if keep => Sel::at(kept.spot(&tab.doc, all, 2).unwrap_or(sel.caret.min(new_len))),
                    None => Sel::at(0),
                };
                tab.doc.end(new_sel);
                tab.doc.seal();
                tab.view.sel = new_sel;
                tab.sync_view();
                // (formatted: indented by the formatter's own rule now, as Windows has it too; EditorConfig's, or what
                // the user picked, comes first)
                if matches!(kind, TaskKind::Json(json::Mode::Pretty) | TaskKind::Xml(json::Mode::Pretty)) && !tab.indent_picked {
                    let ts = self.settings.tab_size;
                    let ec = tab.editorconfig.as_ref().filter(|(p, _)| Some(p) == tab.doc.path.as_ref());
                    let ec = ec.and_then(|(_, props)| edit::editorconfig_of(props, ts).0);
                    let head = tab.doc.read(0, (64 << 10).min(tab.doc.len()));
                    if let Some(ind) = ec.or_else(|| edit::detect_indent(&head)) {
                        tab.indent = ind;
                    }
                }
                // (Find in selection: Replace all's range ends where its replacements end; anything else ends it)
                tab.view.scope = match kind {
                    TaskKind::ReplaceAll => scope.map(|(a, b)| (a, (b + new_len).saturating_sub(old_len).max(a))),
                    _ => None,
                };
                tab.view.bookmarks = marks.map_or_else(Vec::new, |l| edit::marks_at_lines(&l, &tab.doc));
                if let Some((_, top)) = places {
                    tab.view.top = top.and_then(|p| tab.doc.offset_of_place(p)).unwrap_or(0);
                }
                if !keep {
                    tab.view.top = 0;
                    tab.view.top_row = 0;
                }
                // (the other view of this tab, and where the caret stays, on their lines again, not the top or a byte
                // offset that's on another line now)
                if keep && places.is_none() {
                    tab.put_places_back(&kept, false, false);
                } else {
                    let (top, row) = (tab.view.top, tab.view.top_row);
                    tab.put_places_back(&kept, false, false);
                    (tab.view.top, tab.view.top_row) = (top, row);
                }
                let whole = kind == TaskKind::ReplaceAll && self.change_every_whole.take_if(|t| *t == tab.id).is_some();
                let msg = match kind {
                    TaskKind::ReplaceAll if whole => format!("Replaced {} (every whole word: in a text this big, in code and names too)", edit::plural(count, "match", "matches")),
                    TaskKind::ReplaceAll => format!("Replaced {}", edit::plural(count, "match", "matches")),
                    TaskKind::Lines(op) => edit::lines_done(op, count),
                    TaskKind::SortColumn { col, d, header, .. } => {
                        let name = header.then(|| edit::csv_column_name(&edit::csv_header(&tab.doc, d).0, d, col)).flatten();
                        edit::csv_sorted(count, col, name.as_deref(), header)
                    }
                    TaskKind::Eol(e) => format!("Line endings changed to {} ({})", e.short(), edit::plural(count, "line", "lines")),
                    TaskKind::Json(json::Mode::Minify) | TaskKind::Xml(json::Mode::Minify) => "Minified".into(),
                    _ => "Formatted".into(),
                };
                if self.active == i {
                    self.after_edit(false);
                }
                // Format, Minify: the caret back in the value it was in, by its path, not at the top (Fable 22)
                let tab = &mut self.tabs[i];
                if tab.format_path.is_some() {
                    tab.format_at = Some((tab.doc.version, tab.view.sel.caret));
                    self.format_path_back(i);
                }
                if matches!(kind, TaskKind::Json(_) | TaskKind::Xml(_)) {
                    self.clear_check_error(i);
                }
                self.flash(msg, false);
            }
            TaskResult::Filtered { src, nl, found, query, matcher } => {
                let TaskKind::Filter(invert) = kind else { return };
                self.show_filtered(i, edit::FilterStep { matcher, invert, query }, src, nl, found);
            }
            TaskResult::Refiltered { src, nl, map, found } => self.refiltered(i, src, nl, map, found),
            TaskResult::Valid(msg) => {
                self.clear_check_error(i);
                self.flash(msg, false);
            }
            TaskResult::Hash(d) => {
                let TaskKind::Hash { from, to } = kind else { return };
                let tab = &self.tabs[i];
                let what = if from == 0 && to == tab.doc.len() && tab.doc.version == version {
                    tab.title()
                } else {
                    format!("the selection ({})", edit::plural(to - from, "byte", "bytes"))
                };
                self.asks.push(Ask::Hash { what, hex: crate::convert::hex(&d) });
            }
            TaskResult::FormatError { offset, msg } => {
                let tab = &mut self.tabs[i];
                let line = tab.doc.line_of(offset).map(|l| l + 1);
                // in characters, like the status bar (bytes for a line too long to count)
                let off = offset.min(tab.doc.len());
                let ls = tab.doc.line_start_of(off);
                let col = if off - ls <= 4 << 20 { bytecount::num_chars(&tab.doc.read(ls, off)) as u64 + 1 } else { off - ls + 1 };
                tab.view.sel = Sel::at(offset.min(tab.doc.len()));
                self.reveal_pending = true;
                self.reveal_center = true;
                let at = line.map_or(format!("byte {}", edit::group(offset + 1)), |l| format!("line {}, column {}", edit::group(l), edit::group(col)));
                // Above the text, as on Windows (a message in the status bar is gone after a few seconds); the caret
                // is where it is.
                let (what, check) = match kind {
                    TaskKind::Xml(m) => ("XML", m == json::Mode::Validate),
                    TaskKind::Json(m) => ("JSON", m == json::Mode::Validate),
                    TaskKind::CsvCheck(d) => (d.name(), true),
                    _ => ("JSON", false),
                };
                // (nested deeper than Slate follows isn't invalid)
                let deep = msg == json::TOO_DEEP;
                let verb = match (check, deep) {
                    (true, true) => format!("Couldn't check this {what}"),
                    (true, false) => format!("Not valid {what}"),
                    (false, true) => format!("Couldn't format this {what}"),
                    (false, false) => format!("Couldn't format: not valid {what}"),
                };
                tab.notice = Some(format!("{verb}: {msg} ({at})"));
                tab.notice_save_as = false;
            }
            TaskResult::Failed(msg) => self.flash(msg, true),
            TaskResult::Cancelled => self.flash("Cancelled", false),
        }
        self.dirty_view = true;
    }

    // ---- find ----

    /// The query changed (typed in the find box, or an option): the matcher again, and a count of the matches.
    /// Where the find bar searches in the tab shown: its Find in selection range, else the whole text.
    fn search_range(&self) -> (u64, u64) {
        let tab = self.tab();
        let len = tab.doc.len();
        tab.view.scope.map_or((0, len), |(a, b)| (a.min(len), b.min(len).max(a.min(len))))
    }

    /// Find in selection on or off (Alt+S): on, the find bar searches what's selected until it's closed.
    pub fn toggle_in_sel(&mut self) {
        let (before, last) = (self.find.sel_before, self.find.last_match);
        let tab = &mut self.tabs[self.active];
        if tab.view.scope.take().is_none() {
            let sel = tab.view.sel;
            let selected = (!sel.is_empty()).then(|| (sel.start(), sel.end()));
            // (the match searching as you type selected isn't what the user selected)
            let range = if selected.is_some() && selected != last { selected } else { before.or(selected) };
            let Some((a, b)) = range.filter(|r| r.1 <= tab.doc.len()) else {
                self.flash("Select the text to search in first.", true);
                self.dirty_view = true;
                return;
            };
            tab.view.scope = Some((a, b));
            tab.view.sel = Sel::at(a);
        }
        self.query_changed();
        self.find_as_you_type();
    }

    /// Up and Down in a find bar box: the text the box gets (the searches or replacements before, newest first; past
    /// the newest, empty), and where that is in the history (set once the box has it: `Find::history_at`).
    pub fn history_step(&mut self, find: bool, older: bool) -> Option<(String, Option<usize>)> {
        let hist = if find { &self.settings.find_history } else { &self.settings.replace_history };
        let typed = if find { self.find.query.text.clone() } else { self.find.replacement.clone() };
        let at = match (self.find.history_at, older) {
            // (one the box has already is skipped)
            (None, true) => (0..hist.len()).find(|&i| hist[i] != typed),
            (None, false) => return None,
            (Some(i), true) => Some((i + 1).min(hist.len().saturating_sub(1))),
            (Some(0), false) => None,
            (Some(i), false) => Some(i - 1),
        };
        if at.is_none() && self.find.history_at.is_none() {
            return None;
        }
        let text = match at {
            Some(i) => hist.get(i).cloned().unwrap_or_default(),
            None => self.find.history_typed.clone(),
        };
        if self.find.history_at.is_none() {
            self.find.history_typed = typed;
        }
        Some((text, at))
    }

    pub fn query_changed(&mut self) {
        self.find.found = None;
        self.find.count_job = None;
        match Matcher::new(&self.find.query) {
            Ok(m) => {
                self.find.matcher = Some(m);
                self.find.error = None;
                self.start_count();
            }
            Err(e) => {
                self.find.matcher = None;
                self.find.error = (!self.find.query.text.is_empty()).then_some(e);
            }
        }
        self.dirty_view = true;
    }

    fn start_count(&mut self) {
        // (Enter searches elsewhere: nothing counted or marked here, issue #25)
        if !self.search_here() {
            self.find.found = None;
            self.find.count_job = None;
            return;
        }
        let Some(m) = self.find.matcher.clone() else { return };
        let notify = self.notify.clone();
        let (a, b) = self.search_range();
        let tab = &mut self.tabs[self.active];
        let snap: Snapshot = tab.doc.snapshot();
        let version = tab.doc.version;
        self.find.count_tab = tab.id;
        self.find.count_job = Some((version, Job::spawn(snap.len(), notify, move |ctx| search::count_in(&m, &snap, a, b, ctx))));
    }

    /// A find bar for each tab (`Settings::find_per_tab`): the bar's state goes with the tab shown (a new tab's is
    /// closed); the search itself is shared. Called as the window catches up with a change (`Ui::refresh`), so every
    /// way of showing another tab counts; the keyboard goes back to the text if the bar it was in goes.
    pub fn follow_find_bar(&mut self) {
        let id = self.tabs[self.active].id;
        let old = std::mem::replace(&mut self.find_owner, id);
        if old == id || !self.settings.find_per_tab {
            return;
        }
        let state = self.find.open.then_some(self.find.replace);
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == old) {
            t.find_bar = state;
        }
        match self.tabs[self.active].find_bar {
            Some(replace) => {
                self.find.open = true;
                self.find.replace = replace;
            }
            None if self.find.open => {
                self.find.open = false;
                self.find.found = None;
                self.find.history_at = None;
                edit::remember(&mut self.settings.find_history, &self.find.query.text.clone());
            }
            None => {}
        }
        self.dirty_view = true;
    }

    /// While the find bar is open, the matches are counted (and marked) in the tab shown: again in another tab, or
    /// after an edit (in a document up to 16 MiB: a bigger one is counted again when the search changes).
    pub fn keep_count(&mut self) {
        if !self.find.open || self.find.matcher.is_none() {
            return;
        }
        // (Enter searches elsewhere: issue #25)
        if !self.search_here() {
            self.find.found = None;
            self.find.count_job = None;
            return;
        }
        let tab = self.tab();
        let v = tab.doc.version;
        let counted = matches!(&self.find.found, Some((fv, _)) if *fv == v);
        let counting = matches!(&self.find.count_job, Some((cv, _)) if *cv == v);
        if counted || counting {
            return;
        }
        if self.find.count_tab != tab.id {
            self.find.found = None;
            self.start_count();
        } else if tab.doc.len() <= 16 << 20 {
            // (the text changed: the last count stays until this one is in)
            self.start_count();
        } else {
            // (a bigger one isn't counted again after an edit: no count rather than an old one)
            self.find.found = None;
        }
    }

    fn poll_find(&mut self) -> bool {
        let mut running = false;
        if let Some((v, job)) = self.find.count_job.as_mut() {
            match job.take() {
                Some(found) => {
                    let v = *v;
                    self.find.count_job = None;
                    if self.tabs[self.active].doc.version == v {
                        self.find.found = Some((v, found));
                        self.dirty_view = true;
                    }
                }
                None => running = true,
            }
        }
        if let Some((versions, sel, job)) = self.find.find_all.as_mut() {
            match job.take() {
                Some(hit) => {
                    let (versions, sel) = (std::mem::take(versions), *sel);
                    self.find.find_all = None;
                    // (dropped if a text searched or where it went on from changed meanwhile)
                    let same = |id: u64| {
                        let now = self.tabs.iter().find(|t| t.id == id).map(|t| t.doc.version);
                        now.is_some() && now == versions.iter().find(|v| v.0 == id).map(|v| v.1)
                    };
                    let tab = &self.tabs[self.active];
                    if tab.view.sel == sel && same(tab.id) && hit.is_none_or(|(id, ..)| same(id)) {
                        self.found_in_tabs(hit);
                    }
                }
                None => running = true,
            }
        }
        if let Some((v, fwd, sel, job)) = self.find.find_job.as_mut() {
            match job.take() {
                Some(hit) => {
                    let (v, fwd, sel) = (*v, *fwd, *sel);
                    self.find.find_job = None;
                    let tab = &mut self.tabs[self.active];
                    // (dropped if the text or the selection changed meanwhile)
                    if tab.doc.version == v && tab.view.sel == sel {
                        self.found(hit, fwd);
                    }
                }
                None => running = true,
            }
        }
        running
    }

    pub fn find_running(&self) -> bool {
        self.find.find_job.is_some() || self.find.count_job.is_some() || self.find.find_all.is_some()
    }

    /// Find next or previous with All tabs on: from the selection to this tab's end (or back to its start), then the
    /// other tabs in their order (each from its start, or back from its end), then the rest of this one; the first
    /// match found is selected, in its tab. A tab of matching lines (its lines are another tab's) or one whose text
    /// isn't there yet is passed over. On another thread when there's more text than `Matcher::sync_limit`.
    fn find_in_tabs(&mut self, fwd: bool) {
        let Ok(m) = Matcher::new(&self.find.query) else { return };
        let (n, cur) = (self.tabs.len(), self.active);
        let tab = &mut self.tabs[cur];
        let (len, sel) = (tab.doc.len(), tab.view.sel);
        let from = if fwd { sel.end() } else { sel.start() };
        let here = (tab.id, tab.doc.snapshot());
        let mut parts = vec![(here.0, here.1.clone(), if fwd { (from, len) } else { (0, from) }, false)];
        for k in 1..n {
            let t = &mut self.tabs[if fwd { (cur + k) % n } else { (cur + n - k) % n }];
            if t.filter.is_none() && !t.loading() {
                parts.push((t.id, t.doc.snapshot(), (0, t.doc.len()), false));
            }
        }
        parts.push((here.0, here.1, if fwd { (0, from) } else { (from, len) }, true));
        let total: u64 = parts.iter().map(|p| p.2.1 - p.2.0).sum();
        let sync = total <= m.sync_limit();
        let search = move |ctx: Option<&crate::core::job::Ctx>| {
            for (id, snap, (a, b), wrapped) in &parts {
                let r = if fwd { m.find_fwd(snap, *a, *b, ctx) } else { m.find_back(snap, *a, *b, ctx) };
                if let Some((s, e)) = r {
                    return Some((*id, s, e, *wrapped));
                }
                if ctx.is_some_and(|c| c.cancelled()) {
                    return None;
                }
            }
            None
        };
        if sync {
            let hit = search(None);
            self.found_in_tabs(hit);
            return;
        }
        let versions = self.tabs.iter().map(|t| (t.id, t.doc.version)).collect();
        let job = Job::spawn(total, self.notify.clone(), move |ctx| search(Some(ctx)));
        self.find.find_all = Some((versions, sel, job));
        self.flash("Searching…", false);
    }

    /// Shows what `find_in_tabs` found: the match, in its tab.
    fn found_in_tabs(&mut self, hit: Option<(u64, u64, u64, bool)>) {
        let Some((id, s, e, wrapped)) = hit else {
            self.flash("No results in any tab", true);
            self.dirty_view = true;
            return;
        };
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else { return };
        let moved = i != self.active;
        self.activate(i);
        self.find.last_match = Some((s, e));
        let tab = &mut self.tabs[i];
        tab.view.sel = Sel::new(s, e);
        tab.view.want_x = None;
        self.reveal_pending = true;
        self.reveal_center = true;
        if moved {
            let name = self.tabs[i].title();
            self.flash(format!("Found in {name}"), false);
            self.keep_count();
        } else if wrapped {
            self.flash("Search wrapped around (all tabs)", false);
        } else {
            self.flash = None;
        }
        self.dirty_view = true;
    }

    fn find_step(&mut self, fwd: bool) {
        // (no search: a closed bar stays closed, discussion #19)
        if self.find.matcher.is_none() {
            match self.find.error.clone() {
                Some(e) => self.flash(e, true),
                None if self.find.open => self.flash("Type what to find first", false),
                None => self.flash(self.keymap.tip("Type what to find first", "find", "Ctrl+F"), false),
            }
            return;
        }
        let (a, b) = self.search_range();
        let tab = &self.tabs[self.active];
        let sel = tab.view.sel;
        let len = tab.doc.len();
        let (end, start) = (sel.end().clamp(a, b), sel.start().clamp(a, b));
        let m = self.find.matcher.as_ref().unwrap();
        let inside = move |r: Option<(u64, u64)>| r.filter(|x| x.1 <= b);
        if len <= m.sync_limit() {
            let hit = if fwd {
                inside(m.find_fwd(&tab.doc, end, b, None)).or_else(|| inside(m.find_fwd(&tab.doc, a, end, None)))
            } else {
                m.find_back(&tab.doc, a, start, None).or_else(|| inside(m.find_back(&tab.doc, start, b, None)))
            };
            self.found(hit, fwd);
            return;
        }
        let Ok(m) = Matcher::new(&self.find.query) else { return };
        let notify = self.notify.clone();
        let tab = &mut self.tabs[self.active];
        let snap = tab.doc.snapshot();
        let version = tab.doc.version;
        let job = Job::spawn(len, notify, move |ctx| {
            if fwd {
                inside(m.find_fwd(&snap, end, b, Some(ctx))).or_else(|| inside(m.find_fwd(&snap, a, end, Some(ctx))))
            } else {
                m.find_back(&snap, a, start, Some(ctx)).or_else(|| inside(m.find_back(&snap, start, b, Some(ctx))))
            }
        });
        self.find.find_job = Some((version, fwd, sel, job));
        self.flash("Searching…", false);
    }

    /// Find as you type: from where the current match (or the caret) starts, so typing more extends it.
    pub fn find_as_you_type(&mut self) {
        // (not while Enter searches elsewhere: `search_here`)
        if self.find.matcher.is_none() || !self.search_here() {
            return;
        }
        let tab = &mut self.tabs[self.active];
        let sel = tab.view.sel;
        tab.view.sel = Sel::at(sel.start());
        // (not found: what was selected stays selected, `found`)
        self.find.live_from = Some((self.tabs[self.active].id, sel));
        self.find_step(true);
        if matches!(&self.flash, Some((m, _)) if m == "Search wrapped around") {
            self.flash = None;
        }
    }

    fn found(&mut self, hit: Option<(u64, u64)>, fwd: bool) {
        if let Some((id, sel)) = self.find.live_from.take().filter(|_| hit.is_none()) {
            let tab = &mut self.tabs[self.active];
            if tab.id == id && tab.view.sel == Sel::at(sel.start()) {
                tab.view.sel = sel;
            }
        }
        match hit {
            Some((a, b)) => {
                self.find.last_match = Some((a, b));
                let tab = &mut self.tabs[self.active];
                let wrapped = if fwd { a < tab.view.sel.end() } else { b > tab.view.sel.start() };
                tab.view.sel = Sel::new(a, b);
                tab.view.want_x = None;
                self.reveal_pending = true;
                self.reveal_center = true;
                if wrapped {
                    self.flash("Search wrapped around", false);
                } else {
                    self.flash = None;
                }
            }
            None => self.flash("No results", true),
        }
        self.dirty_view = true;
    }

    fn replace_one(&mut self) {
        if !self.editable() || self.find.matcher.is_none() {
            return;
        }
        edit::remember(&mut self.settings.replace_history, &self.find.replacement);
        edit::remember(&mut self.settings.find_history, &self.find.query.text);
        let Some(m) = self.find.matcher.as_ref() else { return };
        let tab = &self.tabs[self.active];
        let sel = tab.view.sel;
        if !sel.is_empty() && m.is_match_at(&tab.doc, sel.start(), sel.end()) {
            let hay = tab.doc.read(sel.start(), (sel.end() + 4096).min(tab.doc.len()));
            let mut out = Vec::new();
            let repl = edit::replacement(&self.find.replacement, self.find.query.regex, tab.doc.eol.as_bytes());
            m.expand(&hay, 0, &repl, &mut out);
            let tab = &mut self.tabs[self.active];
            tab.view.sel = edit::replace_selection(&mut tab.doc, sel, &out, EditKind::Other);
            tab.doc.seal();
            self.after_edit(true);
        }
        self.find_step(true);
    }

    /// Matches on screen: from the count when it's done for this text.
    /// Drag and drop: the selection moved to `to` (copied, with `copy`), as one step to undo, and selected there.
    pub fn drop_text(&mut self, to: u64, copy: bool) {
        let sel = self.tab().view.sel;
        let (a, b) = (sel.start(), sel.end());
        // (onto itself: nothing)
        if sel.is_empty() || (!copy && to >= a && to <= b) || !self.editable() {
            return;
        }
        // (the text is copied: as for Duplicate, not hundreds of MB of it, which a press that slips past the drag
        // threshold in a big selection would otherwise do)
        if b - a > edit::COPY_MAX {
            self.flash(edit::TOO_MUCH_TEXT, true);
            return;
        }
        let tab = &mut self.tabs[self.active];
        let text = tab.doc.read(a, b);
        let n = text.len() as u64;
        tab.doc.seal();
        tab.doc.begin(EditKind::Other, sel);
        let at = if copy || to < a {
            if !copy {
                tab.doc.delete(a, b);
            }
            tab.doc.insert(to, &text);
            to
        } else {
            tab.doc.insert(to, &text);
            tab.doc.delete(a, b);
            to - n
        };
        let new = Sel::new(at, at + n);
        tab.doc.end(new);
        tab.doc.seal();
        tab.view.sel = new;
        self.after_edit(true);
    }

    /// The highlighted searches' matches in `[a, b)` of the tab shown (searched directly: a screenful), each with its
    /// color.
    pub fn visible_marks(&self, a: u64, b: u64) -> Vec<(u64, u64, u32)> {
        let tab = self.tab();
        let (a, b) = (a.saturating_sub(256), (b + 256).min(tab.doc.len()));
        if self.highlights.is_empty() || b <= a || b - a >= 4 << 20 {
            return Vec::new();
        }
        let bytes = tab.doc.read(a, b);
        let mut out = Vec::new();
        for (k, (_, m)) in self.highlights.iter().enumerate() {
            let color = self.theme.marks[k % self.theme.marks.len()];
            out.extend(m.matches_in(&bytes, a, 5000).into_iter().map(|(s, e)| (s, e, color)));
        }
        out
    }

    /// The find bar's Highlight (Alt+H): the search kept highlighted in every tab in a color of its own, or, when it
    /// is already, no more.
    pub fn toggle_highlight(&mut self) {
        let on = !self.highlights.iter().any(|(h, _)| *h == self.find.query);
        self.set_highlight(on);
    }

    /// View → Highlight the search / Remove the search's highlight (discussion #19; the find box's Alt+H does whichever
    /// it isn't): the find bar's search kept highlighted in every tab in a color of its own, or not any more.
    pub fn set_highlight(&mut self, on: bool) {
        let Some(m) = self.find.matcher.clone() else {
            self.flash(if on { "Type the search to highlight first." } else { "Type the highlighted search first." }, true);
            return;
        };
        let q = self.find.query.clone();
        match (on, self.highlights.iter().position(|(h, _)| *h == q)) {
            (false, Some(i)) => {
                self.highlights.remove(i);
                self.flash(format!("“{}” isn't highlighted any more", q.text), false);
            }
            (false, None) => self.flash(format!("“{}” isn't highlighted", q.text), false),
            (true, Some(_)) => self.flash(format!("“{}” is highlighted already", q.text), false),
            (true, None) => {
                self.highlights.push((q.clone(), m));
                self.flash(format!("“{}” is highlighted in every tab (Show only matching lines keeps the lines with any of them)", q.text), false);
            }
        }
        self.dirty_view = true;
    }

    pub fn visible_matches(&self, a: u64, b: u64) -> Vec<(u64, u64)> {
        let tab = self.tab();
        match &self.find.found {
            Some((v, f)) if self.find.open && *v == tab.doc.version => {
                let k = f.positions.partition_point(|p| p.1 < a);
                f.positions[k..].iter().take_while(|p| p.0 < b).copied().collect()
            }
            // (counted before the last edit, the next count under way: the screenful is searched directly meanwhile,
            // as the count's places may have moved)
            Some(_) if self.find.open => {
                let Some(m) = &self.find.matcher else { return Vec::new() };
                let (lo, hi) = self.search_range();
                let (ra, rb) = (a.saturating_sub(256).max(lo), (b + 256).min(hi));
                if rb <= ra || rb - ra >= 4 << 20 {
                    return Vec::new();
                }
                m.matches_in(&tab.doc.read(ra, rb), ra, 5000).into_iter().filter(|p| p.1 >= a && p.0 < b).collect()
            }
            _ => Vec::new(),
        }
    }

    // ---- files changed by other programs ----

    /// Looks (on another thread) whether the tabs' files changed on disk.
    pub fn check_disk(&mut self) {
        if self.disk_job.is_some() {
            return;
        }
        // (a tab whose lines are still being read is looked at once they are: reading it again now would start over)
        let asks: Vec<(u64, PathBuf)> = self
            .tabs
            .iter()
            .filter(|t| !t.busy() && t.index.is_none() && t.doc.disk.is_some())
            .filter_map(|t| t.doc.path.clone().map(|p| (t.id, p)))
            .collect();
        if asks.is_empty() {
            return;
        }
        let notify = self.disk_notify.clone().unwrap_or_else(|| self.notify.clone());
        self.disk_job = Some(Job::spawn(0, notify, move |_| {
            asks.into_iter().map(|(id, p)| (id, fileio::disk_answer(&p).flatten())).collect()
        }));
    }

    pub fn poll_disk(&mut self) -> bool {
        let Some(job) = self.disk_job.as_mut() else { return false };
        let Some(found) = job.take() else { return true };
        self.disk_job = None;
        for (id, now) in found {
            let Some(i) = self.index_of(id) else { continue };
            let tab = &mut self.tabs[i];
            let same = now == tab.doc.disk || tab.doc.disk.zip(now).is_some_and(|(old, n)| old.same(n));
            if tab.busy() || tab.index.is_some() || same || tab.seen_disk == Some(now) {
                continue;
            }
            self.disk_found = true;
            let tab = &mut self.tabs[i];
            let name = tab.title();
            if now.is_none() {
                tab.seen_disk = Some(now);
                tab.notice = Some(format!("{name} isn't there any more (moved or deleted). Saving puts it back."));
                self.dirty_view = true;
                continue;
            }
            if !tab.doc.is_dirty() {
                // read again: the same tab, the view where it was (`loaded`); a file that only grew (a log) keeps the
                // lines counted so far
                let path = tab.doc.path.clone().unwrap();
                let notify = self.notify.clone();
                // (a re-read that fails isn't tried again until the file changes again; `loaded` forgets it)
                tab.seen_disk = Some(now);
                tab.goto = None;
                tab.reload = Some(tab.view.sel.caret >= tab.doc.len() && !tab.doc.is_empty());
                let prev = tab.doc.buffer().sources().iter().find(|s| s.file_path() == Some(path.as_path())).cloned();
                tab.load = Some(Job::spawn(fileio::OPEN_STEPS, notify.clone(), move |ctx| fileio::reload(&path, notify, prev, None, ctx)));
                self.flash(format!("{name} changed on disk and was reloaded."), false);
            } else {
                tab.seen_disk = Some(now);
                tab.notice = Some(format!("{name} changed on disk, and you have unsaved changes. Saving keeps yours."));
                self.dirty_view = true;
            }
        }
        false
    }
}

/// Help → Report a problem…: GitHub's new issue page, the version and system filled in (the user sees it all, and
/// sends it, or doesn't, themselves).
/// A file standard input's text was put in (`mod::run_request`: `handed/stdin-<token>.txt`), opened as a file
/// because it was too big to read into memory.
/// What's left in the data folder's `handed` folder for over a day: text piped in (`slate -`) or to insert (`slate
/// --insert`) and `--wait` marks that
/// the Slate meant to take them never did (it was closing, the hand-over was lost, the sender was killed between the
/// write and the hand-over). Piped text can be a secret (`pass show x | slate -`), so it doesn't stay; a file an open
/// tab reads (big piped text, opened as the file it's in) is kept. Run at the start, after the session is back.
pub fn prune_handed(app: &App) {
    const DAY: u64 = 24 * 3600;
    let Ok(rd) = std::fs::read_dir(crate::settings::data_dir().join("handed")) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let ours = e.file_name().to_str().is_some_and(|n| ["stdin-", "wait-", "insert-"].iter().any(|s| n.starts_with(s)));
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() > DAY);
        let open = app.tabs.iter().any(|t| t.doc.path.as_deref() == Some(p.as_path()));
        if ours && old && !open && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

fn handed_text(p: &Path) -> bool {
    p.parent() == Some(crate::settings::data_dir().join("handed").as_path())
        && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("stdin-"))
}

pub fn report_url() -> String {
    // (`/etc/os-release` names the system: "Debian GNU/Linux 12 (bookworm)")
    let system = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string())))
        .unwrap_or_else(|| "Linux".into());
    let body = format!(
        "**What happened?**\n\n\n**What did you expect?**\n\n\n**How to make it happen, if you know:**\n1. \n\n---\n\
         Slate {} on {system} ({})\n\n\
         If Slate crashed: crash.log in Slate's settings folder (Settings → Open settings folder) helps find out why. It \
         can contain bits of the text you had open, so attach it only if that's all right.",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH
    );
    format!("https://github.com/jamesccupps/Slate/issues/new?body={}", crate::convert::url_encode(body.as_bytes()))
}

/// The language of a document, from its file's name and first bytes.
pub fn detect(path: Option<&Path>, doc: &Document) -> Lang {
    let head = doc.read(0, 4096.min(doc.len()));
    let name = path.map(|p| p.to_string_lossy().into_owned());
    Lang::detect(name.as_deref(), &head)
}

pub fn default_indent(s: &Settings) -> Indent {
    if s.use_spaces { Indent::Spaces(s.tab_size) } else { Indent::Tabs }
}

/// A search as a tab's title shows it: 30 characters at most.
fn short_query(q: &str) -> String {
    if q.chars().count() > 30 { q.chars().take(29).collect::<String>() + "…" } else { q.to_string() }
}

/// `notes.txt:120:5` from a command line: the file without the suffix, and the line and column (1 when there's
/// none). Only the name says so; whether a file of the full name is there is for the open to find out (it's that
/// file then). A name with other colons is just a name.
pub fn line_suffix(p: &Path) -> Option<(PathBuf, u64, u64)> {
    let name = p.file_name()?.to_str()?;
    let number = |s: &str| (!s.is_empty() && s.len() <= 18 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<u64>().ok()).flatten();
    let (rest, last) = name.rsplit_once(':')?;
    let last = number(last)?;
    let (base, line, col) = match rest.rsplit_once(':').and_then(|(b, l)| Some((b, number(l)?))) {
        Some((base, line)) => (base, line, last),
        None => (rest, last, 1),
    };
    if base.is_empty() {
        return None;
    }
    Some((p.with_file_name(base), line.max(1), col.max(1)))
}

fn guarded(snap: &Snapshot, f: impl FnOnce() -> TaskResult) -> TaskResult {
    let before = snap.read_errors();
    let r = f();
    if matches!(r, TaskResult::Cancelled) {
        return r;
    }
    if snap.read_errors() != before {
        return TaskResult::Failed("Part of the file couldn't be read (was it changed or removed?), so nothing was changed.".into());
    }
    if snap.changed_in_place() {
        return TaskResult::Failed("Another program changed this file while it was open, so nothing was changed. Reload it first.".into());
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_and_column_after_a_name() {
        let s = |p: &str| line_suffix(Path::new(p));
        assert_eq!(s("/no/such/notes.txt:120"), Some((PathBuf::from("/no/such/notes.txt"), 120, 1)));
        assert_eq!(s("/no/such/notes.txt:120:5"), Some((PathBuf::from("/no/such/notes.txt"), 120, 5)));
        assert_eq!(s("main.rs:7"), Some((PathBuf::from("main.rs"), 7, 1)));
        assert_eq!(s("/a/b:x:3"), Some((PathBuf::from("/a/b:x"), 3, 1)));
        for none in ["/no/such/a:b", "/a/b.txt", "/a/:12", "/a/b.txt:"] {
            assert_eq!(s(none), None, "{none}");
        }
    }
}
