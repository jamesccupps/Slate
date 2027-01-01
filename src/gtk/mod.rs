//! Slate's window on Linux (GTK 4): a menu bar, the tab strip, the find bar, the text and the status bar, around
//! the same engine, colors and editing operations as on Windows. One Slate per user session comes from GTK
//! itself: a second start hands its files to the running one (D-Bus). Background work notifies the window through
//! GLib's main loop.

mod app;
mod chrome;
mod print;
mod session;
mod spell;
mod split;
mod structure;
mod testmode;
mod view;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk4::prelude::*;
use gtk4::{cairo, gdk, gio, glib, pango};

use crate::core::document::Sel;
use crate::core::job::Notify;
use crate::core::lines::{CaseOp, LineOp};
use crate::convert::Conv;
use crate::core::text::{Encoding, Eol};
use crate::highlight::Lang;
use crate::settings::{Settings, ThemeMode};

use app::{App, Ask, Cmd};
use view::{Geom, set_color};

pub const APP_ID: &str = "io.github.jamesccupps.Slate";

/// `SLATE_TIMING=1`: how long painting and keys take, on stderr (for measuring).
struct Timing(&'static str, Instant);

impl Drop for Timing {
    fn drop(&mut self) {
        thread_local! {
            static ON: bool = std::env::var_os("SLATE_TIMING").is_some();
        }
        if ON.with(|o| *o) {
            eprintln!("{} {:.2} ms", self.0, self.1.elapsed().as_secs_f64() * 1000.0);
        }
    }
}
/// Space between the gutter (or the window's edge) and the text.
const PAD: f64 = 8.0;
const BLINK_MS: u64 = 530;
/// The caret stops blinking (shown) this long after the last key or click.
const BLINK_STOP: Duration = Duration::from_secs(10);

pub struct Ui {
    pub app: RefCell<App>,
    pub gtk_app: gtk4::Application,
    pub window: gtk4::ApplicationWindow,
    /// The `win.…` actions of the menus and shortcuts: a group inserted into the window, not the window's own, which
    /// GTK publishes on D-Bus for other programs to run.
    win_actions: gio::SimpleActionGroup,
    tabs: gtk4::DrawingArea,
    /// A tab bar for each view, one view above the other (`Split::bars`): the lower view's, on top of it (views side
    /// by side have both in `tabs`).
    tabs2: gtk4::DrawingArea,
    text: gtk4::DrawingArea,
    status: gtk4::DrawingArea,
    vbar: gtk4::Scrollbar,
    hbar: gtk4::Scrollbar,
    /// View → Split (discussion #27): the second text area and its scrollbars, in a pane beside or under the first
    /// (`area` is the one with the keyboard); and what of the split the widgets show: (one above the other, the
    /// keyboard in the second), and the first's share.
    text2: gtk4::DrawingArea,
    vbar2: gtk4::Scrollbar,
    hbar2: gtk4::Scrollbar,
    paned: gtk4::Paned,
    pane2: gtk4::Grid,
    /// The first view's pane (the find bar goes into the view with the keyboard's with a tab bar for each view).
    pane1: gtk4::Grid,
    /// Where the find bar is with a tab bar for each view: (the pane, at its foot), None in its own row (`place_find`).
    find_place: Cell<Option<(usize, bool)>>,
    /// A tab being dragged in a tab bar: its id, where the press was (x in its widget), whether it moved yet.
    tab_drag: Cell<Option<(u64, f64, bool)>>,
    /// … and where it goes, let go there: the other pane, or a half of the text, two panes opening.
    tab_drop: Cell<Option<crate::split::TabDrop>>,
    split_put: Cell<Option<(bool, bool)>>,
    split_share: Cell<f64>,
    /// The bar between the views is being dragged; the button (or a finger) went down on it (`over_bar`).
    bar_drag: Cell<bool>,
    bar_press: Cell<bool>,
    /// When the bar was last pressed (the event's time, 0: not lately), and whether that was a double-click's second.
    bar_click: Cell<(u32, bool)>,
    find_box: gtk4::Box,
    /// What holds the find bar while it's over a view (a tab bar for each view): its buttons don't keep that view from
    /// being narrower than them (they're cut off at its edge instead).
    find_scroll: gtk4::ScrolledWindow,
    /// What Enter in the find box does: its list (`crate::edit::OnEnter`).
    enter_btn: gtk4::MenuButton,
    /// The last input was a key pressed in the window (not in a menu, not a click): a command it runs came from the
    /// keyboard (`command`'s Alt+Up / Alt+Down in the find bar).
    key_in_window: Cell<bool>,
    find_entry: gtk4::Entry,
    replace_row: gtk4::Box,
    replace_entry: gtk4::Entry,
    find_count: gtk4::Label,
    case_btn: gtk4::ToggleButton,
    word_btn: gtk4::ToggleButton,
    regex_btn: gtk4::ToggleButton,
    /// Find in selection (Alt+S).
    sel_btn: gtk4::ToggleButton,
    /// Find next and previous through all open tabs (Alt+A).
    tabs_btn: gtk4::ToggleButton,
    notice: gtk4::Box,
    notice_label: gtk4::Label,
    /// The notice's Save as… button (after a save that failed).
    notice_save_as: gtk4::Button,
    status_menu: gtk4::PopoverMenu,
    /// The tab's own menu (a right-click on it) and the list of all tabs (the strip's button when they don't fit).
    tab_menu: gtk4::PopoverMenu,
    /// Format → Formatting indent, there only for JSON and XML (`Ui::sync_menu` fills it).
    format_extra: gio::Menu,
    format_extra_shown: Cell<bool>,
    im: gtk4::IMMulticontext,
    /// The press on the tab strip being handled (for the window menu, which wants the event).
    tab_event: std::cell::Cell<Option<gdk::Event>>,
    css: gtk4::CssProvider,
    /// The tab bars `tabs` has (two with a tab bar for each view side by side), and `tabs2`'s.
    strip: RefCell<Vec<chrome::TabStrip>>,
    strip2: RefCell<Vec<chrome::TabStrip>>,
    /// Each tab bar's first tab shown, when they don't all fit.
    first_tab: Cell<[usize; 2]>,
    /// What the tab strip showed when it was last asked to draw (`chrome::strip_key`).
    strip_drawn: Cell<Option<u64>>,
    hover: Cell<Option<chrome::TabPart>>,
    status_items: RefCell<Vec<(chrome::StatusItem, f64, f64)>>,
    /// The menu bar's light/dark button.
    theme_btn: gtk4::Button,
    /// The find bar's buttons whose tooltips name a command's keys: the label, the command, the app's own keys
    /// (`set_accels` names the user's, `Keymap::tip`).
    key_tips: Vec<(gtk4::Button, &'static str, &'static str, &'static str)>,
    /// JSON and XML: the path bar above the text, and the structure panel at its side; where the path bar's
    /// segments were drawn, and what's under the mouse in each.
    path_bar: gtk4::DrawingArea,
    panel: gtk4::DrawingArea,
    path_segs: RefCell<Vec<(f64, f64)>>,
    path_hover: Cell<Option<structure::PathPart>>,
    panel_hover: Cell<Option<structure::PanelPart>>,
    /// The panel's width as a drag on its edge started.
    panel_drag: Cell<Option<f64>>,
    /// A look again at the structure is due once the typing pauses.
    struct_timer: Cell<bool>,
    /// View's JSON or XML items (the structure panel and the path bar), for the language they're shown for.
    view_extra: gio::Menu,
    view_extra_for: Cell<Option<Lang>>,
    /// The menu bar's row (with the theme button), and its menus (Settings → Hide the menu bar: shown while Alt opens one).
    menu_row: gtk4::Box,
    menu_items: Rc<Vec<glib::WeakRef<gtk4::Widget>>>,
    /// Alt is down with no other key since: letting it go opens the hidden menu bar's first menu.
    alt_alone: Cell<bool>,
    /// Settings → Interface text size: the size in use (percent; 0: the desktop's), and GTK's own font as the desktop
    /// gives it (its size is scaled for GTK's parts: menus, boxes, buttons).
    ui_size: Cell<u32>,
    desktop_font: RefCell<Option<String>>,
    /// The find bar and the notice are above the status bar (Settings → Find bar → At the bottom).
    bars_bottom: Cell<bool>,
    /// Format → Language's last item: Always open .x files as … (the tab's ending and language it's for).
    lang_extra: gio::Menu,
    lang_extra_for: RefCell<Option<(String, Lang)>>,
    /// A look again at the status bar's counts is due (`App::doc_counts_now`).
    count_timer: Cell<bool>,
    /// Set while the window sets its own scrollbars and boxes (their signals then aren't the user's).
    syncing: Cell<bool>,
    scroll_acc: Cell<f64>,
    drag_origin: Cell<(f64, f64)>,
    /// A press in the text closes the find bar (Settings → Find bar → Close when you click in the text), once it's let go
    /// and no more clicks follow: the tab's id.
    close_find_on_release: Cell<Option<u64>>,
    /// … and it was let go: the bar closes when this timer comes, unless another press in the text goes on with the
    /// clicks (the tab's id).
    close_find_later: RefCell<Option<(u64, glib::SourceId)>>,
    last_input: Cell<Instant>,
    /// The caret's timer, only while it blinks: stopped once the caret has been still for `BLINK_STOP` or the window
    /// is in the background, so an idle Slate doesn't wake up twice a second (`wake_blink` starts it again).
    blink_timer: Cell<Option<glib::SourceId>>,
    polling: Cell<bool>,
    /// Whether the window's own widgets (menus, boxes) are styled dark.
    css_dark: Cell<Option<bool>>,
    /// The window may close now (the session is written).
    closing: Cell<bool>,
    /// The text was drawn once (the tabs from the session are shown: `session::restored`).
    painted: Cell<bool>,
    /// The selection last made the primary selection (tab, start, end): a new one is, once (`refresh_now`).
    primary_sel: Cell<(u64, u64, u64)>,
    /// Logging out waits while there's unsaved work the session can't keep (the session manager's cookie).
    inhibited: Cell<Option<u32>>,
    /// Questions (and Save as) open now: the window's close button doesn't start another round of them meanwhile.
    asking: Cell<u32>,
    /// File → Open recent, and the files it shows.
    recent_menu: gio::Menu,
    /// File's Close section, and whether its first item says Close this view (View → Split on).
    close_menu: gio::Menu,
    close_says_view: Cell<bool>,
    recent_shown: RefCell<Option<Vec<PathBuf>>>,
    /// Slate opens text files when they're double-clicked (Settings shows Stop opening files with Slate… then).
    is_default: Cell<bool>,
    /// The printer and its settings chosen last (File → Print).
    print_settings: RefCell<Option<gtk4::PrintSettings>>,
    /// The paper and orientation chosen in File → Page setup (while Slate runs).
    page_setup: RefCell<Option<gtk4::PageSetup>>,
    pub test: Option<Rc<testmode::Test>>,
}

thread_local! {
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

pub fn get_ui() -> Option<Rc<Ui>> {
    // (`try_with`: a GTK handler run while the thread's locals are destroyed finds no UI instead of panicking)
    UI.try_with(|u| u.borrow().clone()).ok().flatten()
}

/// After GTK's main loop the UI is taken out of `UI` and left as it is: the process ends next, and the session and
/// settings were written as the window closed. (Left in `UI`, `process::exit` dropped it with the thread's locals: the
/// window's disposal sent the text's focus `leave` to a handler whose `get_ui` found `UI` half gone, a panic inside
/// GTK's callback, so every quit before 0.18.0 ended in an abort, "Aborted (core dumped)" on a terminal. Dropped here
/// instead, GTK warns about the menus still attached to their widgets; dropping it would only cancel jobs.)
fn end_ui() {
    if let Ok(Some(ui)) = UI.try_with(|u| u.borrow_mut().take()) {
        std::mem::forget(ui);
    }
}

/// A file opened or saved goes in the desktop's recently used files too (GNOME's Recent, the file dialogs' list: what
/// Windows' jump list is there). Not in test mode.
pub fn note_recent(p: &std::path::Path) {
    if get_ui().is_some_and(|u| u.test.is_some()) {
        return;
    }
    let uri = gio::File::for_path(p).uri();
    gtk4::RecentManager::default().add_item(&uri);
}

/// The look at the open files on disk wakes the window this way: refreshed only when it found something.
fn disk_notifier() -> Notify {
    Arc::new(|| {
        glib::idle_add_once(|| {
            if let Some(ui) = get_ui() {
                ui.poll_disk();
            }
        });
    })
}

/// Background jobs wake the window through the main loop when they finish.
fn notifier() -> Notify {
    Arc::new(|| {
        glib::idle_add_once(|| {
            if let Some(ui) = get_ui() {
                ui.poll();
            }
        });
    })
}

/// SIGTERM, SIGHUP or SIGINT write the session, on the main loop. SIGTERM (the system stopping Slate) then ends it;
/// SIGHUP (the terminal it was started from closed) and SIGINT (Ctrl+C there) do too unless there's unsaved work the
/// session can't keep, which is asked about as closing the window asks.
fn stop_on_signals() {
    use std::sync::atomic::{AtomicI32, Ordering};
    static PIPE: AtomicI32 = AtomicI32::new(-1);
    extern "C" fn on_signal(signal: libc::c_int) {
        // (only what's safe in a signal handler: a write, errno kept)
        unsafe {
            let errno = *libc::__errno_location();
            let fd = PIPE.load(Ordering::Relaxed);
            if fd >= 0 {
                let b = signal as u8;
                libc::write(fd, (&b as *const u8).cast(), 1);
            }
            *libc::__errno_location() = errno;
        }
    }
    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return;
    }
    PIPE.store(fds[1], Ordering::Relaxed);
    let read_end = fds[0];
    let waiting = std::thread::Builder::new().name("slate-signals".into()).spawn(move || {
        let mut b = [0u8; 1];
        loop {
            match unsafe { libc::read(read_end, b.as_mut_ptr().cast(), 1) } {
                1 => {}
                n if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => continue,
                _ => return,
            }
            let stop = b[0] == libc::SIGTERM as u8;
            glib::MainContext::default().invoke(move || {
                if let Some(ui) = get_ui() {
                    if ui.ending() && !stop {
                        ui.window.present();
                        ui.try_quit();
                    } else {
                        ui.closing.set(true);
                        ui.gtk_app.quit();
                    }
                }
            });
        }
    });
    if waiting.is_err() {
        return;
    }
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(signal, &sa, std::ptr::null_mut());
        }
    }
}

/// Adds a line to crash.log in the data folder.
fn log_crash(what: &str) {
    let now = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    };
    crate::settings::append_crash_log(&format!("[{now}] Slate {}: {what}\n", env!("CARGO_PKG_VERSION")));
}

/// What to hand GApplication for a file named on the command line: an absolute path (GIO reads a relative
/// `notes.txt:120` as a link with the scheme "notes.txt" and drops it), and a `file://` link for a name that isn't
/// UTF-8 (GTK only takes text). Anything else (an option, a link) as it is.
fn open_arg(a: std::ffi::OsString, cwd: Option<&std::path::Path>) -> String {
    use std::os::unix::ffi::OsStrExt;
    let bytes = a.as_bytes();
    let is_link = bytes.windows(3).position(|w| w == b"://").is_some_and(|k| k > 0 && bytes[..k].iter().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(b)));
    if bytes.first() == Some(&b'-') || is_link {
        return a.to_string_lossy().into_owned();
    }
    let p = PathBuf::from(&a);
    let abs = match cwd {
        Some(d) if p.is_relative() => d.join(&p),
        _ => p,
    };
    match abs.to_str() {
        Some(s) => s.to_string(),
        None => {
            let mut link = String::from("file://");
            for &b in abs.as_os_str().as_bytes() {
                if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                    link.push(b as char);
                } else {
                    link.push_str(&format!("%{b:02X}"));
                }
            }
            link
        }
    }
}

/// The folder relative names on the command line are in, as the shell shows it: `$PWD` when that's this folder (through
/// a symbolic link, say), as GLib takes it too; the physical one otherwise.
fn shell_dir() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    if let Some(pwd) = std::env::var_os("PWD").map(PathBuf::from).filter(|p| p.is_absolute()) {
        if let (Ok(a), Ok(b)) = (std::fs::metadata(&pwd), std::fs::metadata(".")) {
            if a.dev() == b.dev() && a.ino() == b.ino() {
                return Some(pwd);
            }
        }
    }
    std::env::current_dir().ok()
}

/// Startup steps and when they were done, for `print:startup` in test mode (as Windows' `ui::mark`).
static MARKS: std::sync::Mutex<Vec<(&'static str, Instant)>> = std::sync::Mutex::new(Vec::new());

pub fn mark(what: &'static str) {
    if let Ok(mut m) = MARKS.lock() {
        m.push((what, Instant::now()));
    }
}

/// The startup marks so far, as milliseconds since the process started (the kernel counts that in clock ticks, so
/// all of them are off by the same few milliseconds).
pub fn marks() -> Vec<(&'static str, f64)> {
    let now = Instant::now();
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    // (the fields after the name in brackets; the start time is the 22nd field)
    let start = stat.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(19)?.parse::<f64>().ok());
    let up = std::fs::read_to_string("/proc/uptime").ok().and_then(|u| u.split_whitespace().next()?.parse::<f64>().ok());
    let tick = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let age = match (start, up) {
        (Some(s), Some(u)) => (u - s / tick) * 1000.0,
        _ => 0.0,
    };
    let marks = MARKS.lock().map(|m| m.clone()).unwrap_or_default();
    marks.into_iter().map(|(w, t)| (w, age - (now - t).as_secs_f64() * 1000.0)).collect()
}

pub fn run(args: Vec<std::ffi::OsString>) -> i32 {
    mark("run");
    if args.first().is_some_and(|a| a == "--test") {
        let args: Vec<String> = args[1..].iter().map(|a| a.to_string_lossy().into_owned()).collect();
        return testmode::run(&args);
    }
    // `--` ends the switches: what's after it are files, also names that start with "-" (made `./-name`)
    let (mut args, files_after): (Vec<std::ffi::OsString>, Vec<std::ffi::OsString>) = match args.iter().position(|a| a == "--") {
        Some(i) => {
            let mut before = args;
            let after = before.split_off(i);
            let after = after[1..].iter().map(|a| if a.to_string_lossy().starts_with('-') { std::path::Path::new(".").join(a).into_os_string() } else { a.clone() }).collect();
            (before, after)
        }
        None => (args, Vec::new()),
    };
    let mut lossy: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    if lossy.iter().any(|a| a == "--version" || a == "-V") {
        print!("{}", crate::cli::version_text());
        return 0;
    }
    if lossy.iter().any(|a| a == "--help" || a == "-h") {
        print!("{}", crate::cli::help_text());
        return 0;
    }
    // `--insert <file>` / `--insert -`: read here, by this start (the window never waits for a slow drive or a pipe),
    // the text handed to the Slate running (`run_request`); what's wrong is said on the terminal.
    let insert = match crate::cli::find_insert(&lossy) {
        Ok(None) => None,
        Ok(Some(i)) => {
            lossy.drain(i..i + 2);
            let file = args.drain(i..i + 2).nth(1).filter(|f| f != "-").map(PathBuf::from);
            match crate::cli::read_insert(file.as_deref()) {
                Ok(text) => Some(text),
                Err(e) => {
                    eprintln!("slate: {e}");
                    return 1;
                }
            }
        }
        Err(e) => {
            eprintln!("slate: {e}");
            return 2;
        }
    };
    // (GApplication's own switches stay usable; any other is said, not passed on: GApplication would end with its own
    // "Unknown option" and help that doesn't list Slate's)
    let known = ["--read-only", "--wait", "--gapplication-service", "--help-gapplication"];
    if let Some(a) = crate::cli::unknown_switch(&lossy, &known) {
        eprintln!("slate: there's no switch {a} (slate --help lists them; -- before a file named like one)");
        return 2;
    }
    std::panic::set_hook(Box::new(|info| log_crash(&info.to_string())));
    crate::settings::make_data_dir();
    args.extend(files_after);
    // `--read-only`, `--wait` and `-` (standard input): `run_request`
    let mut flag = |f: &str| args.iter().position(|a| a == f).map(|i| args.remove(i)).is_some();
    let (read_only, wait, stdin) = (flag("--read-only"), flag("--wait"), flag("-"));
    let application = gtk4::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::HANDLES_OPEN).build();
    // (logging out: the session manager asks, `query-end`)
    application.set_register_session(true);
    application.connect_activate(|a| {
        let ui = window(a, None);
        ui.window.present();
    });
    application.connect_open(|a, files, hint| {
        let ui = window(a, None);
        let paths: Vec<PathBuf> = files.iter().filter_map(|f| f.path()).collect();
        ui.with(|app| app.open_hinted(&paths, hint));
        ui.window.present();
    });
    application.connect_query_end(|_| {
        if let Some(ui) = get_ui() {
            ui.ending();
        }
    });
    if read_only || wait || stdin || insert.is_some() {
        let code = run_request(&application, args, read_only, wait, stdin, insert.as_deref());
        // (a GApplication that registered on D-Bus without running says on the terminal, when it's dropped, that it
        // didn't unregister: every `git commit` with `core.editor "slate --wait"` showed it. The process ends now
        // anyway, and the bus lets its connection go then.)
        std::mem::forget(application);
        return code;
    }
    let cwd = shell_dir();
    let argv: Vec<String> = std::iter::once("slate".to_string()).chain(args.into_iter().map(|a| open_arg(a, cwd.as_deref()))).collect();
    let code = if application.run_with_args(&argv) == glib::ExitCode::SUCCESS { 0 } else { 1 };
    end_ui();
    code
}

/// Whether a D-Bus name has an owner on the session bus (Slate's application id: a Slate runs).
fn name_has_owner(name: &str) -> bool {
    let Ok(c) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else { return false };
    c.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        Some(&(name,).to_variant()),
        Some(glib::VariantTy::new("(b)").unwrap()),
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    )
    .ok()
    .and_then(|v| v.get::<(bool,)>())
    .is_some_and(|(b,)| b)
}

/// `slate --insert`: the text read (`cli::read_insert`) in the data folder's `handed` folder as `insert-<token>.txt`
/// (its owner's only), for the Slate running to take (`insert=<token>` in the hint: `App::open_hinted`).
pub(crate) fn insert_to_file(text: &[u8], token: &str) -> Option<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let handed = crate::settings::make_data_dir().join("handed");
    let _ = std::fs::create_dir_all(&handed);
    let p = handed.join(format!("insert-{token}.txt"));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p).ok()?;
    let written = f.write_all(text);
    drop(f);
    if written.is_err() {
        let _ = std::fs::remove_file(&p);
        return None;
    }
    Some(p)
}

/// A hand-over's token: `<pid>-<time>` (digits and `-` only, so nothing that names a file outside `handed`).
pub(crate) fn handed_token() -> String {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{}-{stamp}", std::process::id())
}

/// `slate --read-only`, `--wait`, `-`, `--insert`: the files go to the Slate running with what else was asked as the
/// open's hint (`slate:read-only;wait=<token>;text=<token>;insert=<token>;`, see `App::open_hinted`); standard input's
/// text and `--insert`'s in files in the data folder's `handed` folder, which that Slate reads and deletes. `--wait`
/// starts a Slate first when none runs (so closing the tabs, not the whole window, ends the wait) and returns once the
/// wait file is gone (their tabs are closed) or no Slate runs any more. When none runs (and none could be started),
/// this one is the Slate (`--insert`'s text then in a new tab: `insert-tab=<token>`).
fn run_request(
    application: &gtk4::Application,
    args: Vec<std::ffi::OsString>,
    read_only: bool,
    wait: bool,
    stdin: bool,
    insert: Option<&[u8]>,
) -> i32 {
    let cwd = shell_dir();
    let mut files: Vec<gio::File> = args
        .iter()
        .filter(|a| !a.to_string_lossy().starts_with("--"))
        .map(|a| {
            let p = PathBuf::from(a);
            gio::File::for_path(match &cwd {
                Some(d) if p.is_relative() => d.join(p),
                _ => p,
            })
        })
        .collect();
    let handed = crate::settings::make_data_dir().join("handed");
    let _ = std::fs::create_dir_all(&handed);
    let token = handed_token();
    let mut hint = String::from("slate:");
    if read_only {
        hint.push_str("read-only;");
    }
    if stdin {
        let p = handed.join(format!("stdin-{token}.txt"));
        // (its owner's only: what's piped in may be a secret, `pass show x | slate -`; streamed into it, never held
        // whole in memory here, however much comes)
        use std::os::unix::fs::OpenOptionsExt;
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&p)
            .and_then(|mut f| std::io::copy(&mut std::io::stdin().lock(), &mut f).map(|_| ()));
        if written.is_ok() {
            files.push(gio::File::for_path(&p));
            hint.push_str(&format!("text={token};"));
        }
    }
    if let Some(text) = insert {
        let Some(p) = insert_to_file(text, &token) else {
            eprintln!("slate: can't insert the text: {} can't be written to", handed.display());
            return 1;
        };
        files.push(gio::File::for_path(&p));
        hint.push_str(&format!("insert={token};"));
    }
    let wait_file = handed.join(format!("wait-{token}"));
    let waiting = wait && std::fs::write(&wait_file, b"").is_ok();
    if waiting {
        hint.push_str(&format!("wait={token};"));
        if !name_has_owner(APP_ID) {
            // No Slate runs: one is started (without these), and they go to it once it's there.
            let started = std::env::current_exe().ok().is_some_and(|exe| {
                std::process::Command::new(exe)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .is_ok()
            });
            let until = Instant::now() + Duration::from_secs(20);
            while started && !name_has_owner(APP_ID) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100));
            }
            // (a Slate just started: `--insert`'s text in a new tab, never in a tab its session brought back)
            hint = hint.replace(&format!("insert={token};"), &format!("insert-tab={token};"));
        }
    }
    if application.register(gio::Cancellable::NONE).is_err() {
        return 1;
    }
    if application.is_remote() {
        application.open(&files, &hint);
        if let Some(c) = application.dbus_connection() {
            let _ = c.flush_sync(gio::Cancellable::NONE);
        }
        if waiting {
            while wait_file.exists() && name_has_owner(APP_ID) {
                std::thread::sleep(Duration::from_millis(250));
            }
            let _ = std::fs::remove_file(&wait_file);
        }
        return 0;
    }
    // This one is the Slate: it opens them itself (nothing to wait for but its own window), `--insert`'s text in a
    // new tab (never in a tab last time's session brings back, at a place nobody was looking).
    let _ = std::fs::remove_file(&wait_file);
    let hint = hint.replace(&format!("wait={token};"), "");
    let hint = hint.replace(&format!("insert={token};"), &format!("insert-tab={token};"));
    application.open(&files, &hint);
    let code = if application.run_with_args(&["slate"]) == glib::ExitCode::SUCCESS { 0 } else { 1 };
    end_ui();
    code
}

/// GTK doesn't keep a native dialog alive while it's shown: dropped when the function showing it returns, its file
/// chooser was taken down at once (GTK 4.8 then said "The folder contents could not be displayed"). The response
/// handler holds this reference and lets it go once the dialog is answered.
#[allow(deprecated)]
/// File → Show in folder: the file manager shows the file selected in its folder (the FileManager1 D-Bus
/// interface, which Files, Dolphin, Nemo, Caja and PCManFM have), else the folder is opened.
fn reveal_file(path: &std::path::Path) {
    let uri = gio::File::for_path(path).uri().to_string();
    let folder = path.parent().map(|p| gio::File::for_path(p).uri().to_string());
    gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |bus| {
        let fallback = move || {
            if let Some(f) = folder {
                let _ = gio::AppInfo::launch_default_for_uri(&f, gio::AppLaunchContext::NONE);
            }
        };
        let Ok(bus) = bus else { return fallback() };
        bus.call(
            Some("org.freedesktop.FileManager1"),
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1",
            "ShowItems",
            Some(&(vec![uri], "").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
            move |r| {
                if r.is_err() {
                    fallback();
                }
            },
        );
    });
}

fn keep_until_answered(chooser: &gtk4::FileChooserNative) -> RefCell<Option<gtk4::FileChooserNative>> {
    RefCell::new(Some(chooser.clone()))
}

/// Makes Slate the default app for the file types its desktop file lists (text/plain, application/json...): GIO
/// writes them to the user's `~/.config/mimeapps.list`, which file managers read. Linux lets an app do this itself;
/// on Windows the user has to pick Slate in Default apps.
fn make_default() -> Result<usize, String> {
    let id = format!("{APP_ID}.desktop");
    let Some(info) = gio::AppInfo::all().into_iter().find(|i| i.id().is_some_and(|s| s == id)) else {
        return Err("Slate isn't installed from its package (the .deb), so the system doesn't know it yet.".into());
    };
    let types = info.supported_types();
    let mut done = 0;
    for t in &types {
        if info.set_as_default_for_type(t).is_ok() {
            done += 1;
        }
    }
    if done == 0 && !types.is_empty() {
        return Err("The default apps couldn't be changed (~/.config/mimeapps.list).".into());
    }
    Ok(done)
}

/// Whether Slate is what opens text files when they're double-clicked.
fn slate_is_default() -> bool {
    let id = format!("{APP_ID}.desktop");
    gio::AppInfo::default_for_type("text/plain", false).and_then(|d| d.id()).is_some_and(|d| d == id)
}

/// Settings → Stop opening files with Slate…: the kinds of files Slate is the default for go back to the system's own
/// choice. Only Slate's entries go from `~/.config/mimeapps.list` (what `make_default` wrote): choices made for other
/// apps stay (GIO's `reset_type_associations` would forget those too).
fn stop_default() -> Result<usize, String> {
    let id = format!("{APP_ID}.desktop");
    let Some(info) = gio::AppInfo::all().into_iter().find(|i| i.id().is_some_and(|s| s == id)) else {
        return Err("Slate isn't installed from its package (the .deb), so it isn't opening any files.".into());
    };
    let path = glib::user_config_dir().join("mimeapps.list");
    let kf = glib::KeyFile::new();
    if kf.load_from_file(&path, glib::KeyFileFlags::KEEP_COMMENTS | glib::KeyFileFlags::KEEP_TRANSLATIONS).is_err() {
        // (no list: nothing was set up)
        return Ok(0);
    }
    let mut n = 0;
    for t in info.supported_types() {
        for group in ["Default Applications", "Added Associations"] {
            let Ok(list) = kf.string_list(group, &t) else { continue };
            let kept: Vec<String> = list.iter().map(|s| s.to_string()).filter(|s| *s != id).collect();
            if kept.len() == list.len() {
                continue;
            }
            if group == "Default Applications" {
                n += 1;
            }
            if kept.is_empty() {
                let _ = kf.remove_key(group, &t);
            } else {
                // (a list as mimeapps.list has them: `a.desktop;b.desktop;`)
                kf.set_string(group, &t, &format!("{};", kept.join(";")));
            }
        }
    }
    if n > 0 {
        kf.save_to_file(&path).map_err(|e| format!("The default apps couldn't be changed ({}): {e}", path.display()))?;
    }
    Ok(n)
}

/// Whether the desktop asks for dark: GNOME's color scheme, GTK's own setting, or a dark GTK theme (Raspberry Pi
/// OS's PiXnoir).
fn system_dark() -> bool {
    if let Some(dark) = PORTAL_DARK.with(|p| p.get()) {
        return dark;
    }
    if let Some(src) = gio::SettingsSchemaSource::default() {
        if let Some(schema) = src.lookup("org.gnome.desktop.interface", true) {
            if schema.has_key("color-scheme") {
                let s = gio::Settings::new("org.gnome.desktop.interface");
                match s.string("color-scheme").as_str() {
                    "prefer-dark" => return true,
                    "prefer-light" => return false,
                    // GNOME's own Light style is "default" (no preference): light there, unless its GTK theme is a
                    // dark one. (Going on to GTK's prefer-dark below, read once at the start, kept Slate dark after
                    // GNOME went from Dark back to Light.)
                    _ if on_gnome() => return gtk4::Settings::default().is_some_and(|gs| dark_theme_name(&gs)),
                    _ => {}
                }
            }
        }
    }
    let Some(gs) = gtk4::Settings::default() else { return false };
    thread_local! {
        /// GTK's prefer-dark setting as the desktop gave it: Slate sets it itself afterwards (for its own menus and
        /// boxes), so reading it again would only give Slate's own choice back.
        static DESKTOP_PREFERS_DARK: Cell<Option<bool>> = const { Cell::new(None) };
    }
    let prefers = DESKTOP_PREFERS_DARK.with(|c| {
        let v = c.get().unwrap_or_else(|| gs.is_gtk_application_prefer_dark_theme());
        c.set(Some(v));
        v
    });
    prefers || dark_theme_name(&gs)
}

/// A dark GTK theme (Adwaita-dark, Yaru-dark, Raspberry Pi OS's PiXnoir, HighContrastInverse).
fn dark_theme_name(gs: &gtk4::Settings) -> bool {
    gs.gtk_theme_name().is_some_and(|n| {
        let n = n.to_ascii_lowercase();
        n.contains("dark") || n.contains("noir") || n.contains("inverse")
    })
}

/// Running on GNOME (Ubuntu's says "ubuntu:GNOME").
fn on_gnome() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|x| x.eq_ignore_ascii_case("GNOME")))
}

/// Whether the desktop asks for high contrast: the desktop portal's contrast (KDE and others), GNOME's
/// accessibility switch (Settings → Accessibility → High contrast), or a high-contrast GTK theme.
fn system_high_contrast() -> bool {
    if PORTAL_HC.with(|p| p.get()) == Some(true) {
        return true;
    }
    if let Some(schema) = gio::SettingsSchemaSource::default().and_then(|s| s.lookup("org.gnome.desktop.a11y.interface", true)) {
        if schema.has_key("high-contrast") && gio::Settings::new("org.gnome.desktop.a11y.interface").boolean("high-contrast") {
            return true;
        }
    }
    gtk4::Settings::default().and_then(|gs| gs.gtk_theme_name()).is_some_and(|n| n.to_ascii_lowercase().contains("highcontrast"))
}

/// The text's style for the settings, at `look`'s word wrap and zoom (a view of the split's own, or the settings').
fn make_style(pango: &pango::Context, s: &Settings, look: crate::split::Look) -> view::Style {
    let mut style = view::Style::new(pango, &s.font, (s.font_size * look.zoom) as f64, s.tab_size, look.wrap, s.line_numbers);
    style.show_whitespace = s.show_whitespace;
    style.thumb_by_text = s.thumb_by_text;
    style.look = look;
    style
}

/// The styles drawn with (`style` the view with the keyboard's, `style2` View → Split's other view's) made for those
/// views' word wrap and zoom (issue #32), as on Windows (`ui::app::App::styles_follow`): the views changing places (F6)
/// swap them; a split made, or ended, with one look for all copies or drops the other's; anything else (or `remake`:
/// the font changed) makes them again, and every view is laid out again. Nothing happens when nothing changed.
fn styles_follow(a: &mut App, pango: &pango::Context, remake: bool) {
    let (k, o) = (a.look(false), a.split.map(|s| s.look(true)));
    let had = (a.style.look, a.style2.as_ref().map(|s| s.look));
    if !remake {
        if had == (k, o) {
            return;
        }
        if let (Some(s2), Some(o)) = (a.style2.as_mut(), o) {
            if had == (o, Some(k)) {
                std::mem::swap(&mut a.style, s2);
                return;
            }
        }
        // (one look for all, before and after: the other view's style comes or goes, nothing laid out changes)
        if had.0 == k && had.1.is_none_or(|l| l == k) && o.is_none_or(|l| l == k) {
            a.style2 = o.map(|_| a.style.clone());
            return;
        }
    }
    let old2 = a.style2.take().filter(|_| !remake);
    if remake || a.style.look != k {
        a.style = match old2.as_ref().filter(|s| s.look == k) {
            Some(s) => s.clone(),
            None => make_style(pango, &a.settings, k),
        };
    }
    a.style2 = match (o, old2) {
        (None, _) => None,
        (Some(o), Some(s)) if s.look == o => Some(s),
        (Some(o), _) if a.style.look == o => Some(a.style.clone()),
        (Some(o), _) => Some(make_style(pango, &a.settings, o)),
    };
    for t in &mut a.tabs {
        t.clear_caches();
    }
    a.dirty_view = true;
}

fn hex(argb: u32) -> String {
    format!("#{:06x}", argb & 0xFF_FFFF)
}

fn icon_button(icon: &str, tip: &str) -> gtk4::Button {
    let b = gtk4::Button::from_icon_name(icon);
    b.set_tooltip_text(Some(tip));
    b.add_css_class("flat");
    b
}

fn text_toggle(label: &str, tip: &str) -> gtk4::ToggleButton {
    let b = gtk4::ToggleButton::with_label(label);
    b.set_tooltip_text(Some(tip));
    b.add_css_class("flat");
    b
}

/// Builds the window (once: a second start's files come to it through `open`).
pub fn window(application: &gtk4::Application, test: Option<Rc<testmode::Test>>) -> Rc<Ui> {
    if let Some(ui) = get_ui() {
        return ui;
    }
    mark("app");
    let settings = Settings::load();
    crate::highlight::set_user_langs(&settings.languages);
    let (w, h, maximized) = match settings.window {
        Some(p) => (p.w.max(400), p.h.max(300), p.maximized),
        None => (1000, 700, false),
    };
    let window = gtk4::ApplicationWindow::builder().application(application).title("Slate").default_width(w).default_height(h).build();
    if maximized {
        window.maximize();
    }
    window.set_icon_name(Some(APP_ID));

    let text = gtk4::DrawingArea::new();
    text.set_hexpand(true);
    text.set_vexpand(true);
    text.set_focusable(true);
    text.set_cursor_from_name(Some("text"));
    let tabs = gtk4::DrawingArea::new();
    tabs.set_content_height(chrome::TAB_H as i32);
    let status = gtk4::DrawingArea::new();
    status.set_content_height(chrome::STATUS_H as i32);
    let vbar = gtk4::Scrollbar::new(gtk4::Orientation::Vertical, Some(&gtk4::Adjustment::new(0.0, 0.0, 1.0, 1.0, 1.0, 1.0)));
    let hbar = gtk4::Scrollbar::new(gtk4::Orientation::Horizontal, Some(&gtk4::Adjustment::new(0.0, 0.0, 1.0, 1.0, 1.0, 1.0)));
    // View → Split: a second text area with its own scrollbars, in a pane hidden until the split is on
    let text2 = gtk4::DrawingArea::new();
    text2.set_hexpand(true);
    text2.set_vexpand(true);
    text2.set_focusable(true);
    text2.set_cursor_from_name(Some("text"));
    let vbar2 = gtk4::Scrollbar::new(gtk4::Orientation::Vertical, Some(&gtk4::Adjustment::new(0.0, 0.0, 1.0, 1.0, 1.0, 1.0)));
    let hbar2 = gtk4::Scrollbar::new(gtk4::Orientation::Horizontal, Some(&gtk4::Adjustment::new(0.0, 0.0, 1.0, 1.0, 1.0, 1.0)));
    let pane_of = |t: &gtk4::DrawingArea, v: &gtk4::Scrollbar, h: &gtk4::Scrollbar| {
        let g = gtk4::Grid::new();
        g.attach(t, 0, 0, 1, 1);
        g.attach(v, 1, 0, 1, 1);
        g.attach(h, 0, 1, 1, 1);
        g
    };
    let pane1 = pane_of(&text, &vbar, &hbar);
    let pane2 = pane_of(&text2, &vbar2, &hbar2);
    pane2.set_visible(false);
    // (a tab bar for each view, one view above the other: the lower view's on top of it)
    let tabs2 = gtk4::DrawingArea::new();
    tabs2.set_content_height(chrome::TAB_H as i32);
    tabs2.set_visible(false);
    pane2.attach(&tabs2, 0, -2, 2, 1);
    let paned = gtk4::Paned::new(gtk4::Orientation::Horizontal);
    paned.set_start_child(Some(&pane1));
    paned.set_end_child(Some(&pane2));
    paned.set_shrink_start_child(false);
    paned.set_shrink_end_child(false);
    paned.set_wide_handle(true);
    paned.set_hexpand(true);
    paned.set_vexpand(true);

    // the find bar
    let find_entry = gtk4::Entry::builder().placeholder_text("Find").hexpand(true).build();
    let case_btn = text_toggle("Aa", "Match case (Alt+C)");
    let word_btn = text_toggle("ab", "Whole word (Alt+W)");
    let regex_btn = text_toggle(".*", "Regular expression (Alt+R)");
    let sel_btn = gtk4::ToggleButton::new();
    sel_btn.set_icon_name("edit-select-all-symbolic");
    sel_btn.set_tooltip_text(Some("Find in selection (Alt+S)"));
    sel_btn.add_css_class("flat");
    let tabs_btn = gtk4::ToggleButton::new();
    tabs_btn.set_icon_name("view-paged-symbolic");
    tabs_btn.set_tooltip_text(Some("Find next and previous go through all open tabs (Alt+A)"));
    tabs_btn.add_css_class("flat");
    // what Enter in the find box does (discussion #19): a list; Alt+Down in the box opens it too
    let enter_btn = gtk4::MenuButton::new();
    enter_btn.set_label(crate::edit::OnEnter::Next.label());
    enter_btn.set_tooltip_text(Some("What Enter does in the find box (Alt+Down)"));
    enter_btn.set_menu_model(Some(&enter_menu()));
    let marks_btn = icon_button("document-edit-symbolic", "Highlight this search in every tab, in a color of its own (Alt+H; again: take it away)");
    let find_count = gtk4::Label::new(None);
    find_count.add_css_class("dim-label");
    let prev = icon_button("go-up-symbolic", "Previous match (Shift+F3)");
    let next = icon_button("go-down-symbolic", "Next match (F3)");
    let close_find = icon_button("window-close-symbolic", "Close (Esc)");
    let find_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    for w in [find_entry.upcast_ref::<gtk4::Widget>(), case_btn.upcast_ref(), word_btn.upcast_ref(), regex_btn.upcast_ref(), sel_btn.upcast_ref(), tabs_btn.upcast_ref(), find_count.upcast_ref(), enter_btn.upcast_ref(), prev.upcast_ref(), next.upcast_ref(), marks_btn.upcast_ref(), close_find.upcast_ref()] {
        find_row.append(w);
    }
    let replace_entry = gtk4::Entry::builder().placeholder_text("Replace with").hexpand(true).build();
    let replace_one = gtk4::Button::with_label("Replace");
    let replace_all = gtk4::Button::with_label("Replace all");
    let replace_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    replace_row.append(&replace_entry);
    replace_row.append(&replace_one);
    replace_row.append(&replace_all);
    let find_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    find_box.add_css_class("slate-bar");
    find_box.append(&find_row);
    find_box.append(&replace_row);
    find_box.set_visible(false);
    // (a find bar over a narrow view, with a tab bar for each view: the boxes keep room for a few words, the buttons
    // after them cut off at the view's edge if it comes to that)
    find_entry.set_width_chars(10);
    replace_entry.set_width_chars(10);
    let find_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::External)
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_height(true)
        .build();
    find_box.bind_property("visible", &find_scroll, "visible").sync_create().build();

    // a notice above the text
    let notice_label = gtk4::Label::new(None);
    notice_label.set_wrap(true);
    notice_label.set_xalign(0.0);
    notice_label.set_hexpand(true);
    let notice_close = icon_button("window-close-symbolic", "Dismiss");
    let notice_save_as = gtk4::Button::with_label("Save as…");
    notice_save_as.set_visible(false);
    let notice = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    notice.add_css_class("slate-notice");
    notice.append(&notice_label);
    notice.append(&notice_save_as);
    notice.append(&notice_close);
    notice.set_visible(false);

    let recent_menu = gio::Menu::new();
    let format_extra = gio::Menu::new();
    let view_extra = gio::Menu::new();
    let lang_extra = gio::Menu::new();
    // (File → Close tab, which says Close this view while the split is on: `sync_menu`)
    let close_menu = section(&[
        ("Close tab", "close-tab"),
        ("Close other tabs", "close-others"),
        ("Close saved tabs", "close-saved"),
        ("Close all tabs", "close-all"),
    ]);
    let menubar = gtk4::PopoverMenuBar::from_model(Some(&menu_model(
        &recent_menu,
        &close_menu,
        &format_extra,
        &view_extra,
        &lang_extra,
        &mono_families(&text.pango_context(), &settings.font),
    )));
    // A menu bar item clicked kept the keyboard once its menu closed (typing went nowhere, as Ctrl+N's new tab
    // showed): as on Windows, the keyboard stays in the text, and the menus open in popovers of their own.
    let mut items = Vec::new();
    let mut item = menubar.first_child();
    while let Some(w) = item {
        w.set_focusable(false);
        item = w.next_sibling();
        items.push(w);
    }
    menus_beside(&window, &items);
    let path_bar = gtk4::DrawingArea::new();
    path_bar.set_content_height(structure::PATH_H as i32);
    path_bar.set_hexpand(true);
    path_bar.set_visible(false);
    let panel = gtk4::DrawingArea::new();
    panel.set_vexpand(true);
    panel.set_visible(false);
    let middle = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    middle.append(&paned);
    middle.append(&panel);
    // the light/dark switch at the menu bar's end, as on Windows (Settings → Theme has the system setting too)
    let theme_btn = gtk4::Button::from_icon_name("weather-clear-night-symbolic");
    theme_btn.add_css_class("flat");
    theme_btn.add_css_class("slate-theme");
    theme_btn.set_focusable(false);
    theme_btn.set_valign(gtk4::Align::Center);
    let menu_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    menu_row.add_css_class("slate-menurow");
    menubar.set_hexpand(true);
    menu_row.append(&menubar);
    menu_row.append(&theme_btn);
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    root.append(&menu_row);
    menu_row.set_visible(!settings.hide_menu_bar);
    // Tabs in the title bar (the setting as Slate starts): the strip and the desktop's own window buttons are the
    // window's title bar, which GTK draws; else the strip goes under the menu bar.
    if settings.tabs_in_title_bar {
        let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        bar.add_css_class("slate-titlebar");
        tabs.set_hexpand(true);
        bar.append(&tabs);
        bar.append(&gtk4::WindowControls::new(gtk4::PackType::End));
        window.set_titlebar(Some(&bar));
    } else {
        root.append(&tabs);
    }
    root.append(&find_box);
    root.append(&notice);
    root.append(&path_bar);
    root.append(&middle);
    root.append(&status);
    window.set_child(Some(&root));

    let status_menu = gtk4::PopoverMenu::from_model(None::<&gio::MenuModel>);
    status_menu.set_parent(&status);
    status_menu.set_has_arrow(false);
    let tab_menu = gtk4::PopoverMenu::from_model(None::<&gio::MenuModel>);
    tab_menu.set_parent(&tabs);
    tab_menu.set_has_arrow(false);

    let im = gtk4::IMMulticontext::new();
    let css = gtk4::CssProvider::new();
    css.connect_parsing_error(|_, section, err| eprintln!("css: {} at {}", err, section.to_str()));
    #[allow(deprecated)]
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(&display, &css, gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    let style = make_style(&text.pango_context(), &settings, crate::split::Look::of(&settings));
    let mut app = App::new(settings, style, notifier(), system_dark());
    app.system_hc = system_high_contrast();
    if app.system_hc {
        app.apply_theme();
    }
    app.disk_notify = Some(disk_notifier());
    session::restore(&mut app, test.is_none());
    if test.is_none() {
        app::prune_handed(&app);
    }
    if app.tabs.is_empty() {
        app.new_untitled();
    }

    let ui = Rc::new(Ui {
        app: RefCell::new(app),
        gtk_app: application.clone(),
        window,
        win_actions: gio::SimpleActionGroup::new(),
        tabs,
        text,
        status,
        vbar,
        hbar,
        text2,
        vbar2,
        hbar2,
        paned,
        pane2,
        tabs2,
        pane1: pane1.clone(),
        find_place: Cell::new(None),
        tab_drag: Cell::new(None),
        tab_drop: Cell::new(None),
        split_put: Cell::new(None),
        split_share: Cell::new(0.5),
        bar_drag: Cell::new(false),
        bar_press: Cell::new(false),
        bar_click: Cell::new((0, false)),
        find_box,
        find_scroll,
        enter_btn: enter_btn.clone(),
        key_in_window: Cell::new(false),
        find_entry,
        replace_row,
        replace_entry,
        find_count,
        case_btn,
        word_btn,
        regex_btn,
        sel_btn,
        tabs_btn,
        notice,
        notice_label,
        notice_save_as,
        status_menu,
        tab_menu,
        format_extra,
        format_extra_shown: Cell::new(false),
        im,
        tab_event: std::cell::Cell::new(None),
        css,
        strip: RefCell::new(Vec::new()),
        strip2: RefCell::new(Vec::new()),
        first_tab: Cell::new([0, 0]),
        strip_drawn: Cell::new(None),
        hover: Cell::new(None),
        status_items: RefCell::new(Vec::new()),
        theme_btn: theme_btn.clone(),
        key_tips: vec![
            (prev.clone(), "Previous match", "find-prev", "Shift+F3"),
            (next.clone(), "Next match", "find-next", "F3"),
        ],
        count_timer: Cell::new(false),
        path_bar: path_bar.clone(),
        panel: panel.clone(),
        path_segs: RefCell::new(Vec::new()),
        path_hover: Cell::new(None),
        panel_hover: Cell::new(None),
        panel_drag: Cell::new(None),
        struct_timer: Cell::new(false),
        view_extra: view_extra.clone(),
        view_extra_for: Cell::new(None),
        menu_row: menu_row.clone(),
        menu_items: Rc::new(items.iter().map(|w| w.downgrade()).collect()),
        alt_alone: Cell::new(false),
        ui_size: Cell::new(0),
        desktop_font: RefCell::new(None),
        bars_bottom: Cell::new(false),
        lang_extra: lang_extra.clone(),
        lang_extra_for: RefCell::new(None),
        syncing: Cell::new(false),
        scroll_acc: Cell::new(0.0),
        drag_origin: Cell::new((0.0, 0.0)),
        close_find_on_release: Cell::new(None),
        close_find_later: RefCell::new(None),
        last_input: Cell::new(Instant::now()),
        blink_timer: Cell::new(None),
        polling: Cell::new(false),
        css_dark: Cell::new(None),
        closing: Cell::new(false),
        painted: Cell::new(false),
        primary_sel: Cell::new((0, 0, 0)),
        inhibited: Cell::new(None),
        asking: Cell::new(0),
        recent_menu,
        close_menu,
        close_says_view: Cell::new(false),
        recent_shown: RefCell::new(None),
        is_default: Cell::new(test.is_none() && slate_is_default()),
        print_settings: RefCell::new(None),
        page_setup: RefCell::new(None),
        test,
    });
    UI.with(|u| *u.borrow_mut() = Some(ui.clone()));
    connect(&ui, &prev, &next, &marks_btn, &close_find, &replace_one, &replace_all, &notice_close);
    actions(&ui);
    hidden_menu_keys(&ui);
    refused_submenus(&ui);
    menus_close_quietly(&ui);
    // timers: the caret (while it blinks), files changed by other programs, the session
    ui.wake_blink();
    glib::timeout_add_local(Duration::from_secs(2), || {
        if let Some(ui) = get_ui() {
            // (and a message shown long enough makes way for the caret's place again: the window is refreshed only
            // then, so an idle Slate doesn't redraw every 2 s; nothing shows while minimized: no disk checks then, the
            // first one comes within 2 s of coming back)
            let minimized = ui
                .window
                .surface()
                .and_then(|s| s.downcast::<gdk::Toplevel>().ok())
                .is_some_and(|t| t.state().contains(gdk::ToplevelState::MINIMIZED));
            if ui.guarded(|a| {
                if !minimized {
                    a.check_disk();
                }
                a.expire_flash()
            }) == Some(true)
            {
                ui.refresh();
            }
        }
        glib::ControlFlow::Continue
    });
    // (written on another thread: a big copy on an SD card takes a while)
    glib::timeout_add_local(Duration::from_secs(5), || {
        if let Some(ui) = get_ui() {
            if ui.test.is_none() {
                ui.guarded(|a| {
                    if a.session_dirty && session::due(a) {
                        session::start(a, notifier());
                    }
                });
            }
        }
        glib::ControlFlow::Continue
    });
    // Stopped by the system (shutting down, a terminal closed): the session is written first. The signal handler only
    // writes a byte to a pipe; a thread asleep on it hands the rest to the main loop (nothing looks for it meanwhile).
    if ui.test.is_none() {
        stop_on_signals();
    }
    ui.apply_theme();
    ui.text.grab_focus();
    ui.refresh();
    mark("window");
    ui
}

/// The keys, typing, focus and mouse of text area `pane` (View → Split: 1 is the second one). A press in the area
/// without the keyboard gives it the keyboard first; the wheel over it scrolls it as it is.
fn text_events(ui: &Rc<Ui>, pane: usize) {
    let area = ui.pane_area(pane);
    let key = gtk4::EventControllerKey::new();
    key.set_im_context(Some(&ui.im));
    key.connect_key_pressed(|_, keyval, _, state| {
        let Some(ui) = get_ui() else { return glib::Propagation::Proceed };
        if ui.key(keyval, state) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
    });
    area.add_controller(key);
    let focus = gtk4::EventControllerFocus::new();
    focus.connect_enter(move |_| {
        if let Some(ui) = get_ui() {
            // (the keyboard moved into the other view some other way: Tab, an accessibility tool)
            if pane != ui.keyboard_pane() {
                ui.with(|a| a.focus_other_view());
            }
            ui.im.set_client_widget(Some(ui.pane_area(pane)));
            ui.im.focus_in();
            ui.with(|a| a.focused = true);
            ui.wake_blink();
        }
    });
    focus.connect_leave(|_| {
        if let Some(ui) = get_ui() {
            ui.im.focus_out();
            ui.with(|a| a.focused = false);
        }
    });
    area.add_controller(focus);

    // the mouse in the text
    let click = gtk4::GestureClick::new();
    click.set_button(0);
    click.connect_pressed(move |g, n, x, y| {
        if let Some(ui) = get_ui() {
            if pane != ui.keyboard_pane() {
                ui.with(|a| a.focus_other_view());
            }
            let state = g.current_event_state();
            let (shift, alt) = (state.contains(gdk::ModifierType::SHIFT_MASK), state.contains(gdk::ModifierType::ALT_MASK));
            let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
            ui.text_pressed(g.current_button(), n, x, y, shift, alt, ctrl);
        }
    });
    area.add_controller(click);
    let drag = gtk4::GestureDrag::new();
    drag.connect_drag_begin(|_, x, y| {
        if let Some(ui) = get_ui() {
            ui.drag_origin.set((x, y));
        }
    });
    drag.connect_drag_update(|_, dx, dy| {
        if let Some(ui) = get_ui() {
            let (x, y) = ui.drag_origin.get();
            ui.text_dragged(x + dx, y + dy);
        }
    });
    drag.connect_drag_end(|g, _, _| {
        if let Some(ui) = get_ui() {
            let ctrl = g.current_event_state().contains(gdk::ModifierType::CONTROL_MASK);
            ui.text_released(ctrl);
        }
    });
    area.add_controller(drag);
    let scroll = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::BOTH_AXES);
    scroll.connect_scroll(move |c, dx, dy| {
        if let Some(ui) = get_ui() {
            let ctrl = c.current_event_state().contains(gdk::ModifierType::CONTROL_MASK);
            ui.scrolled(pane, c.unit(), dx, dy, ctrl);
        }
        glib::Propagation::Stop
    });
    area.add_controller(scroll);
}

#[allow(clippy::too_many_arguments)]
fn connect(ui: &Rc<Ui>, prev: &gtk4::Button, next: &gtk4::Button, marks_btn: &gtk4::Button, close_find: &gtk4::Button, replace_one: &gtk4::Button, replace_all: &gtk4::Button, notice_close: &gtk4::Button) {
    // drawing
    ui.text.set_draw_func(|area, cr, w, h| {
        if let Some(ui) = get_ui() {
            ui.paint_text(0, area, cr, w as f64, h as f64);
        }
    });
    ui.text2.set_draw_func(|area, cr, w, h| {
        if let Some(ui) = get_ui() {
            ui.paint_text(1, area, cr, w as f64, h as f64);
        }
    });
    // (a panic while drawing is only logged, by the panic hook: showing a message would draw, and fail, again)
    ui.tabs.set_draw_func(|area, cr, w, h| {
        if let Some(ui) = get_ui() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Ok(app) = ui.app.try_borrow() else { return };
                let strips = ui.top_strips(&app, w as f64);
                chrome::paint_tabs(cr, &area.pango_context(), &app, &strips, h as f64, ui.hover.get(), ui.dragged(&app));
                *ui.strip.borrow_mut() = strips;
            }));
        }
    });
    ui.tabs2.set_draw_func(|area, cr, w, h| {
        if let Some(ui) = get_ui() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Ok(app) = ui.app.try_borrow() else { return };
                let strips = ui.lower_strips(&app, w as f64);
                chrome::paint_tabs(cr, &area.pango_context(), &app, &strips, h as f64, ui.hover.get(), ui.dragged(&app));
                *ui.strip2.borrow_mut() = strips;
            }));
        }
    });
    ui.status.set_draw_func(|area, cr, w, h| {
        if let Some(ui) = get_ui() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Ok(app) = ui.app.try_borrow() else { return };
                let items = chrome::paint_status(cr, &area.pango_context(), &app, w as f64, h as f64);
                *ui.status_items.borrow_mut() = items;
            }));
        }
    });

    // keys and typing, focus, the mouse: in each text area (View → Split has two)
    for pane in 0..2 {
        text_events(ui, pane);
    }
    // Shift+Alt+F (Format) taken before GTK looks for a mnemonic: Alt+F is the File menu's, which GTK also tried with
    // Shift held, and said "Couldn't find a target for a mnemonic activation" on the terminal each time.
    let format_key = gtk4::EventControllerKey::new();
    format_key.set_propagation_phase(gtk4::PropagationPhase::Capture);
    format_key.connect_key_pressed(|_, keyval, _, state| {
        let mods = state & (gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::SUPER_MASK);
        if mods == gdk::ModifierType::ALT_MASK | gdk::ModifierType::SHIFT_MASK && matches!(keyval, gdk::Key::f | gdk::Key::F) {
            if let Some(ui) = get_ui() {
                ui.win_actions.activate_action("format", None);
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    ui.window.add_controller(format_key);
    ui.im.set_client_widget(Some(&ui.text));
    ui.im.connect_commit(|_, s| {
        if let Some(ui) = get_ui() {
            ui.touch();
            let s = s.to_string();
            ui.with(|a| a.insert_text(&s));
        }
    });
    // what an input method composes shows in the text at the caret (`View::composing`)
    ui.im.connect_preedit_start(|_| {
        if let Some(ui) = get_ui() {
            ui.with(|a| a.ime_start());
        }
    });
    ui.im.connect_preedit_changed(|im| {
        if let Some(ui) = get_ui() {
            let (text, attrs, cursor) = im.preedit_string();
            ui.preedit(view::composing_of(&text, &attrs, cursor));
        }
    });
    ui.im.connect_preedit_end(|_| {
        if let Some(ui) = get_ui() {
            ui.with(|a| a.ime_end());
        }
    });

    // scrollbars (each text area's: the view with the keyboard's, or the other view's)
    for (pane, bar) in [(0, &ui.vbar), (1, &ui.vbar2)] {
        bar.adjustment().connect_value_changed(move |adj| {
            if let Some(ui) = get_ui() {
                if !ui.syncing.get() {
                    let v = adj.value() as u64;
                    let g = ui.geom_of(pane);
                    if ui.keyboard_pane() == pane {
                        ui.with(|a| a.with_view(&g, |view, cx| view.scroll_to_offset(cx, v)));
                    } else {
                        ui.with(|a| a.with_other_view(&g, |view, cx| view.scroll_to_offset(cx, v)));
                    }
                }
            }
        });
    }
    for (pane, bar) in [(0, &ui.hbar), (1, &ui.hbar2)] {
        bar.adjustment().connect_value_changed(move |adj| {
            if let Some(ui) = get_ui() {
                if !ui.syncing.get() {
                    let v = adj.value();
                    let g = ui.geom_of(pane);
                    if ui.keyboard_pane() == pane {
                        ui.with(|a| a.tab_mut().view.scroll_x = v);
                    } else {
                        ui.with(|a| a.with_other_view(&g, |view, _| view.scroll_x = v));
                    }
                }
            }
        });
    }
    // the bar between the two views dragged: the views' shares follow
    // (only a drag that starts on the bar: GTK moves it too, as it lays the views out, which mustn't count; the bar is
    // put back where the split has it whenever the room changes. The button is followed on the window, before anything
    // else has it: GTK's own gesture claims the press on the bar, which ends any other gesture there at once, and the
    // split never heard where the bar went: the next refresh put it back)
    let bar = gtk4::EventControllerLegacy::new();
    bar.set_propagation_phase(gtk4::PropagationPhase::Capture);
    bar.connect_event(|_, ev| {
        use gdk::EventType as T;
        if let Some(ui) = get_ui() {
            match ev.event_type() {
                T::ButtonPress | T::TouchBegin => {
                    let on = ui.over_bar(ev);
                    ui.bar_press.set(on);
                    // (a second press soon after one there: a double-click)
                    let soon = gtk4::Settings::default().map_or(400, |s| s.gtk_double_click_time()) as u32;
                    let (last, _) = ui.bar_click.get();
                    ui.bar_click.set((if on { ev.time() } else { 0 }, on && last != 0 && ev.time().wrapping_sub(last) < soon));
                }
                T::ButtonRelease | T::TouchEnd | T::TouchCancel | T::GrabBroken => {
                    let on = ui.bar_press.replace(false);
                    if ui.bar_drag.replace(false) {
                        ui.take_share();
                        ui.bar_click.set((0, false));
                    } else if on && ui.bar_click.get().1 {
                        // (a double-click on the bar puts it in the middle, as on Windows)
                        ui.bar_click.set((0, false));
                        ui.split_share.set(0.5);
                        ui.guarded(|a| {
                            if let Some(s) = a.split.as_mut() {
                                s.share = 0.5;
                                a.session_dirty = true;
                            }
                        });
                        ui.put_share();
                    }
                }
                _ => {}
            }
        }
        glib::Propagation::Proceed
    });
    ui.window.add_controller(bar);
    ui.paned.connect_position_notify(|_| {
        if let Some(ui) = get_ui() {
            // (the bar held by the button moves: a drag, not Slate or GTK placing it)
            if ui.bar_press.get() && !ui.syncing.get() {
                ui.bar_drag.set(true);
            }
            if ui.bar_drag.get() {
                ui.take_share();
            }
            // (a tab bar for each view, side by side: the two bars meet where the views do; the find bar over a view as
            // long as it fits there, once the views have their new widths)
            ui.tabs.queue_draw();
            glib::idle_add_local_once(|| {
                if let Some(ui) = get_ui() {
                    if let Ok(a) = ui.app.try_borrow() {
                        ui.place_find(&a);
                    }
                }
            });
        }
    });
    ui.paned.connect_max_position_notify(|_| {
        // (laid out again: the window's size, the views' way; a moment later, not in the middle of it)
        glib::idle_add_local_once(|| {
            if let Some(ui) = get_ui() {
                if !ui.bar_drag.get() {
                    ui.put_share();
                }
                ui.tabs.queue_draw();
            }
        });
    });

    // the tab strip
    let tclick = gtk4::GestureClick::new();
    tclick.set_button(0);
    tclick.connect_pressed(|g, n, x, _| {
        if let Some(ui) = get_ui() {
            ui.tab_event.set(g.current_event());
            ui.tabs_pressed(g.current_button(), n, x, false);
        }
    });
    ui.tabs.add_controller(tclick);
    // (a tab bar for each view, one view above the other: the lower view's)
    let t2click = gtk4::GestureClick::new();
    t2click.set_button(0);
    t2click.connect_pressed(|g, n, x, _| {
        if let Some(ui) = get_ui() {
            ui.tabs_pressed(g.current_button(), n, x, true);
        }
    });
    ui.tabs2.add_controller(t2click);
    let t2motion = gtk4::EventControllerMotion::new();
    t2motion.connect_motion(|_, x, _| {
        if let Some(ui) = get_ui() {
            let part = chrome::tab_part_at(&ui.strip2.borrow(), x);
            if part != ui.hover.get() {
                ui.hover.set(part);
                ui.tabs2.queue_draw();
            }
        }
    });
    t2motion.connect_leave(|_| {
        if let Some(ui) = get_ui() {
            ui.hover.set(None);
            ui.tabs2.queue_draw();
        }
    });
    ui.tabs2.add_controller(t2motion);
    let t2drag = gtk4::GestureDrag::new();
    t2drag.connect_drag_begin(|_, x, _| {
        if let Some(ui) = get_ui() {
            ui.tab_drag_begin(x, true);
        }
    });
    t2drag.connect_drag_update(|g, dx, dy| {
        if let (Some(ui), Some((x, y))) = (get_ui(), g.start_point()) {
            ui.tab_drag_update(x + dx, y + dy, true);
        }
    });
    t2drag.connect_drag_end(|_, _, _| {
        if let Some(ui) = get_ui() {
            ui.tab_drag_end(true);
        }
    });
    t2drag.connect_cancel(|_, _| {
        if let Some(ui) = get_ui() {
            ui.tab_drag_end(false);
        }
    });
    ui.tabs2.add_controller(t2drag);
    // the strip's empty room in the title bar: dragged, it moves the window (the desktop does, from where it was
    // pressed)
    let tdrag = gtk4::GestureDrag::new();
    tdrag.connect_drag_begin(|_, x, _| {
        if let Some(ui) = get_ui() {
            ui.tab_drag_begin(x, false);
        }
    });
    tdrag.connect_drag_end(|_, _, _| {
        if let Some(ui) = get_ui() {
            ui.tab_drag_end(true);
        }
    });
    tdrag.connect_cancel(|_, _| {
        if let Some(ui) = get_ui() {
            ui.tab_drag_end(false);
        }
    });
    tdrag.connect_drag_update(|g, dx, dy| {
        let Some(ui) = get_ui() else { return };
        let Some((x, y)) = g.start_point() else { return };
        // (a tab dragged: along its bar, or into the other)
        if ui.tab_drag_update(x + dx, y + dy, false) {
            return;
        }
        let threshold = gtk4::Settings::default().map_or(8, |s| s.gtk_dnd_drag_threshold()) as f64;
        if !ui.in_title_bar() || chrome::tab_part_at(&ui.strip.borrow(), x).is_some() || dx.hypot(dy) < threshold {
            return;
        }
        let toplevel = ui.window.surface().and_then(|s| s.downcast::<gdk::Toplevel>().ok());
        let (Some(t), Some(dev)) = (toplevel, g.current_event_device()) else { return };
        #[allow(deprecated)]
        let (wx, wy) = ui.tabs.translate_coordinates(&ui.window, x, y).unwrap_or((x, y));
        let (nx, ny) = ui.window.surface_transform();
        t.begin_move(&dev, g.current_button() as i32, wx + nx, wy + ny, g.current_event_time());
        g.reset();
    });
    ui.tabs.add_controller(tdrag);
    let tmotion = gtk4::EventControllerMotion::new();
    tmotion.connect_motion(|_, x, _| {
        if let Some(ui) = get_ui() {
            let part = chrome::tab_part_at(&ui.strip.borrow(), x);
            if part != ui.hover.get() {
                ui.hover.set(part);
                ui.tabs.queue_draw();
            }
        }
    });
    tmotion.connect_leave(|_| {
        if let Some(ui) = get_ui() {
            ui.hover.set(None);
            ui.tabs.queue_draw();
        }
    });
    ui.tabs.add_controller(tmotion);

    // the status bar's items: language, line breaks
    let sclick = gtk4::GestureClick::new();
    sclick.connect_pressed(|_, _, x, _| {
        if let Some(ui) = get_ui() {
            ui.status_pressed(x);
        }
    });
    ui.status.add_controller(sclick);

    // the find bar
    ui.find_entry.connect_changed(|e| {
        if let Some(ui) = get_ui() {
            if !ui.syncing.get() {
                let t = e.text().to_string();
                ui.with(|a| {
                    a.find.query.text = t;
                    a.find.history_at = None;
                    // (a new search: not searched here while Enter searches elsewhere, issue #25)
                    a.find.stepped = false;
                    a.query_changed();
                    a.find_as_you_type();
                });
            }
        }
    });
    // (Enter: what the bar's list says)
    ui.find_entry.connect_activate(|_| {
        if let Some(ui) = get_ui() {
            ui.with(|a| a.find_enter(false));
        }
    });
    for (b, which) in [(&ui.case_btn, 0), (&ui.word_btn, 1), (&ui.regex_btn, 2)] {
        b.connect_toggled(move |b| {
            if let Some(ui) = get_ui() {
                if !ui.syncing.get() {
                    let on = b.is_active();
                    ui.with(|a| {
                        match which {
                            0 => a.find.query.match_case = on,
                            1 => a.find.query.whole_word = on,
                            _ => a.find.query.regex = on,
                        }
                        a.query_changed();
                    });
                }
            }
        });
    }
    ui.sel_btn.connect_toggled(|_| {
        if let Some(ui) = get_ui() {
            if !ui.syncing.get() {
                ui.with(|a| a.toggle_in_sel());
            }
        }
    });
    ui.tabs_btn.connect_toggled(|b| {
        if let Some(ui) = get_ui() {
            if !ui.syncing.get() {
                let on = b.is_active();
                ui.with(|a| a.find.all_tabs = on);
            }
        }
    });
    marks_btn.connect_clicked(|_| {
        if let Some(ui) = get_ui() {
            ui.with(|a| a.toggle_highlight());
        }
    });
    let entry_keys = |entry: &gtk4::Entry, find: bool| {
        let k = gtk4::EventControllerKey::new();
        k.connect_key_pressed(move |c, keyval, _, state| match (get_ui(), c.widget().and_downcast::<gtk4::Entry>()) {
            (Some(ui), Some(entry)) => ui.entry_key(&entry, find, keyval, state),
            _ => glib::Propagation::Proceed,
        });
        entry.add_controller(k);
    };
    entry_keys(&ui.find_entry, true);
    entry_keys(&ui.replace_entry, false);
    ui.replace_entry.connect_changed(|e| {
        if let Some(ui) = get_ui() {
            if !ui.syncing.get() {
                let t = e.text().to_string();
                ui.with(|a| {
                    a.find.replacement = t;
                    a.find.history_at = None;
                });
            }
        }
    });
    ui.replace_entry.connect_activate(|_| {
        if let Some(ui) = get_ui() {
            ui.with(|a| a.exec(Cmd::ReplaceOne));
        }
    });
    let cmd_button = |b: &gtk4::Button, cmd: Cmd| {
        b.connect_clicked(move |_| {
            if let Some(ui) = get_ui() {
                ui.with(|a| a.exec(cmd));
                if cmd == Cmd::CloseFind {
                    ui.area().grab_focus();
                }
            }
        });
    };
    cmd_button(prev, Cmd::FindStep(false));
    cmd_button(next, Cmd::FindStep(true));
    cmd_button(close_find, Cmd::CloseFind);
    cmd_button(replace_one, Cmd::ReplaceOne);
    cmd_button(replace_all, Cmd::ReplaceAll);
    ui.notice_save_as.connect_clicked(|_| {
        if let Some(ui) = get_ui() {
            ui.command(Cmd::SaveAs);
        }
    });
    notice_close.connect_clicked(|_| {
        if let Some(ui) = get_ui() {
            ui.with(|a| {
                let tab = a.tab_mut();
                tab.notice = None;
                tab.notice_save_as = false;
            });
        }
    });

    // dropping files on the window opens them
    let drop = gtk4::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    drop.connect_drop(|_, value, _, _| {
        let Ok(list) = value.get::<gdk::FileList>() else { return false };
        let paths: Vec<PathBuf> = list.files().iter().filter_map(|f| f.path()).collect();
        if let Some(ui) = get_ui() {
            ui.with(|a| a.open_paths(&paths));
        }
        true
    });
    ui.window.add_controller(drop);

    ui.window.connect_close_request(|_| {
        let Some(ui) = get_ui() else { return glib::Propagation::Proceed };
        if ui.closing.get() {
            return glib::Propagation::Proceed;
        }
        // (a question is open, closing's own maybe: that one is answered first)
        if ui.asking.get() > 0 {
            return glib::Propagation::Stop;
        }
        ui.try_quit();
        if ui.closing.get() { glib::Propagation::Proceed } else { glib::Propagation::Stop }
    });
    // Settings → Find bar → Close when you click in the text: the keyboard going from the find bar to the text closes the
    // bar (a jump from the structure panel; a click in the text closes it when it's let go: `text_released`).
    let last_focus: RefCell<Option<glib::WeakRef<gtk4::Widget>>> = RefCell::new(None);
    ui.window.connect_focus_widget_notify(move |w| {
        let Some(ui) = get_ui() else { return };
        let now = GtkWindowExt::focus(w);
        let was = last_focus.replace(now.as_ref().map(|f| f.downgrade())).and_then(|r| r.upgrade());
        let texts = [ui.text.upcast_ref::<gtk4::Widget>(), ui.text2.upcast_ref::<gtk4::Widget>()];
        let to_text = now.as_ref().is_some_and(|f| texts.contains(&f));
        let from_bar = was.is_some_and(|f| f.is_ancestor(&ui.find_box));
        let wanted = ui.app.try_borrow().is_ok_and(|a| a.find.open && a.settings.find_close_on_leave);
        if to_text && from_bar && wanted && ui.close_find_on_release.get().is_none() {
            glib::idle_add_local_once(|| {
                if let Some(ui) = get_ui() {
                    ui.command(Cmd::CloseFind);
                }
            });
        }
    });
    ui.window.connect_is_active_notify(|_| {
        if let Some(ui) = get_ui() {
            if ui.window.is_active() {
                ui.wake_blink();
            }
            ui.redraw_text();
        }
    });
    ui.path_bar.set_draw_func(|area, cr, w, h| {
        if let Some(ui) = get_ui() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Ok(a) = ui.app.try_borrow() else { return };
                let segs = structure::paint_path(cr, &area.pango_context(), &a.tab().structure, &a.theme, w as f64, h as f64, ui.path_hover.get(), ui.panel.is_visible());
                *ui.path_segs.borrow_mut() = segs;
            }));
        }
    });
    ui.panel.set_draw_func(|area, cr, w, h| {
        if let Some(ui) = get_ui() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Ok(mut a) = ui.app.try_borrow_mut() else { return };
                let t = a.theme.clone();
                let i = a.active;
                let hover = match ui.panel_hover.get() {
                    Some(structure::PanelPart::Row(k, _)) => Some(k),
                    _ => None,
                };
                let close = ui.panel_hover.get() == Some(structure::PanelPart::Close);
                structure::paint_panel(cr, &area.pango_context(), &mut a.tabs[i].structure, &t, w as f64, h as f64, hover, close);
            }));
        }
    });
    let pclick = gtk4::GestureClick::new();
    pclick.connect_pressed(|_, _, x, _| {
        if let Some(ui) = get_ui() {
            ui.path_pressed(x);
        }
    });
    ui.path_bar.add_controller(pclick);
    let pmotion = gtk4::EventControllerMotion::new();
    pmotion.connect_motion(|_, x, _| {
        if let Some(ui) = get_ui() {
            let part = structure::path_part_at(&ui.path_segs.borrow(), ui.path_bar.width() as f64, ui.path_bar.height() as f64, x);
            if ui.path_hover.replace(part) != part {
                ui.path_bar.queue_draw();
            }
        }
    });
    pmotion.connect_leave(|_| {
        if let Some(ui) = get_ui() {
            ui.path_hover.set(None);
            ui.path_bar.queue_draw();
        }
    });
    ui.path_bar.add_controller(pmotion);
    let sclick = gtk4::GestureClick::new();
    sclick.connect_pressed(|_, n, x, y| {
        if let Some(ui) = get_ui() {
            ui.panel_pressed(n, x, y);
        }
    });
    ui.panel.add_controller(sclick);
    // the panel's left edge, dragged: its width
    let sdrag = gtk4::GestureDrag::new();
    sdrag.connect_drag_begin(|_, x, _| {
        if let Some(ui) = get_ui() {
            let w = ui.panel.width() as f64;
            ui.panel_drag.set((x < structure::SPLITTER_W).then_some(w));
        }
    });
    sdrag.connect_drag_update(|_, dx, _| {
        if let Some(ui) = get_ui() {
            if let Some(w0) = ui.panel_drag.get() {
                let w = ui.panel_width(w0 - dx);
                ui.with(|a| a.settings.structure_width = w as f32);
            }
        }
    });
    sdrag.connect_drag_end(|_, _, _| {
        if let Some(ui) = get_ui() {
            if ui.panel_drag.take().is_some() {
                ui.with(|a| a.settings.save());
            }
        }
    });
    ui.panel.add_controller(sdrag);
    let smotion = gtk4::EventControllerMotion::new();
    smotion.connect_motion(|_, x, y| {
        if let Some(ui) = get_ui() {
            let part = ui.app.try_borrow().ok().and_then(|a| {
                structure::panel_part_at(&a.tab().structure, ui.panel.width() as f64, ui.panel.height() as f64, x, y)
            });
            ui.panel.set_cursor_from_name((part == Some(structure::PanelPart::Splitter)).then_some("col-resize"));
            if ui.panel_hover.replace(part) != part {
                ui.panel.queue_draw();
            }
        }
    });
    smotion.connect_leave(|_| {
        if let Some(ui) = get_ui() {
            ui.panel_hover.set(None);
            ui.panel.queue_draw();
        }
    });
    ui.panel.add_controller(smotion);
    let sscroll = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
    sscroll.connect_scroll(|_, _, dy| {
        if let Some(ui) = get_ui() {
            let body_h = (ui.panel.height() as f64 - structure::header_h()).max(0.0);
            ui.guarded(|a| {
                let i = a.active;
                structure::scroll_by(&mut a.tabs[i].structure, body_h, dy * 3.0);
            });
            ui.panel.queue_draw();
        }
        glib::Propagation::Stop
    });
    ui.panel.add_controller(sscroll);
    ui.theme_btn.connect_clicked(|_| {
        if let Some(ui) = get_ui() {
            ui.command(Cmd::ToggleTheme);
        }
    });
    // The system's light or dark and its high contrast, followed while Slate runs: a GTK theme switched, GNOME's
    // style (its color-scheme key, which other desktops set too) and accessibility switch, and the desktop portal's
    // color scheme and contrast (KDE and others).
    if let Some(gs) = gtk4::Settings::default() {
        gs.connect_gtk_theme_name_notify(|_| system_theme_changed());
    }
    for (schema_id, key) in [("org.gnome.desktop.interface", "color-scheme"), ("org.gnome.desktop.a11y.interface", "high-contrast")] {
        if let Some(schema) = gio::SettingsSchemaSource::default().and_then(|s| s.lookup(schema_id, true)) {
            if schema.has_key(key) {
                let gs = gio::Settings::new(schema_id);
                gs.connect_changed(Some(key), |_, _| system_theme_changed());
                // (a GSettings dropped tells nothing any more)
                DESKTOP_SETTINGS.with(|d| d.borrow_mut().push(gs));
            }
        }
    }
    if ui.test.is_none() {
        follow_portal_appearance();
    }
}

thread_local! {
    /// GNOME's interface and accessibility settings, kept while Slate runs (for their changes: `connect`).
    static DESKTOP_SETTINGS: RefCell<Vec<gio::Settings>> = const { RefCell::new(Vec::new()) };
    /// The desktop portal's color scheme: dark (true), light (false), or no preference / no portal (None).
    static PORTAL_DARK: Cell<Option<bool>> = const { Cell::new(None) };
    /// The desktop portal's contrast: high (true), normal (false), or not given (None).
    static PORTAL_HC: Cell<Option<bool>> = const { Cell::new(None) };
}

/// The system went light or dark, or high contrast on or off (or its theme changed): Slate follows.
fn system_theme_changed() {
    if let Some(ui) = get_ui() {
        let (dark, hc) = (system_dark(), system_high_contrast());
        ui.with(|a| {
            a.system_dark = dark;
            a.system_hc = hc;
            a.apply_theme();
        });
        ui.apply_theme();
    }
}

/// The desktop portal's `org.freedesktop.appearance` `color-scheme` (1 dark, 2 light, 0 none) and `contrast` (1 high,
/// 0 none), read once (without holding up the start) and followed through its SettingChanged signal.
fn follow_portal_appearance() {
    fn number(v: &glib::Variant) -> Option<u32> {
        // (Read wraps the value in a variant or two: unwrapped down to the number; asked of anything but a variant,
        // GLib logs a CRITICAL, as every start on GNOME did)
        let mut v = v.clone();
        while v.is_type(glib::VariantTy::VARIANT) {
            match v.as_variant() {
                Some(inner) => v = inner,
                None => break,
            }
        }
        v.get::<u32>()
    }
    fn scheme(v: &glib::Variant) -> Option<bool> {
        match number(v) {
            Some(1) => Some(true),
            Some(2) => Some(false),
            _ => None,
        }
    }
    fn contrast(v: &glib::Variant) -> Option<bool> {
        number(v).map(|n| n == 1)
    }
    gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, |bus| {
        let Ok(bus) = bus else { return };
        #[allow(deprecated)]
        bus.signal_subscribe(
            Some("org.freedesktop.portal.Desktop"),
            Some("org.freedesktop.portal.Settings"),
            Some("SettingChanged"),
            Some("/org/freedesktop/portal/desktop"),
            Some("org.freedesktop.appearance"),
            gio::DBusSignalFlags::NONE,
            |_, _, _, _, _, params| {
                if let Some((_, key, v)) = params.get::<(String, String, glib::Variant)>() {
                    match key.as_str() {
                        "color-scheme" => PORTAL_DARK.with(|p| p.set(scheme(&v))),
                        "contrast" => PORTAL_HC.with(|p| p.set(contrast(&v))),
                        _ => return,
                    }
                    system_theme_changed();
                }
            },
        );
        for key in ["color-scheme", "contrast"] {
            bus.call(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Settings",
                "Read",
                Some(&("org.freedesktop.appearance", key).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                2000,
                gio::Cancellable::NONE,
                move |r| {
                    // (an older portal has no contrast: an error, nothing changes)
                    let Ok(r) = r else { return };
                    let cell = if key == "contrast" { &PORTAL_HC } else { &PORTAL_DARK };
                    let found = if key == "contrast" { contrast(&r.child_value(0)) } else { scheme(&r.child_value(0)) };
                    if found.is_some() && found != cell.with(|p| p.get()) {
                        cell.with(|p| p.set(found));
                        system_theme_changed();
                    }
                },
            );
        }
    });
}

/// The actions behind the menus and shortcuts.
fn commands() -> Vec<(&'static str, Cmd, &'static [&'static str])> {
    vec![
        ("new-tab", Cmd::NewTab, &["<Control>n", "<Control>t"]),
        ("open-selection", Cmd::OpenSelection, &[]),
        ("reopen-where-left", Cmd::ReopenWhereLeft, &[]),
        ("find-in-tabs", Cmd::FindInTabs, &[]),
        ("replace-in-tabs", Cmd::ReplaceInTabs, &[]),
        ("find-in-files", Cmd::FindInFiles, &["<Control><Shift>f"]),
        ("go-back", Cmd::GoBack, &["<Alt>Left"]),
        ("go-forward", Cmd::GoForward, &["<Alt>Right"]),
        ("open", Cmd::Open, &["<Control>o"]),
        ("save", Cmd::Save, &["<Control>s"]),
        ("save-as", Cmd::SaveAs, &["<Control><Shift>s"]),
        ("print", Cmd::Print, &["<Control>p"]),
        ("print-preview", Cmd::PrintPreview, &[]),
        ("page-setup", Cmd::PageSetup, &[]),
        ("save-all", Cmd::SaveAll, &["<Control><Alt>s"]),
        ("close-tab", Cmd::CloseTab, &["<Control>w"]),
        ("reopen-closed", Cmd::ReopenClosed, &["<Control><Shift>t"]),
        ("quit", Cmd::Quit, &["<Control>q"]),
        ("undo", Cmd::Undo, &["<Control>z"]),
        ("redo", Cmd::Redo, &["<Control>y", "<Control><Shift>z"]),
        ("cut", Cmd::Cut, &["<Control>x"]),
        ("copy", Cmd::Copy, &["<Control>c"]),
        ("paste", Cmd::Paste, &["<Control>v"]),
        ("select-all", Cmd::SelectAll, &["<Control>a"]),
        ("find", Cmd::Find, &["<Control>f"]),
        ("replace", Cmd::Replace, &["<Control>h"]),
        ("find-next", Cmd::FindNext, &["F3"]),
        ("find-prev", Cmd::FindPrev, &["<Shift>F3"]),
        ("replace-one", Cmd::ReplaceOne, &[]),
        ("replace-all", Cmd::ReplaceAll, &["<Control><Alt>Return"]),
        ("goto-line", Cmd::GotoLine, &["<Control>g"]),
        ("goto-bracket", Cmd::GoToBracket, &["<Control>m"]),
        ("select-brackets", Cmd::SelectBrackets, &["<Control><Shift>m"]),
        ("toggle-comment", Cmd::ToggleComment, &["<Control>slash"]),
        ("duplicate-line", Cmd::DuplicateLine, &["<Control>d"]),
        ("delete-line", Cmd::DeleteLine, &["<Control><Shift>k"]),
        ("join-lines", Cmd::JoinLines, &["<Control>j"]),
        ("move-line-up", Cmd::MoveLineUp, &["<Alt>Up"]),
        ("move-line-down", Cmd::MoveLineDown, &["<Alt>Down"]),
        ("sort-asc", Cmd::Lines(LineOp::SortAsc), &[]),
        ("sort-desc", Cmd::Lines(LineOp::SortDesc), &[]),
        ("dedupe", Cmd::Lines(LineOp::Dedupe), &[]),
        ("remove-blank", Cmd::Lines(LineOp::RemoveBlank), &[]),
        ("trim", Cmd::Lines(LineOp::TrimTrailing), &[]),
        ("upper", Cmd::Case(CaseOp::Upper), &["<Control><Shift>u"]),
        ("lower", Cmd::Case(CaseOp::Lower), &["<Control>u"]),
        ("title-case", Cmd::Case(CaseOp::Title), &[]),
        ("format", Cmd::Format, &["<Shift><Alt>f"]),
        ("json-format", Cmd::JsonFormat, &[]),
        ("json-minify", Cmd::JsonMinify, &[]),
        ("json-check", Cmd::JsonCheck, &[]),
        ("csv-check", Cmd::CsvCheck, &[]),
        ("csv-sort", Cmd::CsvSort(false), &[]),
        ("csv-sort-desc", Cmd::CsvSort(true), &[]),
        ("xml-format", Cmd::XmlFormat, &[]),
        ("xml-minify", Cmd::XmlMinify, &[]),
        ("xml-check", Cmd::XmlCheck, &[]),
        ("wrap", Cmd::Wrap, &["<Alt>z"]),
        ("char-info", Cmd::CharInfo, &[]),
        ("hide-menu-bar", Cmd::HideMenuBar, &[]),
        ("scrollbar-by-text", Cmd::ThumbByText, &[]),
        ("bars-at-bottom", Cmd::BarsAtBottom, &[]),
        ("lang-for-ending", Cmd::LangForEnding, &[]),
        ("line-numbers", Cmd::LineNumbers, &[]),
        ("zoom-in", Cmd::ZoomIn, &["<Control>plus", "<Control>equal", "<Control>KP_Add"]),
        ("zoom-out", Cmd::ZoomOut, &["<Control>minus", "<Control>KP_Subtract"]),
        ("zoom-reset", Cmd::ZoomReset, &["<Control>0"]),
        ("theme-system", Cmd::Theme(ThemeMode::System), &[]),
        ("theme-light", Cmd::Theme(ThemeMode::Light), &[]),
        ("theme-dark", Cmd::Theme(ThemeMode::Dark), &[]),
        ("next-tab", Cmd::NextTab, &["<Control>Tab", "<Control>Page_Down"]),
        ("prev-tab", Cmd::PrevTab, &["<Control><Shift>Tab", "<Control>Page_Up"]),
        ("eol-lf", Cmd::SetEol(Eol::Lf), &[]),
        ("eol-crlf", Cmd::SetEol(Eol::Crlf), &[]),
        ("date-time", Cmd::InsertDateTime, &["F5"]),
        ("insert-filename", Cmd::InsertFileName, &[]),
        ("search-again", Cmd::SearchAgain, &[]),
        ("select-word", Cmd::SelectWord, &[]),
        ("select-line-down", Cmd::SelectLines(true), &[]),
        ("select-line-up", Cmd::SelectLines(false), &[]),
        ("highlight-search", Cmd::Highlight(true), &[]),
        ("unhighlight-search", Cmd::Highlight(false), &[]),
        ("shortcuts", Cmd::Shortcuts, &["<Control>question"]),
        ("change-shortcuts", Cmd::ChangeShortcuts, &[]),
        ("about", Cmd::About, &[]),
        ("make-default", Cmd::MakeDefault, &[]),
        ("stop-default", Cmd::StopDefault, &[]),
        ("read-only", Cmd::ToggleReadOnly, &[]),
        ("filter-lines", Cmd::FilterLines(false), &["<Alt>l"]),
        ("filter-lines-not", Cmd::FilterLines(true), &[]),
        ("clear-highlights", Cmd::ClearHighlights, &[]),
        ("spell-check", Cmd::SpellCheck, &[]),
        ("next-misspelling", Cmd::NextMisspelling, &["F7"]),
        ("title-bar-tabs", Cmd::TitleBarTabs, &[]),
        ("close-with-last-tab", Cmd::CloseWithLastTab, &[]),
        ("close-tags", Cmd::CloseTags, &[]),
        ("drag-text", Cmd::DragText, &[]),
        ("results-other-pane", Cmd::ResultsOtherPane, &[]),
        ("find-close-on-leave", Cmd::FindCloseOnLeave, &[]),
        ("find-per-tab", Cmd::FindPerTab, &[]),
        ("multi-cursor", Cmd::MultiCursor, &[]),
        ("add-cursor-above", Cmd::AddCaretAbove, &["<Control><Shift>Up"]),
        ("add-cursor-below", Cmd::AddCaretBelow, &["<Control><Shift>Down"]),
        ("add-next-match", Cmd::AddNextMatch, &["<Control><Shift>n"]),
        ("skip-match", Cmd::SkipMatch, &[]),
        ("all-matches", Cmd::AllMatches, &["<Control><Shift>a"]),
        ("cursors-at-line-starts", Cmd::LineStartCarets, &["<Alt>bracketleft"]),
        ("cursors-at-line-ends", Cmd::LineEndCarets, &["<Alt>bracketright"]),
        ("remove-last-cursor", Cmd::RemoveLastCaret, &[]),
        ("suggest-0", Cmd::Suggestion(0), &[]),
        ("suggest-1", Cmd::Suggestion(1), &[]),
        ("suggest-2", Cmd::Suggestion(2), &[]),
        ("suggest-3", Cmd::Suggestion(3), &[]),
        ("suggest-4", Cmd::Suggestion(4), &[]),
        ("suggest-all-0", Cmd::SuggestionAll(0), &[]),
        ("suggest-all-1", Cmd::SuggestionAll(1), &[]),
        ("suggest-all-2", Cmd::SuggestionAll(2), &[]),
        ("suggest-all-3", Cmd::SuggestionAll(3), &[]),
        ("suggest-all-4", Cmd::SuggestionAll(4), &[]),
        ("add-word", Cmd::AddWord, &[]),
        ("ignore-word", Cmd::IgnoreWord, &[]),
        ("toggle-bookmark", Cmd::ToggleBookmark, &["<Control>F2"]),
        ("next-bookmark", Cmd::NextBookmark, &["F2"]),
        ("prev-bookmark", Cmd::PrevBookmark, &["<Shift>F2"]),
        ("clear-bookmarks", Cmd::ClearBookmarks, &[]),
        ("reload", Cmd::Reload, &[]),
        ("reveal-file", Cmd::RevealFile, &[]),
        ("copy-path", Cmd::CopyPath, &[]),
        ("close-others", Cmd::CloseOthers, &[]),
        ("close-right", Cmd::CloseRight, &[]),
        ("close-saved", Cmd::CloseSaved, &[]),
        ("close-all", Cmd::CloseAll, &[]),
        ("restore-session", Cmd::ToggleRestoreSession, &[]),
        ("clear-recent", Cmd::ClearRecent, &[]),
        ("open-data-folder", Cmd::OpenDataFolder, &[]),
        ("report-problem", Cmd::ReportProblem, &[]),
        ("show-whitespace", Cmd::ToggleWhitespace, &[]),
        // (Insert: `App::on_key`, so it stays the find boxes' own there)
        ("overtype", Cmd::ToggleOvertype, &[]),
        ("toggle-theme", Cmd::ToggleTheme, &[]),
        ("split-right", Cmd::Split(crate::split::Dir::Right), &["<Control>backslash"]),
        ("split-down", Cmd::Split(crate::split::Dir::Down), &[]),
        ("other-view", Cmd::OtherView, &["F6"]),
        ("move-to-other-view", Cmd::MoveToOtherView, &[]),
        ("two-panes", Cmd::TwoPanes, &["<Control><Shift>backslash"]),
        ("panes-right", Cmd::Panes(crate::split::Dir::Right), &[]),
        ("panes-down", Cmd::Panes(crate::split::Dir::Down), &[]),
        ("swap-panes", Cmd::SwapPanes, &[]),
        ("view-bigger", Cmd::GrowView(true), &["<Alt>equal", "<Alt>KP_Add"]),
        ("view-smaller", Cmd::GrowView(false), &["<Alt>minus", "<Alt>KP_Subtract"]),
        ("close-view", Cmd::CloseView, &[]),
        ("close-other-view", Cmd::CloseOtherView, &[]),
        // (a tab's menu: that tab closes, split or not)
        ("close-this-tab", Cmd::CloseThisTab, &[]),
        ("structure-panel", Cmd::ToggleStructure, &["<Control><Shift>o"]),
        ("path-bar", Cmd::TogglePathBar, &[]),
        ("copy-json-path", Cmd::CopyJsonPath, &[]),
        ("convert-base64-encode", Cmd::Convert(Conv::Base64Encode), &[]),
        ("convert-base64-decode", Cmd::Convert(Conv::Base64Decode), &[]),
        ("convert-url-encode", Cmd::Convert(Conv::UrlEncode), &[]),
        ("convert-url-decode", Cmd::Convert(Conv::UrlDecode), &[]),
        ("convert-json-escape", Cmd::Convert(Conv::JsonEscape), &[]),
        ("convert-json-unescape", Cmd::Convert(Conv::JsonUnescape), &[]),
        ("convert-sha256", Cmd::Convert(Conv::Sha256), &[]),
    ]
}

/// Format → Encoding's items: an encoding as a menu item's target, and back.
const ENCODINGS: &[(Encoding, &str)] = &[
    (Encoding::Utf8, "utf8"),
    (Encoding::Utf8Bom, "utf8-bom"),
    (Encoding::Utf16Le, "utf16le"),
    (Encoding::Utf16Be, "utf16be"),
    (Encoding::Ansi, "ansi"),
];

fn encoding_key(e: Encoding) -> &'static str {
    ENCODINGS.iter().find(|(x, _)| *x == e).map_or("utf8", |(_, k)| k)
}

/// The monospaced font families for Settings → Font: the system's own ("Monospace") first, then the others by name
/// (and the one in the settings, if it's neither).
fn mono_families(ctx: &pango::Context, current: &str) -> Vec<String> {
    let mut v: Vec<String> = ctx.list_families().iter().filter(|f| f.is_monospace()).map(|f| f.name().to_string()).collect();
    v.sort_by_key(|n| n.to_lowercase());
    v.dedup();
    v.retain(|n| n != "Monospace");
    v.insert(0, "Monospace".into());
    if !v.iter().any(|n| n == current) {
        v.push(current.to_string());
    }
    v
}

/// `accel`, and the same keys as GTK sees them when Shift turns the key into another character: Ctrl+Shift+\ comes as
/// Ctrl and `|` on a US keyboard (whatever this keyboard's layout makes of it), which an accelerator written with `\`
/// doesn't match. Letters, F keys and the like are themselves with Shift.
fn with_shifted(accel: String) -> Vec<String> {
    let shifted = || {
        let (key, mods) = gtk4::accelerator_parse(&accel)?;
        if !mods.contains(gdk::ModifierType::SHIFT_MASK) || key.to_lower() != key.to_upper() || key.to_unicode().is_none_or(char::is_control) {
            return None;
        }
        let display = gdk::Display::default()?;
        let at = display.map_keyval(key)?.into_iter().find(|k| k.level() == 0)?;
        let (other, ..) = display.translate_key(at.keycode(), gdk::ModifierType::SHIFT_MASK, at.group())?;
        (other != key).then(|| gtk4::accelerator_name(other, mods - gdk::ModifierType::SHIFT_MASK).to_string())
    };
    let more = shifted();
    std::iter::once(accel).chain(more).collect()
}

/// The keys of the actions: `commands()`'s and Ctrl/Alt+1–9 for the tabs (Ctrl as on Windows; Alt as in other Linux
/// apps), with the user's laid over them (`crate::shortcuts`): a command given keys of its own has only those, and
/// keys given to one no longer do anything else. Again when the user's file is saved (`App::shortcuts_changed`).
fn set_accels(ui: &Ui) {
    let Ok(a) = ui.app.try_borrow() else { return };
    let km = &a.keymap;
    // (Edit → Multiple cursors' keys only while it's on: off, they do what they did before)
    let carets_off = !a.settings.multi_cursor;
    let norm = |s: &str| gtk4::accelerator_parse(s).map(|(k, m)| (k.to_lower(), m));
    let taken: Vec<_> = crate::shortcuts::commands().filter_map(|c| km.keys_of(c.id)).flatten().flat_map(|c| with_shifted(c.gtk())).filter_map(|a| norm(&a)).collect();
    let set = |name: &str, accels: Vec<String>| {
        let accels: Vec<String> = accels.into_iter().flat_map(with_shifted).collect();
        let accels: Vec<&str> = accels.iter().map(String::as_str).collect();
        ui.gtk_app.set_accels_for_action(&format!("win.{name}"), &accels);
    };
    let own = |accels: Vec<String>| -> Vec<String> { accels.into_iter().filter(|s| norm(s).is_none_or(|n| !taken.contains(&n))).collect() };
    for (name, _, accels) in commands() {
        match km.keys_of(name) {
            _ if carets_off && crate::shortcuts::CARET_COMMANDS.contains(&name) => set(name, Vec::new()),
            Some(mine) => set(name, mine.iter().map(|c| c.gtk()).collect()),
            None => set(name, own(accels.iter().map(|s| s.to_string()).collect())),
        }
    }
    for k in 1..=9usize {
        set(&format!("tab-{k}"), own(vec![format!("<Control>{k}"), format!("<Alt>{k}")]));
    }
    // (the find bar's tooltips name the same keys)
    for (b, label, id, keys) in &ui.key_tips {
        b.set_tooltip_text(Some(&km.tip(label, id, keys)));
    }
}

/// The action a key's accelerator activates now (test mode's `key:`, as GTK does before the text has the key).
pub fn action_for_accel(ui: &Ui, accel: &str) -> Option<String> {
    let norm = |s: &str| gtk4::accelerator_parse(s).map(|(k, m)| (k.to_lower(), m));
    let want = norm(accel)?;
    let names = commands().into_iter().map(|c| c.0.to_string()).chain((1..=9).map(|k| format!("tab-{k}")));
    names.into_iter().find(|n| ui.gtk_app.accels_for_action(&format!("win.{n}")).iter().any(|a| norm(a) == Some(want)))
}

/// Menu items that show a check mark: their actions have a true/false state (`Ui::sync_menu`).
const CHECKED: &[&str] =
    &["split-right", "split-down", "two-panes", "panes-right", "panes-down", "results-other-pane", "wrap", "line-numbers", "show-whitespace", "spell-check", "title-bar-tabs", "close-with-last-tab", "close-tags", "drag-text", "find-close-on-leave", "find-per-tab", "multi-cursor", "theme-system", "theme-light", "theme-dark", "eol-lf", "eol-crlf", "read-only", "restore-session", "structure-panel", "path-bar", "lang-for-ending", "reopen-where-left", "hide-menu-bar", "bars-at-bottom", "scrollbar-by-text"];

fn actions(ui: &Rc<Ui>) {
    // (in place of the window's own "win" group: menus and shortcuts find these the same way)
    ui.window.insert_action_group("win", Some(&ui.win_actions));
    for (name, cmd, _) in commands() {
        let a = if CHECKED.contains(&name) {
            gio::SimpleAction::new_stateful(name, None, &false.to_variant())
        } else {
            gio::SimpleAction::new(name, None)
        };
        a.connect_activate(move |_, _| {
            if let Some(ui) = get_ui() {
                ui.command(cmd);
            }
        });
        ui.win_actions.add_action(&a);
    }
    for k in 1..=9usize {
        let name = format!("tab-{k}");
        let a = gio::SimpleAction::new(&name, None);
        a.connect_activate(move |_, _| {
            if let Some(ui) = get_ui() {
                ui.command(Cmd::GoTab(k));
            }
        });
        ui.win_actions.add_action(&a);
    }
    set_accels(ui);
    // (the text's menu's Open “name”, with the place it's about)
    let open_at = gio::SimpleAction::new("open-at", Some(glib::VariantTy::UINT64));
    open_at.connect_activate(|_, v| {
        if let (Some(ui), Some(p)) = (get_ui(), v.and_then(|v| v.get::<u64>())) {
            ui.command(Cmd::OpenAt(p));
        }
    });
    ui.win_actions.add_action(&open_at);
    // (its state is the tab's language: the menu shows a dot at that one)
    let lang = gio::SimpleAction::new_stateful("set-lang", Some(glib::VariantTy::STRING), &"".to_variant());
    lang.connect_activate(|_, v| {
        let Some(label) = v.and_then(|v| v.get::<String>()) else { return };
        if let (Some(ui), Some(&l)) = (get_ui(), Lang::ALL.iter().find(|l| l.label() == label)) {
            ui.command(Cmd::SetLang(l));
        }
    });
    ui.win_actions.add_action(&lang);
    // Values picked from a list (their state is the one in use: the menu shows a dot at it)
    let valued = |name: &str, ty: &glib::VariantTy, state: glib::Variant, f: fn(&Ui, &glib::Variant)| {
        let a = gio::SimpleAction::new_stateful(name, Some(ty), &state);
        a.connect_activate(move |_, v| {
            if let (Some(ui), Some(v)) = (get_ui(), v) {
                f(&ui, v);
            }
        });
        ui.win_actions.add_action(&a);
    };
    valued("save-encoding", glib::VariantTy::STRING, "utf8".to_variant(), |ui, v| {
        if let Some(&(e, _)) = v.get::<String>().and_then(|k| ENCODINGS.iter().find(|(_, x)| *x == k)) {
            ui.command(Cmd::SaveEncoding(e));
        }
    });
    valued("reopen-encoding", glib::VariantTy::STRING, "".to_variant(), |ui, v| {
        if let Some(&(e, _)) = v.get::<String>().and_then(|k| ENCODINGS.iter().find(|(_, x)| *x == k)) {
            ui.command(Cmd::ReopenEncoding(e));
        }
    });
    valued("indent", glib::VariantTy::STRING, "spaces".to_variant(), |ui, v| {
        ui.command(Cmd::IndentSpaces(v.get::<String>().as_deref() != Some("tabs")));
    });
    valued("tab-size", glib::VariantTy::INT32, 4i32.to_variant(), |ui, v| {
        if let Some(n) = v.get::<i32>() {
            ui.command(Cmd::TabSize(n.clamp(1, 16) as u32));
        }
    });
    valued("json-indent", glib::VariantTy::INT32, 2i32.to_variant(), |ui, v| {
        if let Some(n) = v.get::<i32>() {
            ui.command(Cmd::JsonIndent(n.clamp(1, 8) as u32));
        }
    });
    valued("enter-mode", glib::VariantTy::STRING, "next".to_variant(), |ui, v| {
        if let Some(m) = v.get::<String>().and_then(|n| crate::edit::OnEnter::from_name(&n)) {
            ui.command(Cmd::EnterMode(m));
        }
    });
    valued("ui-size", glib::VariantTy::INT32, 0i32.to_variant(), |ui, v| {
        if let Some(n) = v.get::<i32>() {
            ui.command(Cmd::UiSize(n.clamp(0, 200) as u32));
        }
    });
    valued("font-size", glib::VariantTy::INT32, 11i32.to_variant(), |ui, v| {
        if let Some(n) = v.get::<i32>() {
            ui.command(Cmd::FontSize(n.clamp(6, 72) as u8));
        }
    });
    valued("font", glib::VariantTy::STRING, "".to_variant(), |ui, v| {
        if let Some(f) = v.get::<String>() {
            ui.with(|a| {
                a.settings.font = f;
                a.settings.save();
                a.restyle = true;
                a.dirty_view = true;
            });
        }
    });
    valued("show-tab", glib::VariantTy::INT32, 0i32.to_variant(), |ui, v| {
        if let Some(i) = v.get::<i32>() {
            ui.command(Cmd::ShowTab(i.max(0) as usize));
        }
    });
    // (a tab's menu → Show beside: the tab shown beside the one with this id)
    let beside = gio::SimpleAction::new("show-beside", Some(glib::VariantTy::INT64));
    beside.connect_activate(|_, v| {
        let Some(id) = v.and_then(|v| v.get::<i64>()) else { return };
        if let Some(ui) = get_ui() {
            ui.with(|a| a.show_beside(id as u64));
        }
    });
    ui.win_actions.add_action(&beside);
    let recent = gio::SimpleAction::new("open-recent", Some(glib::VariantTy::STRING));
    recent.connect_activate(|_, v| {
        let Some(p) = v.and_then(|v| v.get::<String>()) else { return };
        if let Some(ui) = get_ui() {
            ui.with(|a| a.open_paths(&[PathBuf::from(p)]));
        }
    });
    ui.win_actions.add_action(&recent);
}

/// Menu items shown only while their action is on: JSON's and XML's for those files (as on Windows), and Settings'
/// Open files with Slate… or Stop opening files with Slate…, whichever applies (`Ui::sync_menu`).
const SHOWN_WHEN_ON: &[&str] =
    &["json-format", "json-minify", "json-check", "xml-format", "xml-minify", "xml-check", "csv-check", "csv-sort", "csv-sort-desc", "make-default", "stop-default"];

fn section(items: &[(&str, &str)]) -> gio::Menu {
    let commands = commands();
    let m = gio::Menu::new();
    for (label, action) in items {
        let item = gio::MenuItem::new(Some(label), Some(&format!("win.{action}")));
        // GTK shows no shortcut for an action that has more than one (New tab, Redo, Zoom in): the first is the one
        // shown, as on Windows. Format JSON and Format XML show Format's.
        if let Some((_, _, accels)) = commands.iter().find(|(n, _, a)| n == action && a.len() > 1) {
            item.set_attribute_value("accel", Some(&accels[0].to_variant()));
        }
        if matches!(*action, "json-format" | "xml-format") {
            item.set_attribute_value("accel", Some(&"<Shift><Alt>f".to_variant()));
        }
        if SHOWN_WHEN_ON.contains(action) {
            item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
        }
        m.append_item(&item);
    }
    m
}

thread_local! {
    /// While `open_menu_soon` waits: which menu bar item's menu it opens (Left and Right meanwhile move it on, rather
    /// than the caret in the text).
    static MENU_NEXT: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Left and Right in an open menu go to the menu beside it, as GTK's own would: but GTK closes the one and opens the
/// other in the same step, and on Wayland the second can't show while the compositor still has the first (a grabbing
/// popup's parent must be the top one: "Tried to map a grabbing popup with a non-top most parent"). No menu showed,
/// and from then on the menus didn't open, by key or click, nor did clicks in the text move the caret, until Slate was
/// started again (the 2026-11-21 audit, on GNOME). Here the open one is closed, and the next opened a moment later, as
/// Alt and its letter open it (`open_menu_soon`). A key that opens or closes a submenu stays GTK's (`child_focus` takes
/// it first).
fn menus_beside(window: &gtk4::ApplicationWindow, items: &[gtk4::Widget]) {
    let n = items.len();
    let weak: Rc<Vec<glib::WeakRef<gtk4::Widget>>> = Rc::new(items.iter().map(|w| w.downgrade()).collect());
    let step = move |i: usize, right: bool| if right { (i + 1) % n } else { (i + n - 1) % n };
    let mods = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SHIFT_MASK;
    let arrow = |key: gdk::Key| match key {
        gdk::Key::Right | gdk::Key::KP_Right => Some(true),
        gdk::Key::Left | gdk::Key::KP_Left => Some(false),
        _ => None,
    };
    for (k, item) in items.iter().enumerate() {
        let Some(pop) = popover_of(item) else { continue };
        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let (me, weak) = (pop.downgrade(), weak.clone());
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(right) = arrow(key) else { return glib::Propagation::Proceed };
            let Some(pop) = me.upgrade().filter(|_| !state.intersects(mods) && n > 1) else {
                return glib::Propagation::Proceed;
            };
            // (Right on an item with a submenu opens it, and Left in a submenu goes back: GTK's. Left at the top asked
            // of GTK closed the menu, with a Gtk-CRITICAL, on an item with a submenu.)
            if right && pop.child_focus(gtk4::DirectionType::Right) {
                return glib::Propagation::Stop;
            }
            let page = pop.property::<Option<glib::GString>>("visible-submenu");
            if !right && page.is_some_and(|p| p != "main") {
                return glib::Propagation::Proceed;
            }
            pop.popdown();
            MENU_NEXT.set(Some(step(k, right)));
            open_menu_soon(weak.clone(), 5);
            glib::Propagation::Stop
        });
        pop.add_controller(keys);
    }
    // (while the next menu is on its way: Left and Right go on from it, Esc forgets it)
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    keys.connect_key_pressed(move |_, key, _, state| {
        let Some(i) = MENU_NEXT.get() else { return glib::Propagation::Proceed };
        match arrow(key) {
            Some(right) if !state.intersects(mods) => MENU_NEXT.set(Some(step(i, right))),
            _ if key == gdk::Key::Escape => MENU_NEXT.set(None),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    window.add_controller(keys);
}

/// Settings → Hide the menu bar (issue #10): Alt on its own opens the first menu, Alt and a menu's letter that menu (a
/// hidden menu bar's letters aren't GTK's), the bar showing while one is; it hides again once they're all closed.
fn hidden_menu_keys(ui: &Rc<Ui>) {
    let alt = |k: gdk::Key| matches!(k, gdk::Key::Alt_L | gdk::Key::Alt_R | gdk::Key::Meta_L | gdk::Key::Meta_R);
    let others = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::SUPER_MASK;
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    keys.connect_key_pressed(move |_, key, _, state| {
        let Some(ui) = get_ui() else { return glib::Propagation::Proceed };
        ui.alt_alone.set(alt(key) && !state.intersects(others));
        let hidden = ui.app.try_borrow().is_ok_and(|a| a.settings.hide_menu_bar) && !ui.menu_row.is_visible();
        // (the find box's own Alt keys come first: Alt+S, Alt+H…)
        let in_find = GtkWindowExt::focus(&ui.window).is_some_and(|f| f.is_ancestor(&ui.find_box));
        if !hidden || in_find || !state.contains(gdk::ModifierType::ALT_MASK) || state.intersects(others) {
            return glib::Propagation::Proceed;
        }
        // (the letters of _File, _Edit, _View, F_ormat, _Settings, _Help)
        let i = match key.to_lower() {
            gdk::Key::f => 0,
            gdk::Key::e => 1,
            gdk::Key::v => 2,
            gdk::Key::o => 3,
            gdk::Key::s => 4,
            gdk::Key::h => 5,
            _ => return glib::Propagation::Proceed,
        };
        ui.open_hidden_menu(i);
        glib::Propagation::Stop
    });
    keys.connect_key_released(move |_, key, _, _| {
        let Some(ui) = get_ui() else { return };
        if alt(key) && ui.alt_alone.replace(false) && ui.app.try_borrow().is_ok_and(|a| a.settings.hide_menu_bar) {
            ui.open_hidden_menu(0);
        }
    });
    ui.window.add_controller(keys);
    // (Alt held for something else: a click or a drag with it (a column selection), the wheel, or Alt+Tab away and back
    // (its release comes once the window is back): its release opens nothing)
    let others = gtk4::EventControllerLegacy::new();
    others.set_propagation_phase(gtk4::PropagationPhase::Capture);
    others.connect_event(|_, ev| {
        use gdk::EventType as T;
        if matches!(ev.event_type(), T::ButtonPress | T::Scroll | T::TouchBegin) {
            if let Some(ui) = get_ui() {
                ui.alt_alone.set(false);
            }
        }
        glib::Propagation::Proceed
    });
    ui.window.add_controller(others);
    ui.window.connect_is_active_notify(|w| {
        if !w.is_active() {
            if let Some(ui) = get_ui() {
                ui.alt_alone.set(false);
            }
        }
    });
    // (each menu closing: hidden again, unless another opens)
    for w in ui.menu_items.iter().filter_map(|w| w.upgrade()) {
        if let Some(pop) = popover_of(&w) {
            pop.connect_closed(|_| {
                glib::timeout_add_local_once(Duration::from_millis(300), || {
                    if let Some(ui) = get_ui() {
                        ui.hide_menu_row_if_idle();
                    }
                });
            });
        }
    }
}

/// Calls `f` once for each menu of the menu bar and each of their submenus (`true` for a submenu), as each first opens
/// (a submenu is made anew when its items change).
fn each_menu(ui: &Rc<Ui>, f: impl Fn(&gtk4::Popover, bool) + 'static) {
    let f = Rc::new(f);
    let watched: Rc<RefCell<Vec<glib::WeakRef<gtk4::Popover>>>> = Rc::default();
    for w in ui.menu_items.iter().filter_map(|w| w.upgrade()) {
        let Some(pop) = popover_of(&w) else { continue };
        let (f, watched) = (f.clone(), watched.clone());
        pop.connect_map(move |pop| {
            let top: &gtk4::Popover = pop.upcast_ref();
            let mut all = Vec::new();
            popovers_in(top.upcast_ref(), &mut all);
            all.push(top.clone());
            let mut list = watched.borrow_mut();
            list.retain(|p| p.upgrade().is_some());
            for p in all {
                if !list.iter().any(|q| q.upgrade().as_ref() == Some(&p)) {
                    list.push(p.downgrade());
                    f(&p, &p != top);
                }
            }
        });
    }
}

/// A submenu the compositor refused to show stayed shown to GTK, so its item did nothing ever after, clicked or not:
/// hidden again, the next click opens it. (GNOME refuses one opened by hovering while the menu's only input serial is
/// a key's that came before the menu took the keyboard, as with the hidden menu bar's menus, opened once Alt+S is up:
/// the click's own serial is a new one.)
fn refused_submenus(ui: &Rc<Ui>) {
    each_menu(ui, |p, sub| {
        if !sub {
            return;
        }
        // (shown, it's mapped before this runs; one the compositor refused isn't)
        p.connect_visible_notify(|sub| {
            if sub.is_visible() && !sub.is_mapped() {
                let sub = sub.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(sub) = sub.upgrade()
                        && sub.is_visible()
                        && !sub.is_mapped()
                    {
                        sub.set_visible(false);
                    }
                });
            }
        });
    });
}

/// An item chosen in a submenu could set GTK's menu bar switching between two of its menus without end on GNOME,
/// the window busy and looking frozen (0.19 too: View → Zoom → Reset zoom with the mouse; the beta's Settings →
/// Interface text size → 125%). As the submenu closed, GTK took the pointer's last place in it for a place in the
/// window: at some heights the menu bar's row, whose item there then opened its menu, the menu it closed still open
/// at that moment; and back. So from a click or key in a menu, before GTK acts on it, the menu bar ignores the
/// pointer until it really moves (a motion repeating the last place doesn't count) or something is clicked.
fn menus_close_quietly(ui: &Rc<Ui>) {
    // (where the pointer was last seen since the menu bar stopped taking it, and whether it was last in a menu)
    let seen: Rc<RefCell<Option<(gdk::Surface, f64, f64)>>> = Rc::default();
    let inside: Rc<Cell<bool>> = Rc::default();
    let watch = move |w: &gtk4::Widget| {
        let (seen, inside) = (seen.clone(), inside.clone());
        let input = gtk4::EventControllerLegacy::new();
        input.set_propagation_phase(gtk4::PropagationPhase::Capture);
        input.connect_event(move |_, ev| {
            quiet_menu_bar(ev, &seen, &inside);
            glib::Propagation::Proceed
        });
        w.add_controller(input);
    };
    watch(ui.window.upcast_ref());
    // (a menu's events stop at it while it has the pointer grabbed)
    each_menu(ui, move |p, _| watch(p.upcast_ref()));
}

/// `menus_close_quietly`'s rule. Only a pointer last seen in a menu has a place GTK may take for the window's once
/// that menu is gone: one resting on the menu bar (a menu opened there, then Esc) leaves it as it is, so a click
/// there at once works.
fn quiet_menu_bar(ev: &gdk::Event, seen: &RefCell<Option<(gdk::Surface, f64, f64)>>, inside: &Cell<bool>) {
    use gdk::EventType as T;
    let Some(ui) = get_ui() else { return };
    let row = &ui.menu_row;
    let in_menu = ev.surface().is_some_and(|s| Some(&s) != ui.window.surface().as_ref());
    if matches!(ev.event_type(), T::MotionNotify | T::EnterNotify) {
        inside.set(in_menu);
    }
    match ev.event_type() {
        T::KeyPress => ui.key_in_window.set(!in_menu),
        T::ButtonPress | T::ButtonRelease | T::TouchBegin => ui.key_in_window.set(false),
        _ => {}
    }
    match ev.event_type() {
        T::ButtonPress | T::ButtonRelease | T::KeyPress | T::TouchBegin | T::TouchEnd if in_menu && inside.get() => {
            row.set_can_target(false);
            seen.replace(None);
        }
        T::MotionNotify if !row.can_target() => {
            let (Some(s), Some((x, y))) = (ev.surface(), ev.position()) else { return };
            let moved = seen.borrow().as_ref().is_some_and(|(s0, x0, y0)| *s0 == s && ((x - x0).abs() > 0.5 || (y - y0).abs() > 0.5));
            if moved {
                row.set_can_target(true);
            } else {
                seen.replace(Some((s, x, y)));
            }
        }
        T::ButtonPress | T::TouchBegin if !in_menu => row.set_can_target(true),
        _ => {}
    }
}

/// The popovers under `w`, the deepest first.
fn popovers_in(w: &gtk4::Widget, out: &mut Vec<gtk4::Popover>) {
    let mut child = w.first_child();
    while let Some(c) = child {
        child = c.next_sibling();
        popovers_in(&c, out);
        if let Ok(p) = c.downcast::<gtk4::Popover>() {
            out.push(p);
        }
    }
}

/// Shows a menu just made. A moment later: GTK adds the lines between its sections once it's idle, and a menu shown
/// before that is as high as its items alone (GTK 4.8: its last ones had to be scrolled to).
fn popup_soon(pop: &gtk4::PopoverMenu) {
    let pop = pop.clone();
    glib::idle_add_local_once(move || {
        if pop.parent().is_some() {
            pop.popup();
        }
    });
}

/// A menu bar item's menu.
fn popover_of(item: &gtk4::Widget) -> Option<gtk4::PopoverMenu> {
    let mut child = item.first_child();
    while let Some(w) = child {
        child = w.next_sibling();
        if let Ok(pop) = w.downcast::<gtk4::PopoverMenu>() {
            return Some(pop);
        }
    }
    None
}

/// Opens the menu of the menu bar item `MENU_NEXT` says once the compositor has let the one before go: 120 ms after it
/// closed was enough on GNOME in a VM, 30 ms never and 60 ms not always. A menu that still didn't show (GTK has it
/// shown, the screen doesn't) is closed again and tried a little later (`tries` times in all), so a slower machine gets
/// it too (a run with a 40 ms wait took two tries each time, and showed every one).
fn open_menu_soon(items: Rc<Vec<glib::WeakRef<gtk4::Widget>>>, tries: u32) {
    glib::timeout_add_local_once(Duration::from_millis(120), move || {
        // (taken by an earlier timer, or Esc: nothing to do)
        let Some(i) = MENU_NEXT.take() else { return };
        let Some(w) = items.get(i).and_then(|w| w.upgrade()) else { return };
        w.activate();
        glib::timeout_add_local_once(Duration::from_millis(80), move || {
            let Some(pop) = popover_of(&w) else { return };
            if pop.is_visible() && !pop.is_mapped() && tries > 1 {
                pop.popdown();
                if MENU_NEXT.get().is_none() {
                    MENU_NEXT.set(Some(i));
                }
                open_menu_soon(items, tries - 1);
            }
        });
    });
}

fn menu_model(recent: &gio::Menu, close: &gio::Menu, format_extra: &gio::Menu, view_extra: &gio::Menu, lang_extra: &gio::Menu, fonts: &[String]) -> gio::Menu {
    let bar = gio::Menu::new();
    let file = gio::Menu::new();
    let open = section(&[("New tab", "new-tab"), ("Open…", "open"), ("Open selected file or link", "open-selection")]);
    open.append_submenu(Some("Open recent"), recent);
    open.append_section(None, &section(&[("Reopen closed tab", "reopen-closed")]));
    file.append_section(None, &open);
    file.append_section(None, &section(&[("Save", "save"), ("Save as…", "save-as"), ("Save all", "save-all")]));
    file.append_section(None, &section(&[("Print…", "print"), ("Print preview…", "print-preview"), ("Page setup…", "page-setup")]));
    file.append_section(
        None,
        &section(&[("Reload from disk", "reload"), ("Show in folder", "reveal-file"), ("Copy file path", "copy-path"), ("Read only", "read-only")]),
    );
    file.append_section(
        None,
        close,
    );
    file.append_section(None, &section(&[("Quit", "quit")]));
    bar.append_submenu(Some("_File"), &file);
    // Edit: the find bar's searches together, the rest in submenus (discussion #19)
    let edit = gio::Menu::new();
    edit.append_section(None, &section(&[("Undo", "undo"), ("Redo", "redo")]));
    let clip = section(&[("Cut", "cut"), ("Copy", "copy"), ("Paste", "paste")]);
    clip.append_submenu(Some("Insert"), &section(&[("File name", "insert-filename"), ("Time/date", "date-time")]));
    edit.append_section(None, &clip);
    // (each opens the find bar with Enter set to it)
    edit.append_section(
        None,
        &section(&[
            ("Find…", "find"),
            ("Find in all tabs…", "find-in-tabs"),
            ("Find in files…", "find-in-files"),
            ("Show only matching lines…", "filter-lines"),
            ("Search again", "search-again"),
        ]),
    );
    edit.append_section(None, &section(&[("Replace…", "replace"), ("Replace in all tabs…", "replace-in-tabs")]));
    let go = section(&[("Line…", "goto-line")]);
    go.append_section(None, &section(&[("Next match", "find-next"), ("Previous match", "find-prev")]));
    go.append_section(None, &section(&[("Back (where the caret jumped from)", "go-back"), ("Forward", "go-forward")]));
    go.append_section(
        None,
        &section(&[
            ("Next bookmark", "next-bookmark"),
            ("Previous bookmark", "prev-bookmark"),
            ("Next word spelled wrong", "next-misspelling"),
            ("Matching bracket", "goto-bracket"),
        ]),
    );
    let more = gio::Menu::new();
    more.append_submenu(Some("Go to"), &go);
    let select = section(&[("Word", "select-word"), ("Inside brackets", "select-brackets"), ("Line down", "select-line-down"), ("Line up", "select-line-up"), ("All", "select-all")]);
    more.append_submenu(Some("Select"), &select);
    let carets = gio::Menu::new();
    carets.append_section(None, &section(&[("Use multiple cursors (Ctrl+click)", "multi-cursor")]));
    carets.append_section(
        None,
        &section(&[
            ("Add cursor above", "add-cursor-above"),
            ("Add cursor below", "add-cursor-below"),
            ("Add next match", "add-next-match"),
            ("Skip to next match", "skip-match"),
            ("Select all matches", "all-matches"),
            ("Cursors at line starts", "cursors-at-line-starts"),
            ("Cursors at line ends", "cursors-at-line-ends"),
            ("Remove last cursor", "remove-last-cursor"),
        ]),
    );
    more.append_submenu(Some("Multiple cursors"), &carets);
    let case = section(&[("UPPERCASE", "upper"), ("lowercase", "lower"), ("Title Case", "title-case")]);
    more.append_submenu(Some("Change case"), &case);
    let lines = section(&[
        ("Delete", "delete-line"),
        ("Duplicate", "duplicate-line"),
        ("Join", "join-lines"),
        ("Trim spaces at the ends", "trim"),
    ]);
    lines.append_section(None, &section(&[("Move up", "move-line-up"), ("Move down", "move-line-down")]));
    // (numbers by their value: -10, -2, 0.5, 3, 10)
    lines.append_section(None, &section(&[("Sort A to Z", "sort-asc"), ("Sort Z to A", "sort-desc")]));
    lines.append_section(None, &section(&[("Remove blank lines", "remove-blank"), ("Remove duplicate lines", "dedupe")]));
    more.append_submenu(Some("Lines"), &lines);
    let toggle = section(&[("Comment", "toggle-comment"), ("Bookmark", "toggle-bookmark")]);
    toggle.append_section(None, &section(&[("Clear bookmarks", "clear-bookmarks")]));
    more.append_submenu(Some("Toggle"), &toggle);
    edit.append_section(None, &more);
    bar.append_submenu(Some("_Edit"), &edit);
    // View: what the text shows; how Slate looks and works is under Settings (issue #14)
    let view = gio::Menu::new();
    view.append_section(None, &section(&[("Word wrap", "wrap"), ("Show whitespace", "show-whitespace"), ("Spell check", "spell-check")]));
    view.append_section(None, view_extra);
    // (the find box's Alt+H, and taking them away: discussion #19)
    view.append_section(
        None,
        &section(&[("Highlight the search", "highlight-search"), ("Remove the search's highlight", "unhighlight-search"), ("Clear all highlights", "clear-highlights")]),
    );
    let last = gio::Menu::new();
    // (discussion #27: two files, each side with its tabs; one file in two views)
    let split =
        section(&[("Split right (side by side)", "split-right"), ("Split down (one above the other)", "split-down")]);
    split.append_section(
        None,
        &section(&[
            ("Switch to the other view", "other-view"),
            ("Make this view bigger", "view-bigger"),
            ("Make this view smaller", "view-smaller"),
        ]),
    );
    let close = section(&[("Close this view", "close-view"), ("Close the other view", "close-other-view")]);
    split.append_section(None, &close);
    let panes = section(&[("Two panes", "two-panes")]);
    panes.append_section(
        None,
        &section(&[("Side by side", "panes-right"), ("One above the other", "panes-down"), ("Swap sides", "swap-panes")]),
    );
    panes.append_section(
        None,
        &section(&[
            ("Switch to the other pane", "other-view"),
            ("Move this tab to the other pane", "move-to-other-view"),
            ("Make this pane bigger", "view-bigger"),
            ("Make this pane smaller", "view-smaller"),
        ]),
    );
    panes.append_section(None, &section(&[("Close this pane", "close-view"), ("Close the other pane", "close-other-view")]));
    last.append_submenu(Some("Split view"), &panes);
    last.append_submenu(Some("Split this tab"), &split);
    let zoom = section(&[("Zoom in", "zoom-in"), ("Zoom out", "zoom-out"), ("Reset zoom", "zoom-reset")]);
    last.append_submenu(Some("Zoom"), &zoom);
    last.append_section(None, &section(&[("Character at the caret", "char-info")]));
    view.append_section(None, &last);
    bar.append_submenu(Some("_View"), &view);
    let format = gio::Menu::new();
    format.append_section(None, &section(&[("Format JSON", "json-format"), ("Minify JSON", "json-minify"), ("Check JSON", "json-check")]));
    format.append_section(None, &section(&[("Format XML", "xml-format"), ("Minify XML", "xml-minify"), ("Check XML", "xml-check")]));
    format.append_section(
        None,
        &section(&[("Check CSV / TSV", "csv-check"), ("Sort by this column, A to Z", "csv-sort"), ("Sort by this column, Z to A", "csv-sort-desc")]),
    );
    format.append_section(None, format_extra);
    let convert = gio::Menu::new();
    for group in [&[Conv::Base64Encode, Conv::Base64Decode][..], &[Conv::UrlEncode, Conv::UrlDecode], &[Conv::JsonEscape, Conv::JsonUnescape], &[Conv::Sha256]] {
        let m = gio::Menu::new();
        for c in group {
            m.append(Some(c.label()), Some(&format!("win.convert-{}", c.key())));
        }
        convert.append_section(None, &m);
    }
    let rest = gio::Menu::new();
    rest.append_submenu(Some("Convert"), &convert);
    let lang = lang_menu();
    lang.append_section(None, lang_extra);
    rest.append_submenu(Some("Language"), &lang);
    rest.append_submenu(Some("Line endings"), &eol_menu());
    rest.append_submenu(Some("Encoding"), &encoding_menu());
    rest.append_submenu(Some("Indentation"), &indent_menu());
    format.append_section(None, &rest);
    bar.append_submenu(Some("F_ormat"), &format);
    // Settings: how Slate looks and works (issue #14)
    let settings = gio::Menu::new();
    let looks = section(&[
        ("Line numbers", "line-numbers"),
        ("Tabs in the title bar", "title-bar-tabs"),
        ("Hide the menu bar", "hide-menu-bar"),
        ("Size the scrollbar by the text on screen", "scrollbar-by-text"),
    ]);
    let find_bar = section(&[
        ("Close when you click in the text", "find-close-on-leave"),
        ("One for each tab", "find-per-tab"),
        ("At the bottom (notices too)", "bars-at-bottom"),
    ]);
    let sizes = gio::Menu::new();
    sizes.append_item(&valued_item("As the desktop has it", "ui-size", 0i32));
    for n in [100i32, 125, 150, 175, 200] {
        sizes.append_item(&valued_item(&format!("{n}%"), "ui-size", n));
    }
    looks.append_submenu(Some("Interface text size"), &sizes);
    looks.append_submenu(Some("Find bar"), &find_bar);
    looks.append_submenu(Some("Font"), &font_menu(fonts));
    let theme = section(&[("Use system setting", "theme-system"), ("Light", "theme-light"), ("Dark", "theme-dark")]);
    looks.append_submenu(Some("Theme"), &theme);
    settings.append_section(None, &looks);
    settings.append_section(
        None,
        &section(&[
            ("Close HTML and XML tags as you type", "close-tags"),
            ("Drag selected text to move it", "drag-text"),
            ("Open results in the other pane", "results-other-pane"),
            ("Close Slate with the last tab", "close-with-last-tab"),
            ("Restore last session", "restore-session"),
            ("Reopen files where you left them", "reopen-where-left"),
        ]),
    );
    settings.append_section(
        None,
        &section(&[
            ("Change keyboard shortcuts…", "change-shortcuts"),
            ("Open files with Slate…", "make-default"),
            ("Stop opening files with Slate…", "stop-default"),
            ("Open settings folder", "open-data-folder"),
        ]),
    );
    bar.append_submenu(Some("_Settings"), &settings);
    let help = gio::Menu::new();
    help.append_section(None, &section(&[("Keyboard shortcuts", "shortcuts")]));
    help.append_section(None, &section(&[("Report a problem…", "report-problem")]));
    help.append_section(None, &section(&[("About Slate", "about")]));
    bar.append_submenu(Some("_Help"), &help);
    bar
}

fn eol_menu() -> gio::Menu {
    section(&[("Windows (CRLF)", "eol-crlf"), ("Unix (LF)", "eol-lf")])
}

/// A menu's item labels, those in its sections too (a section's own label in brackets), for tests.
fn menu_labels(menu: &gio::Menu) -> Vec<String> {
    // (a submenu's items as "<submenu> > <item>", as on Windows)
    fn add(m: &gio::MenuModel, within: &str, v: &mut Vec<String>) {
        for k in 0..m.n_items() {
            let label = m.item_attribute_value(k, "label", None).and_then(|v| v.get::<String>());
            if let Some(s) = m.item_link(k, "section") {
                if let Some(l) = label {
                    v.push(format!("[{l}]"));
                }
                add(&s, within, v);
            } else if let Some(s) = m.item_link(k, "submenu") {
                add(&s, &format!("{within}{} > ", label.unwrap_or_default()), v);
            } else if let Some(l) = label {
                v.push(format!("{within}{l}"));
            }
        }
    }
    let mut v = Vec::new();
    add(menu.upcast_ref(), "", &mut v);
    v
}

/// A menu item that runs action `action` with `target` (the action's state shows which is in use).
/// The find bar's list of what Enter does (`win.enter-mode`, whose state is the one in use).
fn enter_menu() -> gio::Menu {
    let m = gio::Menu::new();
    for e in crate::edit::OnEnter::ALL {
        m.append_item(&valued_item(&e.menu_label().replace('&', ""), "enter-mode", e.name().to_string()));
    }
    m
}

fn valued_item<T: ToVariant>(label: &str, action: &str, target: T) -> gio::MenuItem {
    let item = gio::MenuItem::new(Some(label), None);
    item.set_action_and_target_value(Some(&format!("win.{action}")), Some(&target.to_variant()));
    item
}

/// Format → Encoding (also the status bar's): what the text is saved with, and its file read again as another.
fn encoding_menu() -> gio::Menu {
    let m = gio::Menu::new();
    let save = gio::Menu::new();
    for &(e, k) in ENCODINGS {
        save.append_item(&valued_item(&e.label(), "save-encoding", k));
    }
    m.append_section(Some("Save with"), &save);
    let reopen = gio::Menu::new();
    for &(e, k) in ENCODINGS.iter().filter(|(e, _)| *e != Encoding::Utf8Bom) {
        reopen.append_item(&valued_item(&e.label(), "reopen-encoding", k));
    }
    m.append_section(Some("Reopen as"), &reopen);
    m
}

/// Format → Indentation (also the status bar's).
fn indent_menu() -> gio::Menu {
    let m = gio::Menu::new();
    let kind = gio::Menu::new();
    kind.append_item(&valued_item("Spaces", "indent", "spaces"));
    kind.append_item(&valued_item("Tabs", "indent", "tabs"));
    m.append_section(None, &kind);
    let width = gio::Menu::new();
    for n in [2i32, 4, 8] {
        width.append_item(&valued_item(&format!("Width {n}"), "tab-size", n));
    }
    m.append_section(None, &width);
    m
}

/// Settings → Font: the monospaced families, and sizes.
fn font_menu(fonts: &[String]) -> gio::Menu {
    let m = gio::Menu::new();
    let families = gio::Menu::new();
    for f in fonts {
        // (an underscore would be taken for an access key)
        families.append_item(&valued_item(&f.replace('_', "__"), "font", f.as_str()));
    }
    m.append_section(None, &families);
    let sizes = gio::Menu::new();
    for n in [9i32, 10, 11, 12, 14, 16, 18, 20, 24] {
        sizes.append_item(&valued_item(&format!("{n} pt"), "font-size", n));
    }
    m.append_section(None, &sizes);
    m
}

/// File → Open recent: the files opened last (`Ui::sync_menu` keeps it current).
fn fill_recent(menu: &gio::Menu, recent: &[PathBuf]) {
    menu.remove_all();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    for p in recent {
        // (a name that isn't UTF-8 can't be a menu's target)
        let Some(target) = p.to_str() else { continue };
        let shown = match home.as_ref().and_then(|h| p.strip_prefix(h).ok()) {
            Some(rest) => format!("~/{}", rest.display()),
            None => p.display().to_string(),
        };
        // (an underscore would be taken for an access key)
        let item = gio::MenuItem::new(Some(&shown.replace('_', "__")), None);
        item.set_action_and_target_value(Some("win.open-recent"), Some(&target.to_variant()));
        menu.append_item(&item);
    }
    if menu.n_items() == 0 {
        menu.append(Some("No recent files"), None);
    } else {
        menu.append_section(None, &section(&[("Clear list", "clear-recent")]));
    }
}

fn lang_menu() -> gio::Menu {
    let m = gio::Menu::new();
    let mut langs: Vec<Lang> = Lang::ALL.to_vec();
    langs.sort_by_key(|l| (*l != Lang::Plain, l.label().to_ascii_lowercase()));
    for l in langs {
        let item = gio::MenuItem::new(Some(l.label()), None);
        item.set_action_and_target_value(Some("win.set-lang"), Some(&l.label().to_variant()));
        m.append_item(&item);
    }
    m
}

const SHORTCUTS: &str = "Slate keyboard shortcuts (Settings → Change keyboard shortcuts… gives commands other keys)

  Ctrl+N / Ctrl+T          New tab
  Ctrl+O                   Open
  Ctrl+S / Ctrl+Shift+S    Save / Save as
  Ctrl+Alt+S               Save all
  Ctrl+P                   Print
  Ctrl+W / Ctrl+Shift+T    Close tab / reopen the tab closed last
  Ctrl+Tab, Ctrl+PgDn      Next tab (Ctrl+Shift+Tab, Ctrl+PgUp: previous)
  Ctrl+1 … Ctrl+9          Go to a tab (9: the last; Alt+1 … Alt+9 too)
  Ctrl+Q                   Quit

  Ctrl+Z / Ctrl+Y          Undo / redo (Ctrl+Shift+Z: redo too)
  Ctrl+X, C, V, A          Cut, copy, paste, select all (with nothing selected: the line)
  Ctrl+F / Ctrl+H          Find / replace
  F3 / Shift+F3            Next / previous match (in the find box: Enter / Shift+Enter)
  Ctrl+Alt+Enter           Replace all
  Alt+C / Alt+W / Alt+R    Match case / whole word / regular expression (in the find box)
  Alt+S                    Find in selection (in the find box)
  Alt+A                    Next / previous match through all open tabs (in the find box: on or off)
  Alt+H                    Highlight the search in every tab, in a color of its own (in the find box)
  Ctrl+Shift+F             Find in files (the folder of the tab's file, and its folders)
  F7                       Next word spelled wrong (with its suggestions)
  Alt+drag, Shift+Alt+arrows  Column selection (type, paste, delete on every line)
  Ctrl+click               Add or take away a cursor (with Edit → Multiple cursors on)
  Ctrl+Shift+Up / Down     A cursor above / below (multiple cursors)
  Ctrl+Shift+N / A         The next match / every match too (multiple cursors)
  Alt+[ / Alt+]            A cursor at the start / end of every selected line (multiple cursors)
  Up / Down                The searches (or replacements) before (in the find box)
  \\n  \\t                 A line break, a tab, in a regular expression's replacement
  Esc                      Close the find bar
  Alt+L                    Show only the lines with a match, in a tab of their own
                           (Enter or a double-click there goes to the line in the file)
  Ctrl+G                   Go to line
  Ctrl+M                   Go to the matching bracket (again: back)
  Ctrl+Shift+M             Select inside brackets (again: the brackets too, then the pair
                           around them)
  Ctrl+F2                  Bookmark the line (or take the bookmark off)
  F2 / Shift+F2            Next / previous bookmark
  Alt+Left / Alt+Right     Go back / forward to where the caret jumped from (any tab)
  Ctrl+/                   Toggle comment
  Ctrl+D / Ctrl+Shift+K    Duplicate / delete the line
  Ctrl+J                   Join the selected lines (or this line and the next) with spaces
  Alt+Up / Alt+Down        Move the line up / down
  Tab / Shift+Tab          Indent / outdent (with lines selected)
  Ctrl+U / Ctrl+Shift+U    lowercase / UPPERCASE
  Shift+Alt+F              Format JSON or XML
  F5                       Insert the time and date

  Alt+Z                    Word wrap
  Ctrl+Shift+O             Structure panel (JSON, XML, Markdown's and HTML's headings)
  Ctrl+\\                   Split: this file in two views, side by side (View → Split this tab)
  Ctrl+Shift+\\             Split view: two files, each side with its own tabs (again: closed)
  F6                       The other view or pane
  Alt+= / Alt+-            Make the view or pane bigger / smaller (or the keypad's + and -)
  Ctrl+W                   With one file in both views: close this view (its tab stays open)
  Ctrl+Plus / Ctrl+Minus   Zoom in / out (Ctrl+0: reset)
  Ctrl+?                   This list
";

impl Ui {
    /// Test mode: a key as if pressed in the text.
    /// Test mode: the left button pressed at `x`, `y` in the text (`n`: which click), the mouse moved there, let go.
    pub fn press_for_test(&self, n: i32, x: f64, y: f64, alt: bool, ctrl: bool) {
        self.text_pressed(1, n, x, y, false, alt, ctrl);
    }

    /// Test mode: a left click in text area `pane` (View → Split), as its events do it.
    pub fn pane_click_for_test(&self, pane: usize, x: f64, y: f64) {
        if pane != self.keyboard_pane() {
            self.with(|a| a.focus_other_view());
        }
        self.text_pressed(1, 1, x, y, false, false, false);
        self.text_released(false);
    }

    /// Test mode: the wheel over text area `pane`, `rows` rows down (up if less than 0).
    pub fn pane_wheel_for_test(&self, pane: usize, rows: f64, ctrl: bool) {
        self.scrolled(pane, gdk::ScrollUnit::Wheel, 0.0, rows / 3.0, ctrl);
    }

    /// Test mode: where the text areas are (`print:splitrects`).
    pub fn split_rects_for_test(&self) -> String {
        let k = self.keyboard_pane();
        (0..2)
            .map(|p| {
                let w = self.pane_area(p);
                let at = w.compute_bounds(&self.window).map(|b| (b.x(), b.y())).unwrap_or((0.0, 0.0));
                let mark = format!("{}{}", if p == k { "*" } else { "" }, if w.has_focus() { "f" } else { "" });
                let hidden = if w.is_drawable() { "" } else { " hidden" };
                format!("{p}{mark} {},{} {}x{}{hidden}", at.0, at.1, w.width(), w.height())
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }

    pub fn drag_for_test(&self, x: f64, y: f64) {
        self.text_dragged(x, y);
    }

    pub fn release_for_test(&self, ctrl: bool) {
        self.text_released(ctrl);
    }

    pub fn key_for_test(&self, keyval: gdk::Key, state: gdk::ModifierType) -> bool {
        self.key(keyval, state)
    }

    /// Test mode: a key as if pressed in the find box (`find`) or the replace box.
    pub fn entry_key_for_test(&self, find: bool, keyval: gdk::Key, state: gdk::ModifierType) -> bool {
        let entry = if find { &self.find_entry } else { &self.replace_entry };
        // (plain Enter: the box's activate signal, as GTK gives it)
        if matches!(keyval, gdk::Key::Return | gdk::Key::KP_Enter) && state.is_empty() {
            entry.emit_activate();
            return true;
        }
        matches!(self.entry_key(entry, find, keyval, state), glib::Propagation::Stop)
    }

    /// A key in the find box (`find`) or the replace box that does more than type.
    fn entry_key(&self, entry: &gtk4::Entry, find: bool, keyval: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        let plain = !state.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK);
        match keyval {
            // the searches (or replacements) before, newest first
            gdk::Key::Up | gdk::Key::Down if plain => {
                if let Some((text, at)) = self.with(|a| a.history_step(find, keyval == gdk::Key::Up)).flatten() {
                    entry.set_text(&text);
                    entry.select_region(0, -1);
                    self.with(|a| a.find.history_at = at);
                }
                glib::Propagation::Stop
            }
            gdk::Key::s | gdk::Key::S if state.contains(gdk::ModifierType::ALT_MASK) => {
                self.sel_btn.set_active(!self.sel_btn.is_active());
                glib::Propagation::Stop
            }
            // Match case, whole word, regular expression (as on Windows)
            gdk::Key::c | gdk::Key::C if state.contains(gdk::ModifierType::ALT_MASK) => {
                self.case_btn.set_active(!self.case_btn.is_active());
                glib::Propagation::Stop
            }
            gdk::Key::w | gdk::Key::W if state.contains(gdk::ModifierType::ALT_MASK) => {
                self.word_btn.set_active(!self.word_btn.is_active());
                glib::Propagation::Stop
            }
            gdk::Key::r | gdk::Key::R if state.contains(gdk::ModifierType::ALT_MASK) => {
                self.regex_btn.set_active(!self.regex_btn.is_active());
                glib::Propagation::Stop
            }
            gdk::Key::a | gdk::Key::A if state.contains(gdk::ModifierType::ALT_MASK) => {
                self.tabs_btn.set_active(!self.tabs_btn.is_active());
                glib::Propagation::Stop
            }
            gdk::Key::h | gdk::Key::H if state.contains(gdk::ModifierType::ALT_MASK) => {
                self.with(|a| a.toggle_highlight());
                glib::Propagation::Stop
            }
            gdk::Key::Escape => {
                // (F7, Find in all tabs or in files, or Replace in all tabs stops first)
                if !self.with(|a| a.stop_first()).unwrap_or(false) {
                    self.with(|a| a.exec(Cmd::CloseFind));
                    self.area().grab_focus();
                }
                glib::Propagation::Stop
            }
            gdk::Key::Return | gdk::Key::KP_Enter if state.contains(gdk::ModifierType::SHIFT_MASK) => {
                self.with(|a| if find { a.find_enter(true) } else { a.exec(Cmd::FindStep(false)) });
                glib::Propagation::Stop
            }
            // the list of what Enter does, as a combo box opens (with move-line-down given other keys: Alt+Down is
            // its accelerator, which `command` takes here)
            gdk::Key::Down if find && state.contains(gdk::ModifierType::ALT_MASK) => {
                self.show_enter_list();
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    }

    /// The find bar's list of what Enter does, opened from the keyboard (a test lists it in `print:asked`).
    fn show_enter_list(&self) {
        match &self.test {
            Some(test) => test.asked.borrow_mut().push(format!("menu: {}", menu_labels(&enter_menu()).join(" | "))),
            None => self.enter_btn.popup(),
        }
    }

    pub fn find_entry_for_test(&self) -> &gtk4::Entry {
        &self.find_entry
    }

    pub fn replace_entry_for_test(&self) -> &gtk4::Entry {
        &self.replace_entry
    }

    /// The window may close without asking (the end of a test).
    pub fn closing_now(&self) {
        self.closing.set(true);
    }

    /// Runs `f` on the app, then shows what came of it.
    /// The look at the open files on disk is done (every 2 s): the jobs are polled and the window refreshed only when it
    /// found something.
    fn poll_disk(&self) {
        let found = self.guarded(|a| {
            a.poll_disk();
            std::mem::take(&mut a.disk_found)
        });
        if found != Some(false) {
            self.poll();
        }
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        let r = self.guarded(f);
        self.refresh();
        r
    }

    /// Runs `f` on the app (None if the app is busy, or `f` panicked). A panic in a GTK callback would end Slate
    /// there and then, so it's caught: logged in crash.log (by the panic hook), the session written, and the window
    /// says so.
    fn guarded<R>(&self, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        let r = {
            let mut a = self.app.try_borrow_mut().ok()?;
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut a)))
        };
        match r {
            Ok(r) => Some(r),
            Err(_) => {
                if let Ok(mut a) = self.app.try_borrow_mut() {
                    // (closing, if it was, stops there: it asks again)
                    a.quitting = false;
                    let kept = self.test.is_some()
                        || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session::save(&mut a))).unwrap_or(false);
                    a.asks.clear();
                    a.flash(
                        if kept {
                            "Something went wrong (details in crash.log in Slate's data folder). Your work is kept."
                        } else {
                            "Something went wrong (details in crash.log in Slate's data folder). Save your work to be safe."
                        },
                        true,
                    );
                }
                None
            }
        }
    }

    /// The desktop session is ending (logging out, shutting down) or Slate was told to stop: the session is written
    /// now, so everything up to the last key comes back next time. Unsaved work it can't keep makes logging out wait
    /// (where the session manager does), and the window shows it. Returns whether there is such work.
    pub fn ending(&self) -> bool {
        let unkept = self
            .guarded(|a| {
                if self.test.is_none() {
                    // (a session that couldn't be written keeps nothing: every unsaved tab counts then)
                    if session::save(a) {
                        session::restored();
                    } else {
                        a.session_failed = true;
                    }
                    self.save_settings(a);
                }
                (0..a.tabs.len()).any(|i| a.tabs[i].doc.is_dirty() && !session::keeps(a, i))
            })
            .unwrap_or(false);
        if unkept && self.inhibited.get().is_none() {
            let cookie = self.gtk_app.inhibit(Some(&self.window), gtk4::ApplicationInhibitFlags::LOGOUT, Some("Unsaved changes"));
            if cookie != 0 {
                self.inhibited.set(Some(cookie));
            }
            self.window.present();
        }
        unkept
    }

    fn save_settings(&self, a: &mut App) {
        a.remember_places();
        let (w, h) = self.window.default_size();
        a.settings.window = Some(crate::settings::Placement { x: 0, y: 0, w, h, maximized: self.window.is_maximized() });
        if crate::settings::persist() {
            a.settings.save();
        }
    }

    fn touch(&self) {
        self.last_input.set(Instant::now());
        if let Ok(mut a) = self.app.try_borrow_mut() {
            a.caret_on = true;
        }
        self.wake_blink();
    }

    /// Starts the caret's timer if it isn't running (after input, or when the text gets the keyboard back).
    fn wake_blink(&self) {
        let running = self.blink_timer.take();
        if running.is_some() {
            self.blink_timer.set(running);
            return;
        }
        let id = glib::timeout_add_local(Duration::from_millis(BLINK_MS), || match get_ui() {
            Some(ui) if ui.blink() => glib::ControlFlow::Continue,
            Some(ui) => {
                ui.blink_timer.set(None);
                glib::ControlFlow::Break
            }
            None => glib::ControlFlow::Break,
        });
        self.blink_timer.set(Some(id));
    }

    pub fn command(&self, cmd: Cmd) {
        self.touch();
        // In a box of the find bar, the clipboard and undo keys are its own.
        if let Some(text) = GtkWindowExt::focus(&self.window).and_then(|w| w.downcast::<gtk4::Text>().ok()) {
            let own = match cmd {
                Cmd::Cut => Some("clipboard.cut"),
                Cmd::Copy => Some("clipboard.copy"),
                Cmd::Paste => Some("clipboard.paste"),
                Cmd::SelectAll => Some("selection.select-all"),
                Cmd::Undo => Some("text.undo"),
                Cmd::Redo => Some("text.redo"),
                _ => None,
            };
            if let Some(name) = own {
                let _ = text.activate_action(name, None);
                return;
            }
        }
        // Alt+Up / Alt+Down (move-line's keys) pressed in the find bar's boxes: GTK runs the window's keys before the box
        // has them, so they moved the text's lines from there. In the find box Alt+Down opens the list of what Enter
        // does (as a combo box does), and otherwise they do nothing there; the menu's Move up / Move down still move.
        if matches!(cmd, Cmd::MoveLineUp | Cmd::MoveLineDown) && self.key_in_window.get() {
            let focus = GtkWindowExt::focus(&self.window);
            if focus.as_ref().is_some_and(|f| f.is_ancestor(&self.find_box)) {
                if cmd == Cmd::MoveLineDown && focus.is_some_and(|f| f.is_ancestor(&self.find_entry)) {
                    self.show_enter_list();
                }
                return;
            }
        }
        if cmd == Cmd::NextMisspelling {
            let g = self.geom();
            self.with(|a| a.next_misspelling(&g));
            return;
        }
        if let Cmd::SuggestionAll(i) = cmd {
            let g = self.geom();
            self.with(|a| a.spell_replace_all(&g, i as usize));
            return;
        }
        self.with(|a| a.exec(cmd));
        match cmd {
            Cmd::Find | Cmd::Replace | Cmd::FindInTabs | Cmd::FindInFiles | Cmd::FilterLines(_) | Cmd::EnterMode(_) => {
                self.find_entry.grab_focus();
                self.find_entry.select_region(0, -1);
            }
            // A new tab is for typing; other commands leave the keyboard in the text too (wherever it was, a menu
            // or a button), unless it's in the find bar's boxes.
            Cmd::CloseFind | Cmd::NewTab => {
                self.area().grab_focus();
            }
            _ => {
                if !GtkWindowExt::focus(&self.window).is_some_and(|f| f.is_ancestor(&self.find_box)) {
                    self.area().grab_focus();
                }
            }
        }
    }

    fn gutter_width(&self, app: &App) -> f64 {
        self.gutter_width_of(app, app.active, &app.style)
    }

    /// Tab `i`'s line numbers' width, in `style` (View → Split's other view has its own).
    fn gutter_width_of(&self, app: &App, i: usize, style: &view::Style) -> f64 {
        let Some(tab) = app.tabs.get(i) else { return 0.0 };
        // (a tab of results has none: each of its lines names its own)
        if !style.line_numbers || tab.lang == Lang::Results {
            return 0.0;
        }
        let doc = &tab.doc;
        // (a tab of matching lines: the numbers of the file they came from)
        let lines = match &tab.filter {
            Some(f) => f.map.last_source() + 1,
            None => doc.line_count().unwrap_or(doc.len() / 40 + 1),
        }
        .max(1);
        let digits = (lines as f64).log10().floor() as usize + 1;
        digits.max(3) as f64 * style.char_w + 2.0 * PAD
    }

    /// The text area as the view sees it.
    fn geom(&self) -> Geom {
        self.geom_of(self.keyboard_pane())
    }

    /// Text area `pane`'s (View → Split: 1 is the second view's) as its view sees it.
    fn geom_of(&self, pane: usize) -> Geom {
        let area = self.pane_area(pane);
        // (the tab that pane shows: the other view's may be another)
        let gw = self
            .app
            .try_borrow()
            .map(|a| {
                let (i, style) = if pane == self.keyboard_pane() {
                    (a.active, &a.style)
                } else {
                    let i = a.split.and_then(|s| a.tabs.iter().position(|t| t.id == s.other)).unwrap_or(a.active);
                    (i, a.style2.as_ref().unwrap_or(&a.style))
                };
                self.gutter_width_of(&a, i, style)
            })
            .unwrap_or(40.0);
        let w = area.width().max(100) as f64;
        let h = area.height().max(40) as f64;
        Geom { pango: area.pango_context(), width: (w - gw - PAD * 2.0).max(40.0), height: h }
    }

    /// View → Split: the text area with the keyboard (0 the first, 1 the second, right or below), and each one.
    fn keyboard_pane(&self) -> usize {
        // (as last put on the widgets: `put_split`, after every change; the app may be borrowed here)
        self.split_put.get().map_or(0, |p| p.1 as usize)
    }

    fn pane_area(&self, pane: usize) -> &gtk4::DrawingArea {
        if pane == 1 { &self.text2 } else { &self.text }
    }

    /// The text area the keyboard is in (where typing goes, and the text's menus open).
    fn area(&self) -> &gtk4::DrawingArea {
        self.pane_area(self.keyboard_pane())
    }

    /// Both text areas drawn again.
    fn redraw_text(&self) {
        self.text.queue_draw();
        if self.pane2.is_visible() {
            self.text2.queue_draw();
        }
    }

    /// Where the bar between the two views can go (pixels: GTK keeps each view as big as its scrollbars need), once
    /// they're laid out.
    fn paned_room(&self) -> Option<(f64, f64)> {
        let (min, max) = (self.paned.min_position() as f64, self.paned.max_position() as f64);
        (max > min).then_some((min, max))
    }

    /// The bar between the views put where the split has it.
    fn put_share(&self) {
        if let Some((min, max)) = self.paned_room().filter(|_| self.pane2.is_visible()) {
            let at = (min + (max - min) * self.split_share.get()).round() as i32;
            if self.paned.position() != at {
                self.syncing.set(true);
                self.paned.set_position(at);
                self.syncing.set(false);
            }
        }
    }

    /// Whether a press (`ev`, the window's) is on the bar between the views, or the few pixels beside it that GTK takes
    /// for it too.
    fn over_bar(&self, ev: &gdk::Event) -> bool {
        let Some((x, y)) = ev.position().filter(|_| self.pane2.is_visible() && ev.surface() == self.window.surface()) else {
            return false;
        };
        let (nx, ny) = self.window.surface_transform();
        let p = gtk4::graphene::Point::new((x - nx) as f32, (y - ny) as f32);
        let Some(p) = self.window.compute_point(&self.paned, &p) else { return false };
        let down = self.paned.orientation() == gtk4::Orientation::Vertical;
        let (at, across, len) = if down { (p.y(), p.x(), self.paned.width()) } else { (p.x(), p.y(), self.paned.height()) };
        let from = self.paned.position() as f32;
        at >= from - 8.0 && at <= from + 16.0 && across >= 0.0 && across <= len as f32
    }

    /// The bar between the views dragged: the split has it there now.
    fn take_share(&self) {
        let Some((min, max)) = self.paned_room() else { return };
        let share = (self.paned.position() as f64 - min) / (max - min);
        let share = share.clamp(crate::split::MIN_SHARE, 1.0 - crate::split::MIN_SHARE);
        self.split_share.set(share);
        self.guarded(|a| {
            if let Some(s) = a.split.as_mut() {
                s.share = share;
                a.session_dirty = true;
            }
        });
    }

    /// View → Split as the app has it, put on the widgets: the second pane shown or not, which way, where the bar is;
    /// the keyboard in the view that has it.
    fn put_split(&self, a: &App) {
        // (a tab bar for each view, one view above the other: the lower view's bar on top of it)
        let lower_bar = a.split.is_some_and(|s| s.bars && s.dir == crate::split::Dir::Down);
        if self.tabs2.is_visible() != lower_bar {
            self.tabs2.set_visible(lower_bar);
        }
        let now = a.split.map(|s| (s.dir == crate::split::Dir::Down, s.second));
        let was = self.split_put.replace(now);
        let Some(s) = a.split else {
            if was.is_some() {
                self.pane2.set_visible(false);
                if self.text2.has_focus() {
                    self.text.grab_focus();
                }
            }
            return;
        };
        let down = s.dir == crate::split::Dir::Down;
        let orient = if down { gtk4::Orientation::Vertical } else { gtk4::Orientation::Horizontal };
        self.syncing.set(true);
        if self.paned.orientation() != orient {
            self.paned.set_orientation(orient);
        }
        self.pane2.set_visible(true);
        self.syncing.set(false);
        // (and again once it's laid out that way: `connect_max_position_notify`)
        self.split_share.set(s.share);
        self.put_share();
        // (the keyboard goes with the view that has it, if it was in the text)
        if was.map(|w| w.1) != Some(s.second) && (self.text.has_focus() || self.text2.has_focus() || was.is_none()) {
            self.area().grab_focus();
        }
        self.text2.queue_draw();
    }

    fn key(&self, keyval: gdk::Key, state: gdk::ModifierType) -> bool {
        let _timing = Timing("key", Instant::now());
        self.touch();
        // (Esc while a tab is dragged: it stays where it is)
        if keyval == gdk::Key::Escape && self.tab_drag.get().is_some_and(|d| d.2) {
            self.tab_drag_end(false);
            return true;
        }
        let g = self.geom();
        let handled = self.guarded(|a| a.on_key(&g, keyval, state)).unwrap_or(false);
        if handled {
            self.refresh();
        }
        handled
    }

    /// What the input method composes now (its preedit, or test mode's).
    pub fn preedit(&self, c: crate::edit::Composing) {
        self.touch();
        self.with(|a| a.ime_preedit(c));
    }

    #[allow(clippy::too_many_arguments)]
    fn text_pressed(&self, button: u32, n: i32, x: f64, y: f64, shift: bool, alt: bool, ctrl: bool) {
        // A click ends a composition first, where the caret is (as in GTK's own text view: the input method commits
        // it or drops it); what still shows of it then goes.
        if self.app.try_borrow().is_ok_and(|a| a.tab().view.composing.is_some()) {
            self.im.reset();
            self.with(|a| a.ime_end());
        }
        self.touch();
        // (a left press from the find bar closes it once the clicks are over, a moment after it's let go, View → Find
        // bar → Close when you click in the text: until then nothing moves under the mouse, so a click, a double-click
        // and a drag are where they were made; this press may be the next click of a run that began in the bar)
        let from_bar = GtkWindowExt::focus(&self.window).is_some_and(|f| f.is_ancestor(&self.find_box));
        let more = if button == 1 { self.close_find_later.take() } else { None }.map(|(id, timer)| {
            timer.remove();
            id
        });
        let close = self.app.try_borrow().ok().and_then(|a| {
            let id = a.tab().id;
            (button == 1 && (from_bar || more == Some(id)) && a.find.open && a.settings.find_close_on_leave).then_some(id)
        });
        self.close_find_on_release.set(close);
        self.area().grab_focus();
        let g = self.geom();
        let gw = self.app.try_borrow().map(|a| self.gutter_width(&a)).unwrap_or(0.0);
        let x = x - gw - PAD;
        if button == 2 {
            // Linux: the middle button pastes what was selected last (anywhere), where it's clicked
            let pos = self.with(|a| a.with_view(&g, |v, cx| v.pos_at(cx, x, y))).unwrap_or(0);
            // (the text comes later: dropped if by then another tab is shown or the text changed, where `pos` may be
            // past the end or somewhere else)
            let Some((tab, version)) = self.with(|a| (a.tab().id, a.tab().doc.version)) else { return };
            let primary = gdk::Display::default().map(|d| d.primary_clipboard());
            if let (Some(cb), None) = (primary, &self.test) {
                glib::spawn_future_local(async move {
                    if let Ok(Some(t)) = cb.read_text_future().await {
                        if let Some(ui) = get_ui() {
                            let t = t.to_string();
                            ui.with(|a| {
                                if a.tab().id == tab && a.tab().doc.version == version {
                                    a.tab_mut().view.sel = Sel::at(pos);
                                    a.paste_text(&t);
                                }
                            });
                        }
                    }
                });
            }
            return;
        }
        if button != 1 {
            if button == 3 {
                self.context_menu(x + gw + PAD, y, false);
            }
            return;
        }
        // a double-click in a tab of matching lines: that line, in the file
        if n == 2 && self.app.try_borrow().is_ok_and(|a| a.tab().filter.is_some() || a.tab().results.is_some()) {
            self.with(|a| {
                let pos = a.with_view(&g, |v, cx| v.pos_at(cx, x, y));
                a.tab_mut().view.sel = Sel::at(pos);
                a.go_to_source();
            });
            return;
        }
        // Ctrl+click with multiple cursors on: a cursor added there, or the one there taken away (in the selection,
        // Ctrl+drag still copies it while `Settings::drag_text` is on); any other click leaves one
        let ctrl_click = n == 1 && ctrl && !alt && !shift;
        let toggled = self.with(|a| {
            let pos = a.with_view(&g, |v, cx| v.pos_at(cx, x, y));
            let sel = a.tab().view.sel;
            let in_sel = a.settings.drag_text && !sel.is_empty() && pos > sel.start() && pos < sel.end();
            if ctrl_click && a.settings.multi_cursor && !in_sel {
                a.toggle_caret(pos);
                true
            } else if n >= 2 && ctrl && !alt && !shift && a.settings.multi_cursor {
                // (Ctrl+double-click, triple: the word there, the line, as one more selection)
                a.add_caret_word(pos, n >= 3);
                true
            } else {
                a.tabs[a.active].view.carets.clear();
                false
            }
        });
        if toggled == Some(true) {
            return;
        }
        self.with(|a| {
            let doc_len = a.tab().doc.len();
            let drag_text = a.settings.drag_text;
            a.with_view(&g, |v, cx| {
                let pos = v.pos_at(cx, x, y).min(doc_len);
                v.block = None;
                match n {
                    // Alt+drag: a column selection
                    1 if alt => {
                        let line = cx.doc.line_of(pos).unwrap_or(0);
                        let col = (((x + v.scroll_x) / cx.style.char_w).round().max(0.0) as u32).min(crate::edit::BLOCK_COLS_MAX);
                        v.block = Some(crate::edit::Block::at(line, col));
                        v.sel = Sel::at(crate::edit::pos_at_col(cx.doc, line, col, cx.style.tab_size));
                        v.drag = Some(view::Drag::Block);
                    }
                    // (in the selection: it may be dragged somewhere else; a click without moving puts the caret there.
                    // With `Settings::drag_text` off, a new selection starts there, as anywhere else.)
                    1 if drag_text && !shift && !v.sel.is_empty() && pos > v.sel.start() && pos < v.sel.end() => {
                        v.drag = Some(view::Drag::Text { at: pos, x: x as i32, y: y as i32, moved: false });
                    }
                    1 => {
                        v.set_caret(pos, shift);
                        v.drag = Some(view::Drag::Chars);
                    }
                    2 => {
                        let (wa, wb) = cx.doc.word_at(pos);
                        v.sel = Sel::new(wa, wb);
                        v.drag = Some(view::Drag::Words(wa, wb));
                    }
                    _ => {
                        let a0 = cx.doc.line_start_of(pos);
                        let b0 = cx.doc.next_newline(a0).map_or(cx.doc.len(), |p| p + 1);
                        v.sel = Sel::new(a0, b0);
                        v.drag = Some(view::Drag::Lines(a0, b0));
                    }
                }
                v.want_x = None;
            });
            a.dirty_view = true;
        });
    }

    /// What's selected becomes the primary selection (what a middle click pastes, in any program).
    fn set_primary(&self) {
        if self.test.is_some() {
            return;
        }
        let text = self.app.try_borrow().ok().and_then(|a| {
            let tab = a.tab();
            let sel = tab.view.sel;
            self.primary_sel.set((tab.id, sel.start(), sel.end()));
            (!sel.is_empty() && sel.end() - sel.start() <= 4 << 20)
                .then(|| String::from_utf8_lossy(&tab.doc.read(sel.start(), sel.end())).into_owned())
        });
        if let (Some(t), Some(d)) = (text, gdk::Display::default()) {
            d.primary_clipboard().set_text(&t);
        }
    }

    /// The mouse button let go after a press in the text: dragged text dropped (moved there, or copied with `ctrl`),
    /// a press in the selection that didn't move puts the caret there.
    fn text_released(&self, ctrl: bool) {
        let done = self.with(|a| {
            let v = &mut a.tab_mut().view;
            match (v.drag.take(), v.drop_at.take()) {
                (Some(view::Drag::Text { moved: true, .. }), Some(to)) => a.drop_text(to, ctrl),
                (Some(view::Drag::Text { at, moved: false, .. }), _) => v.sel = Sel::at(at),
                // a selection dragged out with Ctrl among others (issue #30): any it ran into joined with it
                (Some(view::Drag::Chars), _) if v.carets.count() > 1 => {
                    let mut main = v.sel;
                    v.carets.tidy(&mut main);
                    v.sel = main;
                }
                _ => {}
            }
            a.dirty_view = true;
        });
        if done.is_some() {
            self.set_primary();
        }
        self.close_find_after_click();
    }

    /// A press in the text that closes the find bar was let go (`close_find_on_release`): the bar closes once a
    /// double-click can't come any more (GTK's double-click time; another press in the text puts it off), so nothing
    /// moves under the mouse while the clicks go on (GTK counts them where they are in the text).
    fn close_find_after_click(&self) {
        let Some(id) = self.close_find_on_release.take() else { return };
        let wait = gtk4::Settings::default().map_or(400, |s| s.gtk_double_click_time()).clamp(100, 2000) as u64;
        let timer = glib::timeout_add_local_once(Duration::from_millis(wait), || {
            if let Some(ui) = get_ui() {
                ui.close_find_now();
            }
        });
        if let Some((_, old)) = self.close_find_later.replace(Some((id, timer))) {
            old.remove();
        }
    }

    /// The clicks are over (`close_find_after_click`'s timer): the bar goes (unless the keyboard went back to it), and
    /// the text stays about where it is on screen, scrolled back as many rows as the bar was tall (as far as there
    /// are rows above).
    fn close_find_now(&self) {
        // (the timer that brought us here is done: dropping its id leaves it be)
        let Some((id, _)) = self.close_find_later.take() else { return };
        if GtkWindowExt::focus(&self.window).is_some_and(|f| f.is_ancestor(&self.find_box)) {
            return;
        }
        // (its padding and border included: the text moves up by all of it; `height` is only what's inside)
        let bar = &self.find_box;
        let bar_h = bar.compute_bounds(bar).map_or(bar.height() as f64, |r| r.height() as f64);
        let g = self.geom();
        self.with(|a| {
            if !a.find.open || a.tab().id != id {
                return;
            }
            a.exec(Cmd::CloseFind);
            let rows = (bar_h / a.style.row_h.max(1.0)).round() as i64;
            if rows > 0 {
                a.with_view(&g, |v, cx| v.scroll_rows(cx, -rows));
            }
            a.dirty_view = true;
        });
    }

    fn text_dragged(&self, x: f64, y: f64) {
        let g = self.geom();
        let gw = self.app.try_borrow().map(|a| self.gutter_width(&a)).unwrap_or(0.0);
        let x = x - gw - PAD;
        // dragged text starts moving once the mouse has gone as far as GTK says a drag starts
        let start = self.app.try_borrow().ok().and_then(|a| match a.tab().view.drag {
            Some(view::Drag::Text { x: x0, y: y0, moved: false, .. }) => Some((x0, y0)),
            _ => None,
        });
        if let Some((x0, y0)) = start {
            let far = gtk4::Settings::default().map_or(8, |s| s.gtk_dnd_drag_threshold()).max(2) as f64;
            if (x - x0 as f64).abs() < far && (y - y0 as f64).abs() < far {
                return;
            }
        }
        self.with(|a| {
            a.with_view(&g, |v, cx| {
                if y < 0.0 {
                    v.scroll_rows(cx, -1);
                } else if y > cx.height {
                    v.scroll_rows(cx, 1);
                }
                v.layout_rows(cx);
                let pos = v.pos_at(cx, x, y.clamp(0.0, cx.height - 1.0));
                match v.drag {
                    Some(view::Drag::Chars) => v.sel.caret = pos,
                    Some(view::Drag::Words(wa, wb)) => {
                        let (pa, pb) = cx.doc.word_at(pos);
                        v.sel = if pos < wa { Sel::new(wb, pa) } else { Sel::new(wa, pb.max(wb)) };
                    }
                    Some(view::Drag::Lines(la, lb)) => {
                        let a0 = cx.doc.line_start_of(pos);
                        let b0 = cx.doc.next_newline(a0).map_or(cx.doc.len(), |p| p + 1);
                        v.sel = if a0 < la { Sel::new(lb, a0) } else { Sel::new(la, b0.max(lb)) };
                    }
                    Some(view::Drag::Text { at, x, y, .. }) => {
                        v.drag = Some(view::Drag::Text { at, x, y, moved: true });
                        v.drop_at = Some(pos);
                    }
                    Some(view::Drag::Block) => {
                        let line = cx.doc.line_of(pos).unwrap_or(0);
                        let col = (((x + v.scroll_x) / cx.style.char_w).round().max(0.0) as u32).min(crate::edit::BLOCK_COLS_MAX);
                        if let Some(b) = v.block.as_mut() {
                            let max = crate::edit::BLOCK_LINES_MAX - 1;
                            b.caret = (line.clamp(b.anchor.0.saturating_sub(max), b.anchor.0 + max), col);
                            v.sel = Sel::at(crate::edit::pos_at_col(cx.doc, b.caret.0, col, cx.style.tab_size));
                        }
                    }
                    None => {}
                }
            });
            a.dirty_view = true;
        });
    }

    /// The wheel over text area `pane` (View → Split: the one without the keyboard scrolls too, keeping it there; with
    /// Ctrl, it zooms).
    fn scrolled(&self, pane: usize, unit: gdk::ScrollUnit, dx: f64, dy: f64, ctrl: bool) {
        let other = pane != self.keyboard_pane();
        if ctrl {
            if dy != 0.0 {
                self.touch();
                self.with(|a| a.zoom_step(if dy < 0.0 { Cmd::ZoomIn } else { Cmd::ZoomOut }, other));
            }
            return;
        }
        let g = self.geom_of(pane);
        let row_h = self.app.try_borrow().map(|a| if other { a.style2.as_ref().unwrap_or(&a.style) } else { &a.style }.row_h).unwrap_or(20.0);
        let rows = match unit {
            gdk::ScrollUnit::Surface => {
                let acc = self.scroll_acc.get() + dy / row_h;
                let whole = acc.trunc();
                self.scroll_acc.set(acc - whole);
                whole as i64
            }
            _ => (dy * 3.0).round() as i64,
        };
        self.with(|a| {
            // (only a view that doesn't wrap goes sideways: each has its own word wrap in a split)
            let go = |v: &mut view::View, cx: &view::Ctx| {
                if rows != 0 {
                    v.scroll_rows(cx, rows);
                }
                if !cx.style.wrap && dx != 0.0 {
                    let step = if unit == gdk::ScrollUnit::Surface { dx } else { dx * cx.style.char_w * 6.0 };
                    v.scroll_x = (v.scroll_x + step).clamp(0.0, (v.max_w - cx.width + cx.style.char_w * 4.0).max(0.0));
                }
            };
            if other {
                a.with_other_view(&g, go);
            } else {
                a.with_view(&g, go);
            }
            a.dirty_view = true;
        });
    }

    /// The tab strip is the window's title bar (`Settings::tabs_in_title_bar` as Slate started).
    fn in_title_bar(&self) -> bool {
        self.window.titlebar().is_some()
    }

    /// The tab bars' widgets: a press at `x` in `tabs` (`lower`: in `tabs2`, the lower view's bar).
    fn tabs_pressed(&self, button: u32, n: i32, x: f64, lower: bool) {
        let part = chrome::tab_part_at(if lower { &self.strip2 } else { &self.strip }.borrow().as_slice(), x);
        if part.is_none() && self.in_title_bar() && !lower {
            // the strip's empty room is the title bar's: a double-click maximizes or restores, a right-click shows
            // the desktop's window menu (dragging moves the window: `tdrag`)
            match (button, n) {
                (1, 2) => {
                    if self.window.is_maximized() {
                        self.window.unmaximize();
                    } else {
                        self.window.maximize();
                    }
                }
                (3, 1) => {
                    let toplevel = self.window.surface().and_then(|s| s.downcast::<gdk::Toplevel>().ok());
                    if let (Some(t), Some(e)) = (toplevel, self.tab_event.take()) {
                        t.show_window_menu(e);
                    }
                }
                _ => {}
            }
            return;
        }
        match (part, button) {
            (Some(chrome::TabPart::Tab(i)), 1) => {
                self.with(|a| {
                    // (what its view showed before, for when it's dragged away: `App::drop_tab`)
                    let side = if a.bars() { a.tabs.get(i).map_or(0, |t| t.side as usize) } else { 0 };
                    a.tab_from = a.bar_shown(side).and_then(|k| a.tabs.get(k)).map(|t| t.id);
                    a.activate(i);
                });
            }
            (Some(chrome::TabPart::Tab(i) | chrome::TabPart::Close(i)), 3) => {
                // (shown first, its split followed: what the menu offers is about the tab shown and its split)
                self.with(|a| {
                    a.activate(i);
                    a.split_follow();
                });
                // (View → Split: Show beside → every other tab, in the strip's order, but the one beside it now; on
                // every tab's menu, results and matching lines included, as Gavin found it missing on #27; all of
                // them, as the tab list has them: a long menu scrolls)
                let beside = gio::Menu::new();
                if let Ok(a) = self.app.try_borrow() {
                    let id = a.tabs.get(i).map(|t| t.id);
                    let partner = a.split.filter(|_| Some(a.tab().id) == id).map(|s| s.other);
                    for t in a.tabs.iter().filter(|t| Some(t.id) != id && Some(t.id) != partner) {
                        beside.append_item(&valued_item(&t.title().replace('_', "__"), "show-beside", t.id as i64));
                    }
                }
                let menu = gio::Menu::new();
                menu.append_section(
                    None,
                    &section(&[("Close", "close-this-tab"), ("Close others", "close-others"), ("Close tabs to the right", "close-right"), ("Close saved", "close-saved"), ("Close all", "close-all")]),
                );
                menu.append_section(None, &section(&[("Reopen closed tab", "reopen-closed")]));
                let m = gio::Menu::new();
                if beside.n_items() > 0 {
                    m.append_submenu(Some("Show beside"), &beside);
                } else {
                    // (an action no one has: the item shows, greyed out)
                    m.append(Some("Show beside"), Some("win.show-beside-none"));
                }
                m.append(Some("Move to the other pane"), Some("win.move-to-other-view"));
                menu.append_section(None, &m);
                menu.append_section(None, &section(&[("Copy path", "copy-path"), ("Show in folder", "reveal-file")]));
                let strips = if lower { &self.strip2 } else { &self.strip }.borrow().clone();
                let tx = strips.iter().flat_map(|s| s.tabs.iter()).find(|t| t.0 == i).map_or(x, |t| t.1);
                self.popup_tab_menu(&menu, tx.max(x - 40.0), lower);
                return;
            }
            (Some(chrome::TabPart::List(side)), 1) => {
                let menu = gio::Menu::new();
                if let Ok(a) = self.app.try_borrow() {
                    for i in a.bar_tabs(side) {
                        let t = &a.tabs[i];
                        let dirty = if t.doc.is_dirty() { "  \u{25CF}" } else { "" };
                        menu.append_item(&valued_item(&format!("{}{dirty}", t.title().replace('_', "__")), "show-tab", i as i32));
                    }
                }
                self.popup_tab_menu(&menu, x, lower);
                return;
            }
            (Some(chrome::TabPart::Tab(i)) | Some(chrome::TabPart::Close(i)), 2) | (Some(chrome::TabPart::Close(i)), 1) => {
                self.with(|a| a.close_tab_by_user(i));
            }
            (Some(chrome::TabPart::Plus(side)), 1) => {
                // (a tab bar for each view: the new tab in that bar, its view getting the keyboard)
                self.with(|a| {
                    if a.bars() && side != a.new_tab_side() as usize {
                        a.focus_other_view();
                    }
                    a.exec(Cmd::NewTab);
                });
            }
            (Some(chrome::TabPart::Left(side) | chrome::TabPart::Right(side)), 1) => {
                let mut first = self.first_tab.get();
                let left = matches!(part, Some(chrome::TabPart::Left(_)));
                first[side] = if left { first[side].saturating_sub(1) } else { first[side] + 1 };
                self.first_tab.set(first);
                self.tabs.queue_draw();
                self.tabs2.queue_draw();
            }
            (None, 1) if n == 2 => {
                // (a bar's empty room: the new tab in that bar, its view getting the keyboard)
                let strips = if lower { &self.strip2 } else { &self.strip };
                let side = strips.borrow().iter().rev().find(|s| x >= s.x0).map_or(0, |s| s.side);
                self.with(|a| {
                    if a.bars() && side != a.new_tab_side() as usize {
                        a.focus_other_view();
                    }
                    a.exec(Cmd::NewTab);
                });
            }
            _ => {}
        }
        self.area().grab_focus();
    }

    /// The tab's menu or the list of tabs, under the strip at `x` (`lower`: the lower view's tab bar's).
    fn popup_tab_menu(&self, menu: &gio::Menu, x: f64, lower: bool) {
        let y = self.tabs.content_height() as f64 - 4.0;
        #[allow(deprecated)]
        let (x, y) = if lower { self.tabs2.translate_coordinates(&self.tabs, x, y).unwrap_or((x, y)) } else { (x, y) };
        let at = gdk::Rectangle::new(x as i32, y as i32, 1, 1);
        self.popup(&self.tab_menu, menu, at);
    }

    /// The tab bars `tabs` shows: one, or two side by side split where the views meet (a tab bar for each view,
    /// side by side: `Split::bars`).
    fn top_strips(&self, app: &App, w: f64) -> Vec<chrome::TabStrip> {
        let mut first = self.first_tab.get();
        let strips = match app.split.filter(|s| s.bars && s.dir == crate::split::Dir::Right) {
            Some(_) => {
                #[allow(deprecated)]
                let at = self.pane2.translate_coordinates(&self.tabs, 0.0, 0.0).map_or(w / 2.0, |p| p.0);
                let need = [0, 1].map(|side| chrome::bar_needs(app, side));
                let mid = crate::split::bars_meet(0.0, w, at, need);
                vec![chrome::tab_strip(app, 0.0, mid, &mut first[0], 0), chrome::tab_strip(app, mid, w - mid, &mut first[1], 1)]
            }
            None => vec![chrome::tab_strip(app, 0.0, w, &mut first[0], 0)],
        };
        self.first_tab.set(first);
        strips
    }

    /// A press at `x` in a tab bar's widget (`lower`: `tabs2`) that may become a tab's drag.
    fn tab_drag_begin(&self, x: f64, lower: bool) {
        let part = chrome::tab_part_at(if lower { &self.strip2 } else { &self.strip }.borrow().as_slice(), x);
        let id = match part {
            Some(chrome::TabPart::Tab(i)) => self.app.try_borrow().ok().and_then(|a| a.tabs.get(i).map(|t| t.id)),
            _ => None,
        };
        self.tab_drag.set(id.map(|id| (id, x, false)));
    }

    /// The tab being dragged, for drawing (`chrome::paint_tabs`).
    pub fn dragged(&self, app: &App) -> chrome::Dragged {
        let Some((id, _, true)) = self.tab_drag.get() else { return Default::default() };
        chrome::Dragged { tab: app.tabs.iter().position(|t| t.id == id), drop: self.tab_drop.get(), bars: app.bars() }
    }

    /// A tab's drag ends: let go (`drop`) over the other pane, the tab goes there; given up (Esc, another window in
    /// front), it stays where it is.
    fn tab_drag_end(&self, drop: bool) {
        let (drag, to) = (self.tab_drag.take(), self.tab_drop.take());
        let Some((id, _, true)) = drag else { return };
        for w in [&self.tabs, &self.tabs2] {
            w.set_cursor(None);
            w.queue_draw();
        }
        self.redraw_text();
        if let Some(d) = to.filter(|_| drop) {
            self.with(|a| {
                if let Some(i) = a.tabs.iter().position(|t| t.id == id) {
                    a.drop_tab(i, d);
                }
            });
        }
    }

    /// The pointer at (`x`, `y`) in the widget a tab's drag started in (`lower`: `tabs2`): the tab swaps with its
    /// neighbor in its bar once the pointer passes it, as on Windows; over the other pane, a mark shows where it goes,
    /// let go (`tab_drop`): in its bar where the pointer is, or at the bar's end over its text. False: no tab is being
    /// dragged (the window may be).
    fn tab_drag_update(&self, x: f64, y: f64, lower: bool) -> bool {
        let Some((id, x0, moved)) = self.tab_drag.get() else { return false };
        if !moved && (x - x0).abs() < 6.0 && y.abs() < 6.0 {
            return true;
        }
        if !moved {
            self.tab_drag.set(Some((id, x0, true)));
            // (the pointer's shape while a tab is held, over both bars)
            for w in [&self.tabs, &self.tabs2] {
                w.set_cursor_from_name(Some("grabbing"));
                w.queue_draw();
            }
        }
        // (the bars as the tabs are now, not as last drawn: a tab that moved during this drag is where it went)
        if let Ok(a) = self.app.try_borrow() {
            *self.strip.borrow_mut() = self.top_strips(&a, self.tabs.width() as f64);
            *self.strip2.borrow_mut() = self.lower_strips(&a, self.tabs2.width() as f64);
        }
        // (where the pointer is: over which widget's bars, at what x there)
        let from = if lower { &self.tabs2 } else { &self.tabs };
        #[allow(deprecated)]
        let over = |w: &gtk4::Widget| {
            let (px, py) = from.translate_coordinates(w, x, y)?;
            (w.is_visible() && px >= 0.0 && py >= 0.0 && px < w.width() as f64 && py < w.height() as f64).then_some(px)
        };
        let (strips, px) = match (over(self.tabs.upcast_ref()), over(self.tabs2.upcast_ref())) {
            (Some(px), _) => (self.strip.borrow().clone(), px),
            (_, Some(px)) => (self.strip2.borrow().clone(), px),
            _ => (Vec::new(), 0.0),
        };
        let strip = strips.iter().rev().find(|s| px >= s.x0);
        // (the other pane: its bar, or its text; without two panes, a half of the text: they open with the tab there)
        let other = self.app.try_borrow().ok().and_then(|a| {
            use crate::split::TabDrop;
            let t = a.tabs.iter().find(|t| t.id == id)?;
            if !a.bars() {
                let (px, py) = from.translate_coordinates(&self.paned, x, y)?;
                let (w, h) = (self.paned.width() as f64, self.paned.height() as f64);
                let inside = px >= 0.0 && px < w && py >= crate::split::DROP_DEPTH && py < h && a.tabs.len() > 1;
                let to = crate::split::half_at((0.0, 0.0, w, h), a.panes_dir(), px, py);
                return inside.then_some(TabDrop { to, at: None, text: true });
            }
            let to = 1 - t.side.min(1) as usize;
            let pane = if to == 1 { &self.pane2 } else { &self.pane1 };
            match strip {
                Some(s) if s.side == to => {
                    // (past the last tab drawn: before the next one, if more don't fit)
                    let next = s.tabs.last().map(|t| t.0 + 1).filter(|&i| i < a.bar_tabs(to).end);
                    let at = s.tabs.iter().find(|t| px < t.1 + t.2 / 2.0).map(|t| t.0).or(next);
                    Some(TabDrop { to, at, text: false })
                }
                None => over(pane.upcast_ref()).map(|_| TabDrop { to, at: None, text: true }),
                _ => None,
            }
        });
        if self.tab_drop.replace(other) != other {
            self.tabs.queue_draw();
            self.tabs2.queue_draw();
            self.redraw_text();
        }
        let Some(strip) = strip.filter(|_| other.is_none()) else { return true };
        let side = strip.side;
        self.with(|a| {
            let Some(i) = a.tabs.iter().position(|t| t.id == id) else { return };
            let bar = a.bar_tabs(side);
            let Some(&(_, tx, tw)) = strip.tabs.iter().find(|t| t.0 == i) else { return };
            if px < tx && i > bar.start {
                a.swap_tabs(i, i - 1);
            } else if px > tx + tw && i + 1 < bar.end {
                a.swap_tabs(i, i + 1);
            }
        });
        true
    }

    /// The find bar where it belongs: over the view with the keyboard (at its foot: Settings → Find bar → At the
    /// bottom) with a tab bar for each view, as on Windows; else, or if that view is too narrow for it, in its own row,
    /// across the window.
    fn place_find(&self, a: &App) {
        let k = self.keyboard_pane();
        // (a view not laid out yet has no width: looked at again once it has, `connect_position_notify`)
        let w = if k == 1 { &self.pane2 } else { &self.pane1 }.width() as f64;
        let side_by_side = a.split.is_some_and(|s| s.dir == crate::split::Dir::Right);
        // (its boxes at their least width, its buttons, and room for the count, whatever that says now)
        let least = |x: &gtk4::Widget| x.measure(gtk4::Orientation::Horizontal, -1).0 as f64;
        let row = self.find_box.first_child().map_or(crate::split::FIND_MIN_W, |r| least(&r));
        let need = row - least(self.find_count.upcast_ref()) + 60.0 + 20.0;
        let fits = !side_by_side || w <= 0.0 || w >= need;
        let want = (a.bars() && fits).then_some((k, a.settings.bars_at_bottom));
        if self.find_place.get() == want {
            return;
        }
        self.find_place.set(want);
        let focused = self.find_box.focus_child().is_some();
        let Some(root) = self.notice.parent().and_then(|p| p.downcast::<gtk4::Box>().ok()) else { return };
        // (out of its row, or of the view it was over)
        if self.find_scroll.child().is_some() {
            self.find_scroll.set_child(None::<&gtk4::Widget>);
        } else if self.find_box.parent().is_some() {
            root.remove(&self.find_box);
        }
        if let Some(g) = self.find_scroll.parent().and_then(|p| p.downcast::<gtk4::Grid>().ok()) {
            g.remove(&self.find_scroll);
        }
        match want {
            Some((pane, bottom)) => {
                let grid = if pane == 1 { &self.pane2 } else { &self.pane1 };
                self.find_scroll.set_child(Some(&self.find_box));
                grid.attach(&self.find_scroll, 0, if bottom { 2 } else { -1 }, 2, 1);
            }
            None if self.bars_bottom.get() => root.insert_child_after(&self.find_box, Some(&self.notice)),
            None => root.insert_child_after(&self.find_box, self.notice.prev_sibling().as_ref()),
        }
        if focused {
            self.find_entry.grab_focus();
        }
    }

    /// The tab bar `tabs2` shows: the lower view's (a tab bar for each view, one view above the other), else none.
    fn lower_strips(&self, app: &App, w: f64) -> Vec<chrome::TabStrip> {
        if !app.split.is_some_and(|s| s.bars && s.dir == crate::split::Dir::Down) {
            return Vec::new();
        }
        let mut first = self.first_tab.get();
        let strips = vec![chrome::tab_strip(app, 0.0, w, &mut first[1], 1)];
        self.first_tab.set(first);
        strips
    }

    /// Shows a menu of the tab strip or the status bar. A test lists its items (`print:asked`) instead.
    fn popup(&self, pop: &gtk4::PopoverMenu, menu: &gio::Menu, at: gdk::Rectangle) {
        if let Some(test) = &self.test {
            test.asked.borrow_mut().push(format!("menu: {}", menu_labels(menu).join(" | ")));
            return;
        }
        pop.set_menu_model(Some(menu));
        pop.set_pointing_to(Some(&at));
        popup_soon(pop);
    }

    fn status_pressed(&self, x: f64) {
        let items = self.status_items.borrow().clone();
        let Some(&(k, ix, iw)) = items.iter().find(|(_, ix, iw)| x >= *ix && x < ix + iw) else { return };
        let menu = match k {
            chrome::StatusItem::Indent => indent_menu(),
            chrome::StatusItem::Lang => {
                let m = lang_menu();
                m.append_section(None, &self.lang_extra);
                m
            }
            chrome::StatusItem::Eol => eol_menu(),
            chrome::StatusItem::Encoding => encoding_menu(),
            chrome::StatusItem::ReadOnly => return self.command(Cmd::ToggleReadOnly),
            chrome::StatusItem::Overtype => return self.command(Cmd::ToggleOvertype),
            chrome::StatusItem::Size => return,
        };
        self.popup(&self.status_menu, &menu, gdk::Rectangle::new(ix as i32, 0, iw as i32, self.status.content_height()));
    }

    /// The spelling part of the text's menu for a word spelled wrong at (`x`, `y`) in the text area: (label, action).
    pub fn spell_items(&self, x: f64, y: f64) -> Vec<(String, String)> {
        let g = self.geom();
        let Some(Some(sugg)) = self.guarded(|a| a.spelling_at(&g, x, y)) else { return Vec::new() };
        let mut v: Vec<(String, String)> = sugg.iter().enumerate().map(|(i, s)| (s.clone(), format!("suggest-{i}"))).collect();
        if v.is_empty() {
            // (an action there isn't: shown greyed out)
            v.push(("(No suggestions)".into(), "no-suggestions".into()));
        } else {
            // every match of the word (issue #12): a submenu, "<its label> > <item>"
            let word = self.app.try_borrow().ok().and_then(|a| a.spell_word.as_ref().map(|w| w.word.clone())).unwrap_or_default();
            for (i, s) in sugg.iter().enumerate() {
                v.push((format!("Change every “{word}” to > {s}"), format!("suggest-all-{i}")));
            }
        }
        v.push(("Add to dictionary".into(), "add-word".into()));
        v.push(("Ignore".into(), "ignore-word".into()));
        v
    }

    /// F7 found a word spelled wrong: the text's menu below the caret, for that word (`App::menu_word`). Test mode
    /// notes its spelling part in `print:asked` and takes the item an `answer:` names.
    fn spell_menu_at_caret(&self) {
        let g = self.geom();
        let Some(Some((x, y, _, h))) = self.guarded(|a| a.with_view(&g, |v, cx| v.caret_rect(cx))) else { return };
        if let Some(test) = &self.test {
            let items = self.spell_items(x, y);
            test.asked.borrow_mut().push(format!("spellmenu: {}", items.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join(" | ")));
            let pick = test.answers.borrow_mut().pop_front().unwrap_or_default();
            if let Some((_, action)) = items.iter().find(|(l, _)| *l == pick) {
                if let Some((_, cmd, _)) = commands().into_iter().find(|(n, _, _)| n == action) {
                    self.command(cmd);
                }
            }
            return;
        }
        let gw = self.app.try_borrow().map(|a| self.gutter_width(&a)).unwrap_or(0.0);
        self.context_menu(x + gw + PAD, y + h, true);
    }

    /// The text's menu at (`x`, `y`) in the text area's widget; `caret`: about what's at the caret (F7), not there.
    fn context_menu(&self, x: f64, y: f64, caret: bool) {
        let menu = gio::Menu::new();
        // a word spelled wrong: what it may have been meant to be, first
        let gw = self.app.try_borrow().map(|a| self.gutter_width(&a)).unwrap_or(0.0);
        let spell = self.spell_items(x - gw - PAD, y);
        // a file name or a link there: open it (issue #7)
        let g = self.geom();
        let open = self.guarded(|a| {
            let at = if caret { a.tab().view.sel.caret } else { a.with_view(&g, |v, cx| v.pos_at(cx, x - gw - PAD, y)) };
            let tab = a.tab();
            crate::links::target_in(&tab.doc, tab.view.sel, Some(at), true).ok().map(|t| (crate::links::menu_label(&t, tab.doc.path.as_deref().and_then(std::path::Path::parent), false), at))
        });
        if let Some(Some((label, at))) = open {
            let item = gio::MenuItem::new(Some(&label), None);
            item.set_action_and_target_value(Some("win.open-at"), Some(&at.to_variant()));
            let s = gio::Menu::new();
            s.append_item(&item);
            menu.append_section(None, &s);
        }
        if let Some(k) = spell.iter().position(|(_, a)| a == "add-word") {
            let (all, one): (Vec<_>, Vec<_>) = spell[..k].iter().partition(|(_, a)| a.starts_with("suggest-all-"));
            let pairs: Vec<(&str, &str)> = one.iter().map(|(l, a)| (l.as_str(), a.as_str())).collect();
            let first = section(&pairs);
            // (Change every … to: a submenu)
            if let Some((label, _)) = all.first().and_then(|(l, _)| l.split_once(" > ")) {
                let sub = gio::Menu::new();
                for (l, a) in &all {
                    sub.append(l.split_once(" > ").map(|(_, s)| s), Some(&format!("win.{a}")));
                }
                first.append_submenu(Some(label), &sub);
            }
            menu.append_section(None, &first);
            let rest: Vec<(&str, &str)> = spell[k..].iter().map(|(l, a)| (l.as_str(), a.as_str())).collect();
            menu.append_section(None, &section(&rest));
        }
        menu.append_section(None, &section(&[("Cut", "cut"), ("Copy", "copy"), ("Paste", "paste")]));
        menu.append_section(None, &section(&[("Select all", "select-all")]));
        let lang = self.app.try_borrow().map(|a| a.tab().lang).unwrap_or(Lang::Plain);
        match lang {
            Lang::Json => menu.append_section(None, &section(&[("Format JSON", "json-format"), ("Check JSON", "json-check"), ("Copy JSON path", "copy-json-path")])),
            Lang::Xml => menu.append_section(None, &section(&[("Format XML", "xml-format"), ("Check XML", "xml-check"), ("Copy XML path (XPath)", "copy-json-path")])),
            Lang::Csv | Lang::CsvSemi | Lang::Tsv => menu.append_section(
                None,
                &section(&[("Check CSV / TSV", "csv-check"), ("Sort by this column, A to Z", "csv-sort"), ("Sort by this column, Z to A", "csv-sort-desc")]),
            ),
            _ => {}
        }
        let pop = gtk4::PopoverMenu::from_model(Some(&menu));
        pop.set_parent(self.area());
        pop.set_has_arrow(false);
        pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        pop.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        popup_soon(&pop);
    }

    /// One blink of the caret; false when it stops (shown): still for `BLINK_STOP`, or the keyboard is elsewhere.
    fn blink(&self) -> bool {
        let Ok(mut a) = self.app.try_borrow_mut() else { return true };
        if !a.focused || !self.window.is_active() || self.last_input.get().elapsed() > BLINK_STOP {
            if !a.caret_on {
                a.caret_on = true;
                drop(a);
                self.area().queue_draw();
            }
            return false;
        }
        a.caret_on = !a.caret_on;
        drop(a);
        self.area().queue_draw();
        true
    }

    /// Background work finished (or is still running: then again soon).
    fn poll(&self) {
        // (the app busy: looked at again soon)
        let busy = self.app.try_borrow_mut().is_err();
        let running = busy || self.guarded(|a| a.poll_jobs()).unwrap_or(false);
        self.refresh();
        if running && !self.polling.get() {
            self.polling.set(true);
            glib::timeout_add_local_once(Duration::from_millis(100), || {
                if let Some(ui) = get_ui() {
                    ui.polling.set(false);
                    ui.poll();
                }
            });
        }
    }

    pub fn apply_theme(&self) {
        let Ok(a) = self.app.try_borrow() else { return };
        let t = a.theme.clone();
        let dark = a.dark();
        drop(a);
        if let Some(gs) = gtk4::Settings::default() {
            gs.set_gtk_application_prefer_dark_theme(dark);
        }
        self.css_dark.set(Some(dark));
        let css = format!(
            ".slate-bar {{ background-color: {frame}; padding: 6px 10px; border-bottom: 1px solid {border}; }}
             .slate-bar.slate-bottom {{ border-bottom: none; border-top: 1px solid {border}; }}
             .slate-bar button.toggle {{ min-width: 0; padding-left: 6px; padding-right: 6px; }}
             .slate-notice {{ background-color: {notice}; color: {text}; padding: 6px 12px; }}
             .slate-notice label {{ color: {text}; }}
             menubar, .slate-menurow {{ background-color: {frame}; color: {text}; }}
             .slate-theme {{ min-height: 0; min-width: 0; padding: 2px 8px; margin: 0 4px; color: {text}; }}
             .slate-titlebar, .slate-titlebar:backdrop {{ background-color: {frame}; background-image: none; box-shadow: none; }}
             .slate-titlebar windowcontrols button {{ color: {text}; }}
             menubar > item {{ color: {text}; }}
             window {{ background-color: {frame}; }}",
            frame = hex(t.frame),
            border = hex(t.border),
            notice = hex(t.notice_bg),
            text = hex(t.text),
        );
        self.css.load_from_data(&css);
        self.queue_all();
    }

    fn queue_all(&self) {
        self.redraw_text();
        // (the tab strip only when what it shows changed: typing changes nothing there after its first key)
        let key = self.app.try_borrow().ok().map(|a| {
            let extra = (self.tabs.width(), self.tabs.height(), self.first_tab.get(), self.hover.get(), self.tabs.pango_context().serial());
            chrome::strip_key(&a, extra)
        });
        if key.is_none() || self.strip_drawn.replace(key) != key {
            self.tabs.queue_draw();
            self.tabs2.queue_draw();
        }
        self.status.queue_draw();
        if self.path_bar.is_visible() {
            self.path_bar.queue_draw();
        }
        if self.panel.is_visible() {
            self.panel.queue_draw();
        }
    }

    /// The structure panel's width for `want`: at least `PANEL_MIN`, at most 60% of the window (half of a narrow
    /// one), so the text keeps room for its lines.
    fn panel_width(&self, want: f64) -> f64 {
        let w = self.window.width() as f64;
        let max = if w <= 0.0 { want } else if w < 900.0 { w * 0.5 } else { w * 0.6 };
        want.min(max).max(structure::PANEL_MIN)
    }

    /// A click on the path bar: a segment goes to its value, the button shows or hides the panel.
    fn path_pressed(&self, x: f64) {
        let part = structure::path_part_at(&self.path_segs.borrow(), self.path_bar.width() as f64, self.path_bar.height() as f64, x);
        match part {
            Some(structure::PathPart::Seg(i)) => {
                self.with(|a| a.jump_path(i));
            }
            Some(structure::PathPart::Toggle) => self.command(Cmd::ToggleStructure),
            None => {}
        }
        self.area().grab_focus();
    }

    /// A click on the structure panel (`n` presses).
    fn panel_pressed(&self, n: i32, x: f64, y: f64) {
        let (w, h) = (self.panel.width() as f64, self.panel.height() as f64);
        let part = self.app.try_borrow().ok().and_then(|a| structure::panel_part_at(&a.tab().structure, w, h, x, y));
        match part {
            Some(structure::PanelPart::Close) => self.command(Cmd::ToggleStructure),
            Some(structure::PanelPart::Bar(f)) => {
                self.guarded(|a| {
                    let i = a.active;
                    structure::scroll_to(&mut a.tabs[i].structure, (h - structure::header_h()).max(0.0), f);
                });
                self.panel.queue_draw();
            }
            Some(structure::PanelPart::Row(k, chevron)) => {
                self.with(|a| a.struct_click(k, chevron, n == 2));
                if !chevron {
                    self.area().grab_focus();
                }
            }
            _ => {}
        }
    }

    /// Shows what the app asked for and what changed: dialogs, the clipboard, the title, the find bar, a redraw.
    pub fn refresh(&self) {
        // (a panic in here is logged by the panic hook; Slate carries on)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.refresh_now()));
    }

    fn refresh_now(&self) {
        // (Go back's places follow the caret: after every change, which all end here)
        if let Ok(mut a) = self.app.try_borrow_mut() {
            a.note_spot();
            if self.tab_drag.get().is_none() {
                a.tidy_blank();
            }
        }
        loop {
            let asks = match self.app.try_borrow_mut() {
                Ok(mut a) => std::mem::take(&mut a.asks),
                Err(_) => return,
            };
            if asks.is_empty() {
                break;
            }
            for ask in asks {
                self.ask(ask);
            }
        }
        let Ok(mut a) = self.app.try_borrow_mut() else { return };
        if let Some(t) = a.copy_out.take() {
            match &self.test {
                Some(test) => *test.clipboard.borrow_mut() = t,
                None => self.text.clipboard().set_text(&t),
            }
        }
        if std::mem::take(&mut a.paste_wanted) {
            match &self.test {
                Some(test) => {
                    let t = test.clipboard.borrow().clone();
                    a.paste_text(&t);
                }
                None => {
                    let cb = self.text.clipboard();
                    glib::spawn_future_local(async move {
                        if let Ok(Some(t)) = cb.read_text_future().await {
                            if let Some(ui) = get_ui() {
                                let t = t.to_string();
                                ui.with(|a| a.paste_text(&t));
                            }
                        }
                    });
                }
            }
        }
        // A new selection (made with the keys, Select all, Find...) becomes the primary selection, what a middle click
        // pastes, as in GTK's own text boxes; one the mouse is still making becomes it when the button is let go.
        if self.test.is_none() {
            let tab = a.tab();
            let sel = tab.view.sel;
            let now = (tab.id, sel.start(), sel.end());
            if !sel.is_empty() && tab.view.drag.is_none() && self.primary_sel.get() != now {
                self.primary_sel.set(now);
                if sel.end() - sel.start() <= 4 << 20 {
                    let t = String::from_utf8_lossy(&tab.doc.read(sel.start(), sel.end())).into_owned();
                    if let Some(d) = gdk::Display::default() {
                        d.primary_clipboard().set_text(&t);
                    }
                }
            }
        }
        let theme_changed = a.theme.dark != a.dark();
        if theme_changed {
            a.apply_theme();
        }
        // (View → Split: what showing another tab did to it, then the widgets; the styles for its views' word wrap
        // and zoom, or the settings')
        a.split_follow();
        let remake = std::mem::take(&mut a.restyle);
        styles_follow(&mut a, &self.text.pango_context(), remake);
        self.put_split(&a);
        self.place_find(&a);
        a.follow_find_bar();
        a.keep_count();
        let structured = a.tab().lang.has_structure();
        let (show_path, show_panel) = (a.tab().lang.has_path_bar() && a.settings.path_bar, structured && a.settings.structure_panel);
        if self.path_bar.is_visible() != show_path {
            self.path_bar.set_visible(show_path);
        }
        if self.panel.is_visible() != show_panel {
            self.panel.set_visible(show_panel);
        }
        let pw = self.panel_width(a.settings.structure_width as f64) as i32;
        if self.panel.width_request() != pw {
            self.panel.set_width_request(pw);
        }
        let (wait, moved) = a.update_structure(show_path, show_panel);
        if moved {
            let body_h = (self.panel.height() as f64 - structure::header_h()).max(200.0);
            let i = a.active;
            structure::scroll_to_selected(&mut a.tabs[i].structure, body_h);
        }
        if wait && !self.struct_timer.get() {
            self.struct_timer.set(true);
            glib::timeout_add_local_once(crate::structure::PAUSE + Duration::from_millis(10), || {
                if let Some(ui) = get_ui() {
                    ui.struct_timer.set(false);
                    ui.poll();
                }
            });
        }
        if a.doc_counts_now() && !self.count_timer.get() {
            self.count_timer.set(true);
            glib::timeout_add_local_once(Duration::from_millis(350), || {
                if let Some(ui) = get_ui() {
                    ui.count_timer.set(false);
                    ui.poll();
                }
            });
        }
        self.sync_menu(&a);
        if std::mem::take(&mut a.reveal_pending) {
            let center = std::mem::take(&mut a.reveal_center);
            drop(a);
            let g = self.geom();
            let Ok(mut b) = self.app.try_borrow_mut() else { return };
            b.with_view(&g, |v, cx| v.reveal(cx, center));
            a = b;
        }
        if std::mem::take(&mut a.dirty_title) {
            let tab = a.tab();
            let mut title = tab.title();
            if tab.doc.is_dirty() {
                title = format!("• {title}");
            }
            if let Some(dir) = tab.doc.path.as_ref().and_then(|p| p.parent()) {
                title = format!("{title} ({})", dir.display());
            }
            self.window.set_title(Some(&format!("{title} — Slate")));
        }
        // the find bar
        self.syncing.set(true);
        self.find_box.set_visible(a.find.open);
        self.replace_row.set_visible(a.find.replace);
        if self.find_entry.text().as_str() != a.find.query.text {
            self.find_entry.set_text(&a.find.query.text);
        }
        self.case_btn.set_active(a.find.query.match_case);
        self.word_btn.set_active(a.find.query.whole_word);
        self.regex_btn.set_active(a.find.query.regex);
        self.sel_btn.set_active(a.tab().view.scope.is_some());
        self.tabs_btn.set_active(a.find.all_tabs);
        self.enter_btn.set_label(a.find.on_enter.label());
        let count = match (&a.find.error, &a.find.found) {
            (Some(e), _) => e.clone(),
            (None, Some((_, f))) if f.count == 0 => "No results".into(),
            // (counted before the last edit: its places may have moved)
            (None, Some((v, f))) if *v != a.tab().doc.version => format!("{} found", f.count),
            (None, Some((_, f))) => {
                let sel = a.tab().view.sel;
                let k = f.positions.iter().position(|p| *p == (sel.start(), sel.end()));
                match k {
                    Some(k) => format!("{} of {}", k + 1, f.count),
                    None => format!("{} found", f.count),
                }
            }
            _ => String::new(),
        };
        self.find_count.set_text(&count);
        // the notice
        match &a.tab().notice {
            Some(n) => {
                self.notice_label.set_text(n);
                self.notice.set_visible(true);
                self.notice_save_as.set_visible(a.tab().notice_save_as);
            }
            None => self.notice.set_visible(false),
        }
        // (each view's own word wrap: View → Split's other view has its own style)
        let k = self.keyboard_pane();
        let wraps = |pane: usize| if pane == k { &a.style } else { a.style2.as_ref().unwrap_or(&a.style) }.wrap;
        self.hbar.set_visible(!wraps(0));
        self.hbar2.set_visible(!wraps(1));
        // (logging out waited for unsaved work the session can't keep: not any more once it's dealt with)
        if let Some(cookie) = self.inhibited.get() {
            if !(0..a.tabs.len()).any(|i| a.tabs[i].doc.is_dirty() && !session::keeps(&a, i)) {
                self.gtk_app.uninhibit(cookie);
                self.inhibited.set(None);
            }
        }
        let find_open = a.find.open;
        self.syncing.set(false);
        let dark = a.theme.dark;
        let shortcuts = std::mem::take(&mut a.shortcuts_changed);
        drop(a);
        if shortcuts {
            set_accels(self);
        }
        if self.css_dark.get() != Some(dark) {
            self.apply_theme();
        }
        if !find_open && GtkWindowExt::focus(&self.window).is_some_and(|f| f.is_ancestor(&self.find_box)) {
            self.area().grab_focus();
        }
        self.queue_all();
    }

    /// Settings → Interface text size (issue #8): the tab strip and status bar as high as their text needs, and GTK's
    /// own parts in the font size picked (the desktop's font, scaled; as the desktop has it again for 0).
    fn apply_ui_size(&self, a: &App) {
        let n = if a.settings.ui_size >= 100 { a.settings.ui_size.min(200) } else { 0 };
        if self.ui_size.replace(n) == n {
            return;
        }
        let k = chrome::ui_k(&a.settings);
        self.tabs.set_content_height((chrome::TAB_H * k) as i32);
        self.tabs2.set_content_height((chrome::TAB_H * k) as i32);
        self.status.set_content_height((chrome::STATUS_H * k) as i32);
        structure::set_scale(k);
        self.path_bar.set_content_height(structure::path_h() as i32);
        self.path_bar.queue_draw();
        self.panel.queue_draw();
        if let Some(gs) = gtk4::Settings::default() {
            if self.desktop_font.borrow().is_none() {
                *self.desktop_font.borrow_mut() = gs.gtk_font_name().map(|f| f.to_string());
            }
            if let Some(base) = self.desktop_font.borrow().clone() {
                let mut d = pango::FontDescription::from_string(&base);
                if n >= 100 && d.size() > 0 {
                    d.set_size((d.size() as f64 * k) as i32);
                }
                gs.set_gtk_font_name(Some(&d.to_string()));
            }
        }
        self.tabs.queue_draw();
        self.tabs2.queue_draw();
        self.status.queue_draw();
    }

    /// Settings → Find bar → At the bottom (issue #9): the notice, then the find bar, just above the status bar; else under
    /// the menu bar (and the tab strip) as usual. Opening them then doesn't move the text.
    fn place_bars(&self, bottom: bool) {
        if self.bars_bottom.replace(bottom) == bottom {
            return;
        }
        let Some(root) = self.notice.parent().and_then(|p| p.downcast::<gtk4::Box>().ok()) else { return };
        // (the find bar over a view, with a tab bar for each view: only the notice moves; `place_find` puts the bar)
        let in_row = self.find_box.parent().is_some_and(|p| p == root.clone().upcast::<gtk4::Widget>());
        if bottom {
            root.reorder_child_after(&self.notice, self.paned.parent().as_ref());
            if in_row {
                root.reorder_child_after(&self.find_box, Some(&self.notice));
            }
            self.find_box.add_css_class("slate-bottom");
        } else {
            // (the path bar's neighbor above them now: the tab strip, or the menu bar)
            let above = if in_row { self.path_bar.prev_sibling() } else { None };
            if in_row {
                root.reorder_child_after(&self.find_box, above.as_ref());
                root.reorder_child_after(&self.notice, Some(&self.find_box));
            } else {
                root.reorder_child_after(&self.notice, self.path_bar.prev_sibling().as_ref());
            }
            self.find_box.remove_css_class("slate-bottom");
        }
    }

    /// Settings → Hide the menu bar: the bar shows, and menu `i` opens.
    fn open_hidden_menu(&self, i: usize) {
        self.menu_row.set_visible(true);
        MENU_NEXT.set(Some(i));
        open_menu_soon(self.menu_items.clone(), 5);
    }

    /// The hidden menu bar goes once no menu of it is open (or on its way).
    fn hide_menu_row_if_idle(&self) {
        let hide = self.app.try_borrow().is_ok_and(|a| a.settings.hide_menu_bar);
        let open = MENU_NEXT.get().is_some() || self.menu_items.iter().filter_map(|w| w.upgrade()).any(|w| popover_of(&w).is_some_and(|p| p.is_visible()));
        if hide && !open {
            self.menu_row.set_visible(false);
        }
    }

    /// The menus' check marks and dots follow the app: Word wrap, Line numbers, the theme, the tab's line breaks and
    /// language.
    fn sync_menu(&self, a: &App) {
        let tab = a.tab();
        let theme = a.settings.theme;
        let (split, panes) = (a.split.filter(|s| !s.bars).map(|s| s.dir), a.split.filter(|s| s.bars).map(|s| s.dir));
        let checks = [
            ("split-right", split == Some(crate::split::Dir::Right)),
            ("split-down", split == Some(crate::split::Dir::Down)),
            ("two-panes", panes.is_some()),
            ("panes-right", panes == Some(crate::split::Dir::Right)),
            ("panes-down", panes == Some(crate::split::Dir::Down)),
            ("results-other-pane", a.settings.results_other_pane),
            ("wrap", a.look(false).wrap),
            ("line-numbers", a.style.line_numbers),
            ("show-whitespace", a.settings.show_whitespace),
            ("structure-panel", a.settings.structure_panel),
            ("path-bar", a.settings.path_bar),
            ("spell-check", a.settings.spell_check),
            ("title-bar-tabs", a.settings.tabs_in_title_bar),
            ("close-with-last-tab", a.settings.close_with_last_tab),
            ("close-tags", a.settings.close_tags),
            ("drag-text", a.settings.drag_text),
            ("find-close-on-leave", a.settings.find_close_on_leave),
            ("find-per-tab", a.settings.find_per_tab),
            ("multi-cursor", a.settings.multi_cursor),
            ("theme-system", theme == ThemeMode::System),
            ("theme-light", theme == ThemeMode::Light),
            ("theme-dark", theme == ThemeMode::Dark),
            ("eol-lf", tab.doc.eol == Eol::Lf),
            ("eol-crlf", tab.doc.eol == Eol::Crlf),
            ("read-only", tab.read_only || tab.filter.is_some() || tab.results.is_some()),
            ("restore-session", a.settings.restore_session),
            ("lang-for-ending", tab.lang_key().is_some_and(|k| a.settings.lang_for(&k) == Some(tab.lang))),
            ("reopen-where-left", a.settings.reopen_where_left),
            ("hide-menu-bar", a.settings.hide_menu_bar),
            ("scrollbar-by-text", a.settings.thumb_by_text),
            ("bars-at-bottom", a.settings.bars_at_bottom),
        ];
        for (name, on) in checks {
            self.set_action_state(name, on.to_variant());
        }
        self.set_action_state("set-lang", tab.lang.label().to_variant());
        self.set_action_state("enter-mode", a.find.on_enter.name().to_variant());
        self.place_bars(a.settings.bars_at_bottom);
        // Settings → Hide the menu bar: shown again at once; hidden once its menus are closed
        if !a.settings.hide_menu_bar && !self.menu_row.is_visible() {
            self.menu_row.set_visible(true);
        } else if a.settings.hide_menu_bar && self.menu_row.is_visible() {
            glib::timeout_add_local_once(Duration::from_millis(300), || {
                if let Some(ui) = get_ui() {
                    ui.hide_menu_row_if_idle();
                }
            });
        }
        self.set_action_state("save-encoding", encoding_key(tab.doc.encoding).to_variant());
        self.set_action_state("indent", if tab.indent == crate::edit::Indent::Tabs { "tabs" } else { "spaces" }.to_variant());
        let width = match tab.indent {
            crate::edit::Indent::Spaces(n) => n,
            crate::edit::Indent::Tabs => a.settings.tab_size,
        };
        self.set_action_state("tab-size", (width as i32).to_variant());
        self.set_action_state("json-indent", (a.settings.json_indent as i32).to_variant());
        self.set_action_state("font-size", (a.settings.font_size.round() as i32).to_variant());
        let ui_size = if a.settings.ui_size >= 100 { a.settings.ui_size.min(200) } else { 0 };
        self.set_action_state("ui-size", (ui_size as i32).to_variant());
        self.apply_ui_size(a);
        self.set_action_state("font", a.settings.font.to_variant());
        self.set_action_state("show-tab", (a.active as i32).to_variant());
        // (what the button switches to)
        let (icon, tip) = if a.theme.dark { ("weather-clear-symbolic", "Light theme") } else { ("weather-clear-night-symbolic", "Dark theme") };
        if self.theme_btn.icon_name().as_deref() != Some(icon) {
            self.theme_btn.set_icon_name(icon);
            self.theme_btn.set_tooltip_text(Some(tip));
        }
        // Format → Language → Always open …: for a file's ending (or name without one) and its language, unless that's
        // what Slate does anyway
        let path = tab.doc.path.as_ref().map(|p| p.to_string_lossy().into_owned());
        let want = tab
            .lang_key()
            .zip(path)
            .filter(|(k, p)| a.settings.lang_for(k).is_some() || !crate::highlight::own_choice(p, tab.lang))
            .map(|(k, _)| (k.item(tab.lang), tab.lang));
        if *self.lang_extra_for.borrow() != want {
            self.lang_extra.remove_all();
            if let Some((item, _)) = &want {
                self.lang_extra.append(Some(item), Some("win.lang-for-ending"));
            }
            *self.lang_extra_for.borrow_mut() = want;
        }
        // View's structure panel and path bar: for JSON and XML (Markdown: the panel), named for the one shown
        let lang = tab.lang.has_structure().then_some(tab.lang);
        if self.view_extra_for.get() != lang {
            self.view_extra.remove_all();
            if let Some(l) = lang {
                let what = match l {
                    Lang::Xml => "XML",
                    Lang::Markdown => "Markdown",
                    Lang::Html => "HTML",
                    _ => "JSON",
                };
                let mut items = vec![(format!("{what} structure panel"), "structure-panel")];
                if l.has_path_bar() {
                    items.push((format!("{what} path bar"), "path-bar"));
                }
                for (label, action) in items {
                    let item = gio::MenuItem::new(Some(&label), Some(&format!("win.{action}")));
                    if action == "structure-panel" {
                        item.set_attribute_value("accel", Some(&"<Control><Shift>o".to_variant()));
                    }
                    self.view_extra.append_item(&item);
                }
            }
            self.view_extra_for.set(lang);
        }
        // Formatting indent: in the Format menu for JSON and XML only
        let structured = matches!(tab.lang, Lang::Json | Lang::Xml);
        if self.format_extra_shown.get() != structured {
            self.format_extra.remove_all();
            if structured {
                let widths = gio::Menu::new();
                for n in [2i32, 3, 4, 8] {
                    widths.append_item(&valued_item(&format!("{n} spaces"), "json-indent", n));
                }
                self.format_extra.append_submenu(Some("Formatting indent"), &widths);
            }
            self.format_extra_shown.set(structured);
        }
        // JSON's and XML's items only for those files; Open files or Stop opening files with Slate, whichever applies
        let default = self.is_default.get();
        let csv = matches!(tab.lang, Lang::Csv | Lang::CsvSemi | Lang::Tsv);
        let on = [
            ("json-format", tab.lang == Lang::Json),
            ("json-minify", tab.lang == Lang::Json),
            ("json-check", tab.lang == Lang::Json),
            ("xml-format", tab.lang == Lang::Xml),
            ("xml-minify", tab.lang == Lang::Xml),
            ("xml-check", tab.lang == Lang::Xml),
            ("csv-check", csv),
            ("csv-sort", csv),
            ("csv-sort-desc", csv),
            ("make-default", !default),
            ("stop-default", default),
            // (greyed out for a tab without a file)
            ("reload", tab.doc.path.is_some()),
            ("reveal-file", tab.doc.path.is_some()),
            ("copy-path", tab.doc.path.is_some()),
            ("insert-filename", tab.doc.path.is_some()),
            ("reopen-encoding", tab.doc.path.is_some()),
            ("unhighlight-search", !a.highlights.is_empty()),
            // (View → Split's, with the split; F6 says how to split without one)
            ("view-bigger", a.split.is_some()),
            ("view-smaller", a.split.is_some()),
            ("close-view", a.split.is_some()),
            ("close-other-view", a.split.is_some()),
            ("search-again", tab.results.is_some() || tab.filter.is_some()),
            ("reopen-closed", !a.closed.is_empty()),
            ("move-to-other-view", a.tabs.len() > 1),
            ("swap-panes", a.bars()),
        ];
        for (name, enabled) in on {
            if let Some(action) = self.win_actions.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                if action.is_enabled() != enabled {
                    action.set_enabled(enabled);
                }
            }
        }
        // (Ctrl+W closes the view with the keyboard while the split is on, its tab staying open)
        if self.close_says_view.get() != a.ctrl_w_closes_view() {
            self.close_says_view.set(a.ctrl_w_closes_view());
            let label = if a.ctrl_w_closes_view() { "Close this view" } else { "Close tab" };
            self.close_menu.remove(0);
            self.close_menu.insert_item(0, &gio::MenuItem::from_model(&section(&[(label, "close-tab")]), 0));
        }
        if self.recent_shown.borrow().as_deref() != Some(a.settings.recent.as_slice()) {
            fill_recent(&self.recent_menu, &a.settings.recent);
            *self.recent_shown.borrow_mut() = Some(a.settings.recent.clone());
        }
    }

    fn set_action_state(&self, name: &str, state: glib::Variant) {
        if let Some(action) = self.win_actions.lookup_action(name).and_downcast::<gio::SimpleAction>() {
            if action.state().as_ref() != Some(&state) {
                action.set_state(&state);
            }
        }
    }

    /// After painting: the scrollbars show where the view is.
    fn sync_scrollbars(&self) {
        // (where each view is: (length, shown, widest row, sideways, top))
        // (the value is the top's offset, up to the length less the bytes on screen, as it always was; once the lines
        // are counted the page is sized so the thumb is `view::View::bar`'s share of the bar, one size, the range
        // growing to match: nothing more to work out for each frame)
        let place = |tab: &app::Tab, v: &view::View| {
            let len = tab.doc.len().max(1) as f64;
            let end = v.rows.last().map_or(0, |r| r.seg.end + r.seg.eol as u64);
            let shown = end.saturating_sub(v.top).max(1) as f64;
            match v.bar {
                Some(share) if share < 1.0 && shown < len => {
                    let upper = (len - shown) / (1.0 - share);
                    (upper, (share * upper).max(1.0), v.max_w, v.scroll_x, v.top as f64)
                }
                _ => (len, shown, v.max_w, v.scroll_x, v.top as f64),
            }
        };
        let Ok(a) = self.app.try_borrow() else { return };
        let mine = place(a.tab(), &a.tab().view);
        // View → Split: the other view's too (another tab's view, or the tab shown's second one)
        let other = a.split.and_then(|s| {
            let t = a.tabs.iter().find(|t| t.id == s.other)?;
            let v = if t.id == a.tab().id { t.view2.as_ref()? } else { &t.view };
            Some(place(t, v))
        });
        drop(a);
        let k = self.keyboard_pane();
        self.syncing.set(true);
        for (pane, p) in [(k, Some(mine)), (1 - k, other)] {
            let Some((len, shown, max_w, scroll_x, top)) = p else { continue };
            let (vbar, hbar) = if pane == 1 { (&self.vbar2, &self.hbar2) } else { (&self.vbar, &self.hbar) };
            let width = self.geom_of(pane).width;
            vbar.adjustment().configure(top, 0.0, len.max(shown), (shown / 3.0).max(1.0), shown, shown);
            hbar.adjustment().configure(scroll_x, 0.0, (max_w + 40.0).max(width), 20.0, width, width);
        }
        self.syncing.set(false);
    }

    /// Text area `pane` drawn (View → Split: 1 is the second one): the view with the keyboard, or the other one.
    fn paint_text(&self, pane: usize, area: &gtk4::DrawingArea, cr: &cairo::Context, w: f64, h: f64) {
        // (a panic while drawing is only logged: showing a message would draw, and fail, again)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.paint_text_now(pane, area, cr, w, h)));
        if !self.painted.replace(true) {
            mark("painted");
            if self.test.is_none() {
                session::restored();
            }
        }
    }

    fn paint_text_now(&self, pane: usize, area: &gtk4::DrawingArea, cr: &cairo::Context, w: f64, h: f64) {
        let started = Instant::now();
        let _timing = Timing("paint", started);
        let Ok(mut a) = self.app.try_borrow_mut() else { return };
        set_color(cr, a.theme.surface);
        cr.paint().ok();
        if pane == a.split.map_or(0, |s| s.second as usize) {
            self.paint_view(&mut a, area, cr, w, h, true, true);
        } else {
            // (View → Split: the other view, drawn as the one with the keyboard is: its tab and view put in their
            // place meanwhile)
            let same = a.split.is_some_and(|s| s.other == a.tab().id);
            a.as_other_view(|a| self.paint_view(a, area, cr, w, h, false, same));
        }
        // (a tab dragged over the text: the pane, or the half of it, where it goes)
        if let Some(d) = self.tab_drop.get().filter(|d| d.text && (a.split.is_none() || d.to == pane)) {
            let all = (0.0, 0.0, w, h);
            let (x, y, w, h) = if a.split.is_some() { all } else { crate::split::half(all, a.panes_dir(), d.to) };
            if let Some(c) = a.theme.drop_area() {
                set_color(cr, c);
                cr.rectangle(x, y, w, h);
                let _ = cr.fill();
            }
            set_color(cr, a.theme.accent);
            cr.set_line_width(2.0);
            chrome::rounded(cr, x + 2.0, y + 2.0, (w - 4.0).max(1.0), (h - 4.0).max(1.0), 4.0);
            let _ = cr.stroke();
        }
        drop(a);
        glib::idle_add_local_once(|| {
            if let Some(ui) = get_ui() {
                ui.sync_scrollbars();
            }
        });
    }

    /// The tab shown's text in `area`: the view with the keyboard (`keyboard`: its caret, the input method's place),
    /// or the other one; `find_marks`: the find bar's matches marked.
    #[allow(clippy::too_many_arguments)]
    fn paint_view(
        &self,
        a: &mut App,
        area: &gtk4::DrawingArea,
        cr: &cairo::Context,
        w: f64,
        h: f64,
        keyboard: bool,
        find_marks: bool,
    ) {
        let gw = self.gutter_width(a);
        let g = Geom { pango: area.pango_context(), width: (w - gw - PAD * 2.0).max(40.0), height: h };
        let focused = keyboard && area.has_focus() && self.window.is_active();
        let caret_on = a.caret_on;
        if !keyboard && std::mem::take(&mut a.reveal_other) {
            a.with_view(&g, |v, cx| v.reveal(cx, false));
        }
        // (the rows for where the view is now: after a jump, the last frame's were somewhere else)
        a.with_view(&g, |v, cx| v.layout_rows(cx));
        let (top, until) = {
            let v = &a.tab().view;
            (v.top, v.rows.last().map(|r| r.seg.end + 1).unwrap_or(v.top + (1 << 20)))
        };
        // (the find bar's matches in the other view only when it shows the same tab)
        let matches = if find_marks { a.visible_matches(top, until.max(top + 1)) } else { Vec::new() };
        let marks = a.visible_marks(top, until.max(top + 1));
        let wrong = a.misspelled(&g, focused);
        if keyboard && std::mem::take(&mut a.speller_wanted) {
            // (made a moment after the window shows, as it takes a while; at once in test mode)
            if self.test.is_some() {
                a.make_speller(true);
                area.queue_draw();
            } else {
                glib::timeout_add_local_once(Duration::from_millis(300), || {
                    if let Some(ui) = get_ui() {
                        ui.with(|a| a.make_speller(false));
                        // (F7 pressed while it was starting)
                        if ui.with(|a| std::mem::take(&mut a.f7_wanted)).unwrap_or(false) {
                            ui.command(Cmd::NextMisspelling);
                        }
                    }
                });
            }
        }
        let overtype = a.overtype;
        // (the current line in the view with the keyboard only, the find bar's included: discussion #27)
        let (ox, line) = (gw + PAD, keyboard);
        a.with_view(&g, |v, cx| v.paint(cx, cr, ox, focused, line, caret_on, &matches, &marks, &wrong, overtype));
        if gw > 0.0 {
            let t = a.theme.clone();
            set_color(cr, t.surface);
            cr.rectangle(0.0, 0.0, gw, h);
            let _ = cr.fill();
            let caret_line = {
                let tab = a.tab();
                tab.doc.line_of(tab.view.sel.caret)
            };
            let (font, baseline, ctx) = (&a.style.font, a.style.baseline, area.pango_context());
            // (borrowed: a tab of matching lines' map has a line for each of them)
            let tab = a.tab();
            let map = tab.filter.as_ref().map(|f| &f.map);
            for r in tab.view.rows.iter() {
                let Some(n) = r.line_no else { continue };
                // (a tab of matching lines: the number in the file they came from)
                let shown = match &map {
                    Some(m) => match m.source(n - 1) {
                        Some(s) => s + 1,
                        None => continue,
                    },
                    None => n,
                };
                // (the numbers on screen stay from one frame to the next: their layouts are kept)
                let l = chrome::text_layout_kept(&ctx, font, &shown.to_string(), 1000.0);
                let lw = l.pixel_size().0 as f64;
                let line = l.line_readonly(0);
                set_color(cr, if Some(n - 1) == caret_line { t.gutter_active } else { t.gutter });
                cr.move_to(gw - PAD - lw, r.y + baseline);
                if let Some(line) = line {
                    pangocairo::functions::show_layout_line(cr, &line);
                }
            }
        }
        // bookmarks: a bar at the left edge, on the first row of each line marked
        {
            let tab = a.tab();
            if !tab.view.bookmarks.is_empty() {
                set_color(cr, a.theme.accent);
                for r in &tab.view.rows {
                    if r.line == 0 && r.seg.line_start && tab.view.bookmarks.binary_search(&r.seg.start).is_ok() {
                        cr.rectangle(1.0, r.y + 2.0, 3.0, a.style.row_h - 4.0);
                    }
                }
                let _ = cr.fill();
            }
        }
        // View → Split: the view without the keyboard dimmed; in high contrast, a line in the accent color along the
        // top of the one with it instead (`Theme::other_view_dim`)
        if a.split.is_some() {
            match a.theme.other_view_dim() {
                Some(dim) if !keyboard => {
                    set_color(cr, dim);
                    cr.rectangle(0.0, 0.0, w, h);
                    let _ = cr.fill();
                }
                None if keyboard => {
                    set_color(cr, a.theme.accent);
                    cr.rectangle(0.0, 0.0, w, 2.0);
                    let _ = cr.fill();
                }
                _ => {}
            }
        }
        // where the input method shows its candidates
        if !keyboard {
            return;
        }
        if let Some((x, y, cw, ch)) = a.with_view(&g, |v, cx| v.caret_rect(cx)) {
            self.im.set_cursor_location(&gdk::Rectangle::new((x + gw + PAD) as i32, y as i32, cw as i32, ch as i32));
        }
    }

    /// Closing: tabs whose unsaved text the session can't keep are asked about one at a time; then the session and
    /// the settings are written and the window goes.
    pub fn try_quit(&self) {
        let pending = {
            let Ok(mut a) = self.app.try_borrow_mut() else { return };
            if !a.quitting {
                // (a new try: the session may be writable again)
                a.session_failed = false;
            }
            a.quitting = true;
            if a.tabs.iter().any(|t| t.saving()) {
                return; // waits for the saves (`finish_save` carries on)
            }
            (0..a.tabs.len()).find(|&i| a.tabs[i].doc.is_dirty() && !session::keeps(&a, i)).map(|i| a.tabs[i].id)
        };
        if let Some(tab) = pending {
            self.ask(Ask::CloseUnsaved { tab });
            return;
        }
        let written = self.guarded(|a| {
            // (in a test, only with `persist`: then a restart can be tried, as on Windows)
            let ok = session::save(a);
            self.save_settings(a);
            ok || a.session_failed || !a.tabs.iter().any(|t| t.doc.is_dirty()) || {
                // The session can't be written (a full or read-only disk): every unsaved tab is asked about.
                a.session_failed = true;
                false
            }
        });
        match written {
            Some(true) => {}
            Some(false) => return self.try_quit(),
            None => {
                // The write panicked: as if it failed, so every unsaved tab is asked about (once: after that, it's
                // closing that went wrong, and the questions were answered).
                let first = self.app.try_borrow_mut().is_ok_and(|mut a| {
                    a.quitting = true;
                    !std::mem::replace(&mut a.session_failed, true)
                });
                if first {
                    return self.try_quit();
                }
            }
        }
        // (an orderly end: a start that never drew its window doesn't count as one that crashed while restoring)
        if self.test.is_none() {
            session::restored();
        }
        if let Ok(mut a) = self.app.try_borrow_mut() {
            a.end_waits();
        }
        self.closing.set(true);
        self.window.close();
    }

    fn ask(&self, ask: Ask) {
        if matches!(ask, Ask::Shortcuts) {
            return self.show_shortcuts();
        }
        if matches!(ask, Ask::ChangeShortcuts) {
            return self.change_shortcuts();
        }
        if matches!(ask, Ask::SpellMenu) {
            return self.spell_menu_at_caret();
        }
        // (F7's next part, once the window has answered what came in)
        if matches!(ask, Ask::F7More) {
            glib::timeout_add_local_once(Duration::from_millis(1), || {
                if let Some(ui) = get_ui() {
                    let g = ui.geom();
                    ui.with(|a| a.f7_slice(&g));
                }
            });
            return;
        }
        if let Some(test) = &self.test {
            test.asked.borrow_mut().push(format!("{ask:?}"));
            let answer = test.answers.borrow_mut().pop_front().unwrap_or_default();
            self.answer(ask, &answer);
            return;
        }
        match ask {
            Ask::Open => {
                #[allow(deprecated)]
                let chooser = gtk4::FileChooserNative::new(Some("Open"), Some(&self.window), gtk4::FileChooserAction::Open, Some("_Open"), Some("_Cancel"));
                #[allow(deprecated)]
                chooser.set_select_multiple(true);
                let keep = keep_until_answered(&chooser);
                #[allow(deprecated)]
                chooser.connect_response(move |c, r| {
                    if r == gtk4::ResponseType::Accept {
                        let files = c.files();
                        let paths: Vec<PathBuf> = (0..files.n_items()).filter_map(|k| files.item(k).and_downcast::<gio::File>()).filter_map(|f| f.path()).collect();
                        if let Some(ui) = get_ui() {
                            ui.with(|a| a.open_paths(&paths));
                        }
                    }
                    keep.take();
                    c.destroy();
                });
                #[allow(deprecated)]
                chooser.show();
            }
            Ask::SaveAs { tab, close_after } => {
                #[allow(deprecated)]
                let chooser = gtk4::FileChooserNative::new(Some("Save as"), Some(&self.window), gtk4::FileChooserAction::Save, Some("_Save"), Some("_Cancel"));
                if let Some(path) = self.app.borrow().index_of(tab).and_then(|i| self.app.borrow().tabs[i].doc.path.clone()) {
                    #[allow(deprecated)]
                    let _ = chooser.set_file(&gio::File::for_path(&path));
                } else {
                    #[allow(deprecated)]
                    chooser.set_current_name("Untitled.txt");
                }
                let keep = keep_until_answered(&chooser);
                #[allow(deprecated)]
                chooser.connect_response(move |c, r| {
                    if let Some(ui) = get_ui() {
                        ui.asking.set(ui.asking.get().saturating_sub(1));
                    }
                    if r == gtk4::ResponseType::Accept {
                        if let Some(path) = c.file().and_then(|f| f.path()) {
                            if let Some(ui) = get_ui() {
                                ui.answer(Ask::SaveAs { tab, close_after }, &path.to_string_lossy());
                            }
                        }
                    } else if let Some(ui) = get_ui() {
                        ui.with(|a| a.quitting = false);
                    }
                    keep.take();
                    c.destroy();
                });
                self.asking.set(self.asking.get() + 1);
                #[allow(deprecated)]
                chooser.show();
            }
            Ask::CloseUnsaved { tab } => {
                let (name, why) = {
                    let a = self.app.borrow();
                    match a.index_of(tab) {
                        Some(i) => (a.tabs[i].title(), session::unkept_reason(&a, i)),
                        None => return,
                    }
                };
                self.dialog(
                    &format!("Save changes to {name}?"),
                    why,
                    &[("Cancel", "cancel"), ("Don't save", "dont"), ("Save", "save")],
                    move |answer| {
                        if let Some(ui) = get_ui() {
                            ui.answer(Ask::CloseUnsaved { tab }, answer);
                        }
                    },
                );
            }
            Ask::Lossy { tab, path, encoding, close_after } => {
                let (title, bad, suspect) = {
                    let a = self.app.borrow();
                    match a.index_of(tab) {
                        Some(i) => (a.tabs[i].title(), a.tabs[i].doc.bad_units, a.tabs[i].doc.suspect),
                        None => return,
                    }
                };
                let ask = Ask::Lossy { tab, path, encoding, close_after };
                let done = move |answer: &str| {
                    if let Some(ui) = get_ui() {
                        ui.answer(ask.clone(), answer);
                    }
                };
                if suspect {
                    // Text was put in after part of the file couldn't be read: it may hold the blank bytes that read gave.
                    self.dialog(
                        &format!("Part of {title} couldn't be read while it was edited"),
                        "An edit since may have copied blank bytes from where it couldn't be read (a network drive that \
                         dropped, or a file that shrank), and saving would write them over what the file has. Reload it \
                         from disk to start again from what's there now.",
                        &[("Cancel", "cancel"), ("Save anyway", "damaged")],
                        done,
                    );
                } else if bad > 0 {
                    // A file that wasn't all text in its encoding: what wasn't shows as U+FFFD, and can't be saved back.
                    let what = if bad == 1 { "One place shows".to_string() } else { format!("{bad} places show") };
                    self.dialog(
                        &format!("Parts of {title} weren't {} text", encoding.label()),
                        &format!("{what} \"\u{FFFD}\" where the file had something else, and would be saved that way."),
                        &[("Cancel", "cancel"), ("Save anyway", "damaged")],
                        done,
                    );
                } else {
                    self.dialog(
                        &format!("Some characters in {title} can't be saved as ANSI"),
                        &format!(
                            "In {} they would become \"?\". UTF-8 keeps every character, and nearly every program reads it.",
                            encoding.label()
                        ),
                        &[("Cancel", "cancel"), ("Save as ANSI anyway", "anyway"), ("Save as UTF-8", "utf8")],
                        done,
                    );
                }
            }
            Ask::Owner { tab, path, encoding, close_after } => {
                let Some(title) = self.app.borrow().index_of(tab).map(|i| self.app.borrow().tabs[i].title()) else { return };
                let ask = Ask::Owner { tab, path, encoding, close_after };
                self.dialog(
                    &format!("Saving would change who owns {title}"),
                    "It belongs to another user, or to a group you aren't in. Slate saves by putting a new file in its \
                     place, which would be yours, so people who can open it now may not be able to afterwards.",
                    &[("Cancel", "cancel"), ("Save anyway", "owner")],
                    move |answer: &str| {
                        if let Some(ui) = get_ui() {
                            ui.answer(ask.clone(), answer);
                        }
                    },
                );
            }
            Ask::Access { tab, path, encoding, close_after } => {
                let Some(title) = self.app.borrow().index_of(tab).map(|i| self.app.borrow().tabs[i].title()) else { return };
                let ask = Ask::Access { tab, path, encoding, close_after };
                self.dialog(
                    &format!("Saving would change who can read {title}"),
                    "This file has an access list (ACL) or a group that limits who may read it, and Slate couldn't give \
                     it to the new copy (the file system or a security policy refused). Saved anyway, the file keeps \
                     only its plain permissions, so people it keeps out now might be able to read it. Nothing has been \
                     changed yet.",
                    &[("Cancel", "cancel"), ("Save anyway", "access")],
                    move |answer: &str| {
                        if let Some(ui) = get_ui() {
                            ui.answer(ask.clone(), answer);
                        }
                    },
                );
            }
            Ask::GotoLine => self.goto_dialog(),
            Ask::Quit => self.try_quit(),
            Ask::About => {
                let about = gtk4::AboutDialog::builder()
                    .transient_for(&self.window)
                    .modal(true)
                    .program_name("Slate")
                    .version(crate::version_label())
                    .comments("A fast, simple text editor that opens files of any size.")
                    .website("https://github.com/jamesccupps/Slate")
                    .license_type(gtk4::License::MitX11)
                    .logo_icon_name(APP_ID)
                    .build();
                about.present();
            }
            Ask::MakeDefault => {
                self.dialog(
                    "Open your text files with Slate?",
                    "Slate becomes the app that opens text, Markdown, CSV, JSON, XML, YAML, log and code files when you \
                     double-click them, for your account. Another app can be picked again any time (right-click a \
                     file, Open With).",
                    &[("Cancel", "cancel"), ("Set up", "setup")],
                    |answer| {
                        if let Some(ui) = get_ui() {
                            ui.answer(Ask::MakeDefault, answer);
                        }
                    },
                );
            }
            Ask::StopDefault => {
                self.dialog(
                    "Stop opening files with Slate?",
                    "The kinds of files Slate opens when they're double-clicked go back to the system's own choice (not to \
                     apps you picked before Slate). Slate stays installed; Settings → Open files with Slate… sets it up again.",
                    &[("Cancel", "cancel"), ("Stop", "stop")],
                    |answer| {
                        if let Some(ui) = get_ui() {
                            ui.answer(Ask::StopDefault, answer);
                        }
                    },
                );
            }
            Ask::Print { pages, preview } if pages > crate::print::PAGES_ASK => {
                let q = format!("{} about {} pages?", if preview { "Preview" } else { "Print" }, crate::edit::group(pages));
                self.dialog(&q, "", &[("Cancel", "cancel"), ("OK", "print")], move |answer| {
                    if let (Some(ui), "print") = (get_ui(), answer) {
                        print::run(&ui, None, preview);
                    }
                });
            }
            Ask::Print { preview, .. } => print::run(self, None, preview),
            Ask::PageSetup => print::page_setup(self),
            Ask::Shortcuts => self.show_shortcuts(),
            Ask::ChangeShortcuts => self.change_shortcuts(),
            Ask::Reload { tab, encoding } => {
                let Some(name) = self.app.borrow().index_of(tab).map(|i| self.app.borrow().tabs[i].title()) else { return };
                self.dialog(&format!("Reload {name} and lose your changes?"), "", &[("Cancel", "cancel"), ("Reload", "reload")], move |answer| {
                    if let Some(ui) = get_ui() {
                        ui.answer(Ask::Reload { tab, encoding }, answer);
                    }
                });
            }
            Ask::RevealFile(path) => reveal_file(&path),
            Ask::OpenLink(url) => {
                let _ = gio::AppInfo::launch_default_for_uri(&url, gio::AppLaunchContext::NONE);
            }
            // (shown above)
            Ask::SpellMenu | Ask::F7More => {}
            Ask::Hash { what, hex } => {
                let ask = Ask::Hash { what: what.clone(), hex: hex.clone() };
                self.dialog(&format!("SHA-256 of {what}"), &hex, &[("OK", "ok"), ("Copy", "copy")], move |answer| {
                    if let Some(ui) = get_ui() {
                        ui.answer(ask.clone(), answer);
                    }
                });
            }
            Ask::OpenUri(uri) => {
                #[allow(deprecated)]
                gtk4::show_uri(Some(&self.window), &uri, gdk::CURRENT_TIME);
            }
        }
    }

    /// Settings → Change keyboard shortcuts…: the user's file (`crate::shortcuts`), made the first time listing every
    /// command with its keys (test mode: only in its own data folder).
    fn change_shortcuts(&self) {
        if self.test.is_some() && std::env::var_os("SLATE_DATA_DIR").is_none() {
            return;
        }
        let p = crate::shortcuts::path();
        if !p.exists() {
            crate::settings::make_data_dir();
            if let Err(e) = std::fs::write(&p, crate::shortcuts::template()) {
                self.with(|a| a.flash(format!("Couldn't make {}: {e}", p.display()), true));
                return;
            }
        }
        self.with(|a| a.open_paths(&[p]));
    }

    /// Help → Keyboard shortcuts: in a tab of their own (nothing is asked, also in test mode).
    fn show_shortcuts(&self) {
        self.with(|a| {
            // (the tab that shows them already, if there is one)
            let i = match a.tabs.iter().position(|t| t.title_override.as_deref() == Some("Keyboard shortcuts")) {
                Some(i) => i,
                None => {
                    // (an untouched empty tab gives way to them, as to a file opened)
                    let blank = a.tabs.len() == 1 && a.tabs[0].is_blank();
                    let mine = a.keymap.summary();
                    let text = if mine.is_empty() {
                        SHORTCUTS.to_string()
                    } else {
                        format!("{SHORTCUTS}\n\nYour own keys (Settings → Change keyboard shortcuts…), in place of those above\n{mine}")
                    };
                    let mut i = a.add_text_tab(text.as_bytes(), None, Some(Lang::Plain));
                    a.tabs[i].doc.mark_saved();
                    a.tabs[i].title_override = Some("Keyboard shortcuts".into());
                    // (a list to read, as on Windows: a key typed there by mistake changes nothing, nor is it spell checked)
                    a.tabs[i].read_only = true;
                    if blank {
                        let old = a.tabs.remove(0).id;
                        a.active = 0;
                        a.flash = None;
                        a.find.found = None;
                        i = 0;
                        let new = a.tabs[0].id;
                        a.split_replaced(old, new);
                    }
                    i
                }
            };
            a.activate(i);
            a.dirty_title = true;
            a.dirty_view = true;
        });
    }

    /// What was answered (by the user, or by a test script).
    fn answer(&self, ask: Ask, answer: &str) {
        match ask {
            Ask::StopDefault => {
                if answer != "stop" {
                    return;
                }
                // (A test only says what it would do, like Open files with Slate…)
                let result = if self.test.is_some() { Ok(0) } else { stop_default() };
                if result.is_ok() {
                    self.is_default.set(false);
                }
                self.with(|a| match result {
                    Ok(0) => a.flash("Slate wasn't opening any kind of file by default.", false),
                    Ok(n) => a.flash(
                        format!("{} open with the system's own choice again.", crate::edit::plural(n as u64, "kind of file", "kinds of files")),
                        false,
                    ),
                    Err(e) => a.flash(e, true),
                });
            }
            Ask::MakeDefault => {
                if answer != "setup" {
                    return;
                }
                // (A test only says what it would do: it mustn't change the defaults of whoever runs it.)
                let result = if self.test.is_some() { Ok(0) } else { make_default() };
                if result.is_ok() {
                    self.is_default.set(self.test.is_some() || slate_is_default());
                }
                self.with(|a| match result {
                    Ok(n) => a.flash(
                        format!("Slate now opens {} when they're double-clicked.", crate::edit::plural(n as u64, "kind of file", "kinds of files")),
                        false,
                    ),
                    Err(e) => a.flash(e, true),
                });
            }
            Ask::Open => {
                if !answer.is_empty() {
                    let p = PathBuf::from(answer);
                    self.with(|a| a.open_paths(&[p]));
                }
            }
            Ask::SaveAs { tab, close_after } => {
                if answer.is_empty() {
                    self.with(|a| {
                        a.quitting = false;
                        a.closing.clear();
                    });
                    return;
                }
                let path = PathBuf::from(answer);
                self.with(|a| {
                    if let Some(i) = a.index_of(tab) {
                        let enc = a.tabs[i].doc.encoding;
                        a.start_save(i, path, enc, close_after, false);
                    }
                    // (Close other / saved / all tabs carries on)
                    a.close_next();
                });
            }
            Ask::Hash { hex, .. } => {
                if answer == "copy" {
                    self.with(|a| {
                        a.copy_out = Some(hex);
                        a.flash("SHA-256 copied", false);
                    });
                }
            }
            Ask::Reload { tab, encoding } => {
                if answer == "reload" {
                    self.with(|a| {
                        if let Some(i) = a.index_of(tab) {
                            a.activate(i);
                            a.reload(i, encoding);
                        }
                    });
                }
            }
            Ask::CloseUnsaved { tab } => {
                self.with(|a| {
                    let Some(i) = a.index_of(tab) else { return };
                    a.closing.retain(|&t| t != tab);
                    match answer {
                        "save" => {
                            let asks = a.tabs[i].doc.path.is_none();
                            a.exec_save(i, true);
                            // (Close other / saved / all tabs carries on; after Save as, once it's answered)
                            if !asks {
                                a.close_next();
                            }
                        }
                        "dont" => {
                            a.tabs[i].doc.mark_saved();
                            a.remove_tab(i);
                            a.close_next();
                        }
                        _ => {
                            a.quitting = false;
                            a.closing.clear();
                        }
                    }
                });
                let quitting = self.app.try_borrow().is_ok_and(|a| a.quitting);
                if quitting && answer == "dont" {
                    self.try_quit();
                }
            }
            Ask::Lossy { tab, path, encoding, close_after } => {
                self.with(|a| {
                    let Some(i) = a.index_of(tab) else { return };
                    match answer {
                        // (a damaged file, saved as it reads now: closing carries on)
                        "damaged" | "anyway" if a.tabs[i].doc.bad_units > 0 || a.tabs[i].doc.suspect => {
                            a.start_save(i, path, encoding, close_after, true)
                        }
                        // ANSI with "?" in it: the tab (and the window) stay open, the text still in it
                        "anyway" => {
                            a.quitting = false;
                            a.start_save(i, path, encoding, false, true);
                        }
                        "utf8" => {
                            a.tabs[i].doc.bom = false;
                            a.start_save(i, path, crate::core::text::Encoding::Utf8, close_after, false);
                        }
                        _ => a.quitting = false,
                    }
                });
            }
            Ask::Owner { tab, path, encoding, close_after } => {
                self.with(|a| {
                    let Some(i) = a.index_of(tab) else { return };
                    if answer == "owner" {
                        a.tabs[i].owner_ok = Some(path.clone());
                        a.start_save(i, path, encoding, close_after, false);
                    } else {
                        a.quitting = false;
                    }
                });
            }
            Ask::Access { tab, path, encoding, close_after } => {
                self.with(|a| {
                    let Some(i) = a.index_of(tab) else { return };
                    if answer == "access" {
                        a.tabs[i].access_ok = Some(path.clone());
                        a.start_save(i, path, encoding, close_after, false);
                    } else {
                        a.quitting = false;
                    }
                });
            }
            Ask::GotoLine => {
                let mut parts = answer.trim().split(':');
                let line = parts.next().and_then(|s| s.replace([',', ' ', '.'], "").parse::<u64>().ok());
                let col = parts.next().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(1);
                match line {
                    Some(line) => {
                        self.with(|a| {
                            let i = a.active;
                            a.tabs[i].goto = Some((line.max(1), col.max(1)));
                            a.goto_now(i);
                        });
                    }
                    // (JSON and XML: a path)
                    None if !answer.trim().is_empty() => {
                        let text = answer.trim().to_string();
                        self.with(|a| {
                            if a.tab().lang.has_structure() {
                                a.go_to_path(&text);
                            } else {
                                a.flash("Type a line number", true);
                            }
                        });
                    }
                    None => {}
                }
            }
            _ => {}
        }
    }

    fn dialog(&self, text: &str, detail: &str, buttons: &[(&str, &'static str)], done: impl Fn(&str) + 'static) {
        #[allow(deprecated)]
        let d = gtk4::MessageDialog::builder()
            .transient_for(&self.window)
            .modal(true)
            .message_type(gtk4::MessageType::Question)
            .text(text)
            .secondary_text(detail)
            .build();
        let names: Vec<&'static str> = buttons.iter().map(|b| b.1).collect();
        for (k, (label, _)) in buttons.iter().enumerate() {
            #[allow(deprecated)]
            d.add_button(label, gtk4::ResponseType::Other(k as u16));
        }
        #[allow(deprecated)]
        d.set_default_response(gtk4::ResponseType::Other((buttons.len() - 1) as u16));
        #[allow(deprecated)]
        d.connect_response(move |d, r| {
            let answer = match r {
                gtk4::ResponseType::Other(k) => names.get(k as usize).copied().unwrap_or("cancel"),
                _ => "cancel",
            };
            d.destroy();
            if let Some(ui) = get_ui() {
                ui.asking.set(ui.asking.get().saturating_sub(1));
            }
            done(answer);
        });
        self.asking.set(self.asking.get() + 1);
        d.present();
    }

    fn goto_dialog(&self) {
        #[allow(deprecated)]
        let d = gtk4::MessageDialog::builder()
            .transient_for(&self.window)
            .modal(true)
            .message_type(gtk4::MessageType::Question)
            .text("Go to line")
            .build();
        let entry = gtk4::Entry::builder().placeholder_text("Line (or line:column)").activates_default(true).build();
        #[allow(deprecated)]
        d.message_area().downcast::<gtk4::Box>().map(|b| b.append(&entry)).ok();
        #[allow(deprecated)]
        d.add_button("Cancel", gtk4::ResponseType::Cancel);
        #[allow(deprecated)]
        d.add_button("Go", gtk4::ResponseType::Ok);
        #[allow(deprecated)]
        d.set_default_response(gtk4::ResponseType::Ok);
        #[allow(deprecated)]
        d.connect_response(move |d, r| {
            let text = entry.text().to_string();
            d.destroy();
            if r == gtk4::ResponseType::Ok {
                if let Some(ui) = get_ui() {
                    ui.answer(Ask::GotoLine, &text);
                    ui.area().grab_focus();
                }
            }
        });
        d.present();
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;

    /// The commands' default keys as `crate::shortcuts` lists them are the accelerators the actions get.
    #[test]
    fn the_listed_keys_are_the_keys_slate_has() {
        let all = commands();
        for c in crate::shortcuts::commands() {
            let (_, _, accels) = all.iter().find(|a| a.0 == c.id).unwrap_or_else(|| panic!("no action {}", c.id));
            let listed: Vec<String> = crate::shortcuts::default_keys(c).iter().map(|k| k.gtk()).collect();
            for l in &listed {
                assert!(accels.contains(&l.as_str()), "{} has no {l}", c.id);
            }
            for a in accels.iter() {
                assert!(listed.iter().any(|l| l == a) || *a == "<Control>plus", "{}'s {a} isn't listed", c.id);
            }
        }
    }
}
