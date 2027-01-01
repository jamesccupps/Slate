//! `slate --test script.txt` (or the commands as arguments): drives the real window and renders it into PNG
//! files, so the Linux version can be checked without anyone at the screen (under Xvfb, say). Prompts are never
//! shown (they take answers from `answer:` lines and are listed by `print:asked`), the clipboard is a private one,
//! and settings and the session aren't written unless `persist` (which needs `SLATE_DATA_DIR`).
//!
//! Commands: `size:1000x700`, `theme:dark|light`, `open:<path>`, `type:<text>` (`\n`, `\t` allowed), `key:<combo>`
//! (`ctrl+shift+k`, `enter`, `pagedown`, `f3`), `findkey:<combo>` / `replacekey:<combo>` (in the find or replace
//! box: `up`, `alt+s`), `cmd:<action>` (a menu action's name: `save`, `json-format`...),
//! `find:<text>`, `findtype:<text>` (the open find box's text as typed: `find:` runs Find first, which sets Enter
//! back to Find next), `replace:<text>`, `goto:<line>`, `answer:save,dont,cancel` (or a path for Open and Save as),
//! `lang:<name>`, `set:wrap=true` (also `line_numbers`, `font_size`, `high_contrast`: the desktop's, as if
//! switched; `print:contrast` says what's drawn; `refuse_access`: saves act as if the file's access list couldn't be
//! kept), `gsettings:<key>=<value>` (GNOME's), `wait:<ms>`, `jobs` (wait for
//! background work; `jobs:counts`: the status bar's word count too), `shot:<file.png>`, `print:<what>` (`text`, `sel`, `status`, `title`, `tabs`, `lang`, `asked`,
//! `clipboard`, `find` (the count), `findlabel` (what the find bar says), `matches` (the matches marked), `dirty`, `top`, `session`: the session folder's files, `notice`, `composing`),
//! `imemsg:start|pre|<text>|<cursor>|<clauses>|commit|<text>|end` (an input method), `expect:<what>=<value>`,
//! `t:<label>` (a timing mark), `persist`, `session:save|soon|restore` (`soon`: on another thread, as the timer
//! does), `printpdf:<file>[|selection]` (the tab printed into a PDF file, no dialog), `insert:<file>` /
//! `insertpiped:<text>` / `inserttab:<file>` (what `slate --insert` does: the text read, then handed over),
//! `saveas:<file>`,
//! `scrollto:<0..1>` (the scrollbar dragged there), `quit`. For the benchmarks shared with Windows, `print:` also
//! knows `lines`, `len`, `topline`, `mem` and `startup`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::prelude::*;
use gtk4::{gdk, gio, glib, graphene, pango};

use super::app::Cmd;
use super::{commands, get_ui, session, window};

#[derive(Default)]
pub struct Test {
    pub answers: RefCell<VecDeque<String>>,
    pub asked: RefCell<Vec<String>>,
    pub clipboard: RefCell<String>,
}

fn unescape(s: &str) -> String {
    s.replace("\\n", "\n").replace("\\t", "\t").replace("\\r", "\r")
}

/// A key combo (`ctrl+shift+k`) as GDK's key and modifiers, and as an accelerator (`<Control><Shift>k`).
fn combo(s: &str) -> Option<(gdk::Key, gdk::ModifierType, String)> {
    let mut mods = gdk::ModifierType::empty();
    let mut accel = String::new();
    let mut key = None;
    for part in s.split('+') {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => {
                mods |= gdk::ModifierType::CONTROL_MASK;
                accel.push_str("<Control>");
            }
            "shift" => {
                mods |= gdk::ModifierType::SHIFT_MASK;
                accel.push_str("<Shift>");
            }
            "alt" => {
                mods |= gdk::ModifierType::ALT_MASK;
                accel.push_str("<Alt>");
            }
            k => {
                let name = match k {
                    "enter" | "return" => "Return",
                    "esc" | "escape" => "Escape",
                    "tab" => "Tab",
                    "backspace" => "BackSpace",
                    "delete" | "del" => "Delete",
                    "insert" | "ins" => "Insert",
                    "left" => "Left",
                    "right" => "Right",
                    "up" => "Up",
                    "down" => "Down",
                    "home" => "Home",
                    "end" => "End",
                    "pageup" => "Page_Up",
                    "pagedown" => "Page_Down",
                    "space" => "space",
                    "slash" | "/" => "slash",
                    "plus" => "plus",
                    "minus" => "minus",
                    "numplus" => "KP_Add",
                    "numminus" => "KP_Subtract",
                    f if f.starts_with('f') && f.len() > 1 && f[1..].parse::<u8>().is_ok() => {
                        key = gdk::Key::from_name(f.to_ascii_uppercase());
                        accel.push_str(&f.to_ascii_uppercase());
                        continue;
                    }
                    other => other,
                };
                key = gdk::Key::from_name(name);
                accel.push_str(name);
            }
        }
    }
    key.map(|k| (k, mods, accel))
}

pub fn run(args: &[String]) -> i32 {
    let lines: Vec<String> = if args.len() == 1 && std::path::Path::new(&args[0]).is_file() {
        std::fs::read_to_string(&args[0]).unwrap_or_default().lines().map(String::from).collect()
    } else {
        args.to_vec()
    };
    let persist = lines.iter().any(|l| l.trim() == "persist") && std::env::var_os("SLATE_DATA_DIR").is_some();
    crate::settings::NO_PERSIST.store(!persist, std::sync::atomic::Ordering::Relaxed);
    let id = format!("{}.Test{}", super::APP_ID, std::process::id());
    let application = gtk4::Application::builder().application_id(id).flags(gio::ApplicationFlags::NON_UNIQUE).build();
    let failures = Rc::new(std::cell::Cell::new(0));
    let f2 = failures.clone();
    application.connect_activate(move |a| {
        let test = Rc::new(Test::default());
        let ui = window(a, Some(test.clone()));
        ui.window.present();
        let lines = lines.clone();
        let failures = f2.clone();
        let a = a.clone();
        glib::spawn_future_local(async move {
            let n = script(lines, test).await;
            failures.set(n);
            if let Some(ui) = get_ui() {
                ui.closing_now();
            }
            a.quit();
        });
    });
    application.run_with_args::<&str>(&[]);
    failures.get()
}

fn log(out: &mut Vec<String>, s: String) {
    println!("{s}");
    out.push(s);
}

async fn settle(ms: u64) {
    glib::timeout_future(Duration::from_millis(ms)).await;
}

async fn jobs(counts: bool) {
    let start = Instant::now();
    loop {
        settle(15).await;
        let Some(ui) = get_ui() else { return };
        let busy = ui.app.try_borrow().map(|a| a.busy() || (counts && a.counting())).unwrap_or(true);
        if !busy || start.elapsed() > Duration::from_secs(120) {
            ui.refresh();
            return;
        }
    }
}

/// Runs the script; returns how many expectations failed.
async fn script(lines: Vec<String>, test: Rc<Test>) -> i32 {
    let mut out = Vec::new();
    let mut failures = 0;
    let started = Instant::now();
    let mut mark = started;
    settle(80).await;
    for line in lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let Some(ui) = get_ui() else { break };
        let (op, arg) = line.split_once(':').unwrap_or((line, ""));
        match op {
            "size" => {
                if let Some((w, h)) = arg.split_once('x') {
                    ui.window.set_default_size(w.parse().unwrap_or(1000), h.parse().unwrap_or(700));
                    settle(120).await;
                }
            }
            "theme" => ui.command(Cmd::Theme(if arg == "dark" { crate::settings::ThemeMode::Dark } else { crate::settings::ThemeMode::Light })),
            "open" => {
                let p = PathBuf::from(arg);
                ui.with(|a| a.open_paths(&[p]));
                settle(10).await;
            }
            // what another start hands over with `--read-only`, `--wait`, `-`: the hint, then the files (`|` between)
            "request" => {
                let mut parts = arg.split('|');
                let hint = parts.next().unwrap_or_default().to_string();
                let paths: Vec<PathBuf> = parts.map(PathBuf::from).collect();
                ui.with(|a| a.open_hinted(&paths, &hint));
                settle(10).await;
            }
            // `insert:<file>` / `insertpiped:<text>` (`\n`…): what `slate --insert <file>` / `… | slate --insert -`
            // does, from reading the text (`cli::read_insert`, `insert_text`) to handing it over (`insert=<token>`);
            // `inserttab:<file>` as when no Slate runs (`insert-tab=<token>`: a new tab)
            "insert" | "insertpiped" | "inserttab" => {
                let read = if op == "insertpiped" {
                    let piped = crate::cli::insert_text(unescape(arg).into_bytes(), true);
                    piped.map_err(|why| format!("can't insert the text piped in: {why}"))
                } else {
                    crate::cli::read_insert(Some(&std::path::absolute(arg).unwrap_or_else(|_| PathBuf::from(arg))))
                };
                let token = super::handed_token();
                match read.map(|t| super::insert_to_file(&t, &token)) {
                    Err(e) => log(&mut out, format!("insert: {e}")),
                    Ok(None) => {
                        log(&mut out, "insert: no file to hand it over in".into());
                        failures += 1;
                    }
                    Ok(Some(f)) => {
                        let key = if op == "inserttab" { "insert-tab" } else { "insert" };
                        ui.with(|a| a.open_hinted(std::slice::from_ref(&f), &format!("slate:{key}={token};")));
                        log(&mut out, "insert: taken".into());
                        // (the running Slate reads and deletes it)
                        if f.exists() {
                            log(&mut out, "insert: its file is still there".into());
                            failures += 1;
                        }
                        settle(10).await;
                    }
                }
            }
            "type" => {
                for c in unescape(arg).chars() {
                    let mut b = [0u8; 4];
                    let s = c.encode_utf8(&mut b).to_string();
                    if c == '\n' {
                        let _ = ui.key_for_test(gdk::Key::Return, gdk::ModifierType::empty());
                    } else if c == '\t' {
                        let _ = ui.key_for_test(gdk::Key::Tab, gdk::ModifierType::empty());
                    } else {
                        ui.with(|a| a.insert_text(&s));
                    }
                }
            }
            "key" => match combo(arg) {
                Some((k, m, accel)) => {
                    // (as GTK does: the window's accelerators, as set now, before the text has the key)
                    match super::action_for_accel(&ui, &accel) {
                        Some(name) => gio::prelude::ActionGroupExt::activate_action(&ui.win_actions, &name, None),
                        None => {
                            if !ui.key_for_test(k, m) {
                                log(&mut out, format!("key {arg}: nothing does that"));
                            }
                        }
                    }
                }
                None => {
                    log(&mut out, format!("unknown key {arg}"));
                    failures += 1;
                }
            },
            // a key in the find or the replace box (history, Alt+S...)
            // the mouse's left button in the text (`x,y` from the text area's corner, the gutter in it): pressed, moved
            // there with it held, let go (`up:ctrl` with Ctrl held); `down:<x>,<y>,2` is a double-click's second press
            // (GTK's count: 3 a triple's third)
            "down" | "move" => {
                let parts: Vec<&str> = arg.split(',').map(str::trim).collect();
                let num = |i: usize| parts.get(i).and_then(|s| s.parse().ok()).unwrap_or(0.0);
                let (x, y) = (num(0), num(1));
                let has = |s: &str| parts.iter().skip(2).any(|p| *p == s);
                let n = parts.iter().skip(2).find_map(|p| p.parse::<i32>().ok()).unwrap_or(1).max(1);
                if op == "down" {
                    ui.press_for_test(n, x, y, has("alt"), has("ctrl"));
                } else {
                    ui.drag_for_test(x, y);
                }
            }
            "up" => ui.release_for_test(arg == "ctrl"),
            // View → Split: a click in text area 0 or 1 (`paneclick:<pane>,<x>,<y>`, from that area's corner), or the
            // wheel over it (`panewheel:<pane>,<rows>[,ctrl]`: with Ctrl, it zooms), as their events do it
            "paneclick" | "panewheel" => {
                let ctrl = arg.ends_with(",ctrl");
                let n: Vec<f64> = arg.trim_end_matches(",ctrl").split(',').map(|s| s.trim().parse().unwrap_or(0.0)).collect();
                let pane = n.first().copied().unwrap_or(0.0) as usize;
                if op == "paneclick" {
                    ui.pane_click_for_test(pane, n.get(1).copied().unwrap_or(0.0), n.get(2).copied().unwrap_or(0.0));
                } else {
                    ui.pane_wheel_for_test(pane, n.get(1).copied().unwrap_or(0.0), ctrl);
                }
            }
            // the spelling part of the text's menu at a point (`down:`'s), and an item chosen in it by its label:
            // `rmenu:<x>,<y>[|<label>]`
            "rmenu" => {
                let (at, pick) = arg.split_once('|').map_or((arg, None), |(p, l)| (p, Some(l)));
                let (x, y) = at.split_once(',').unwrap_or(("0", "0"));
                let gw = ui.app.try_borrow().map(|a| ui.gutter_width(&a)).unwrap_or(0.0);
                let items = ui.spell_items(x.trim().parse::<f64>().unwrap_or(0.0) - gw - super::PAD, y.trim().parse().unwrap_or(0.0));
                log(&mut out, format!("spellmenu: {}", items.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join(" | ")));
                if let Some((_, action)) = pick.and_then(|p| items.iter().find(|(l, _)| l == p)) {
                    match commands().into_iter().find(|(n, _, _)| n == action) {
                        Some((_, cmd, _)) => ui.command(cmd),
                        None => log(&mut out, format!("rmenu: {action} does nothing")),
                    }
                }
            }
            // an input method: `start`, `commit|<text>` and `end` are its signals, sent to the window's input method
            // context; `pre|<text>|<cursor>|<clauses>` (`edit::Composing::parse`) what it composes, as GTK gives it:
            // an underline, and a background on the clause being converted
            "imemsg" => {
                let mut p = arg.splitn(2, '|');
                match p.next().unwrap_or_default() {
                    "start" => ui.im.emit_by_name::<()>("preedit-start", &[]),
                    "commit" => ui.im.emit_by_name::<()>("commit", &[&p.next().unwrap_or_default()]),
                    "pre" => {
                        let c = crate::edit::Composing::parse(p.next().unwrap_or_default());
                        let attrs = pango::AttrList::new();
                        for &(s, e, target) in &c.clauses {
                            let mut u = pango::AttrInt::new_underline(pango::Underline::Single);
                            u.set_start_index(s as u32);
                            u.set_end_index(e as u32);
                            attrs.insert(u);
                            if target {
                                let mut b = pango::AttrColor::new_background(0x8000, 0x8000, 0x8000);
                                b.set_start_index(s as u32);
                                b.set_end_index(e as u32);
                                attrs.insert(b);
                            }
                        }
                        let cursor = c.text[..c.cursor].chars().count() as i32;
                        ui.preedit(super::view::composing_of(&c.text, &attrs, cursor));
                    }
                    _ => ui.im.emit_by_name::<()>("preedit-end", &[]),
                }
            }
            "findkey" | "replacekey" => match combo(arg) {
                Some((k, m, accel)) => {
                    // (as GTK does: the window's accelerators first, the keyboard in that box)
                    match super::action_for_accel(&ui, &accel) {
                        Some(name) => {
                            let entry = if op == "findkey" { ui.find_entry_for_test() } else { ui.replace_entry_for_test() };
                            entry.grab_focus();
                            ui.key_in_window.set(true);
                            gio::prelude::ActionGroupExt::activate_action(&ui.win_actions, &name, None);
                        }
                        None => {
                            if !ui.entry_key_for_test(op == "findkey", k, m) {
                                log(&mut out, format!("{op} {arg}: nothing does that"));
                            }
                        }
                    }
                }
                None => {
                    log(&mut out, format!("unknown key {arg}"));
                    failures += 1;
                }
            },
            // an action that takes a value (a menu's item of a list: `act:save-encoding=ansi`, `act:font-size=14`)
            "act" => {
                let (name, v) = arg.split_once('=').unwrap_or((arg, ""));
                match ui.win_actions.lookup_action(name) {
                    Some(a) => {
                        let v = if a.parameter_type().is_some_and(|t| t == *glib::VariantTy::INT32) {
                            v.parse::<i32>().unwrap_or(0).to_variant()
                        } else if a.parameter_type().is_some_and(|t| t == *glib::VariantTy::INT64) {
                            // (a tab's id, by its title: `act:show-beside=notes.txt`)
                            let id = ui.app.borrow().tabs.iter().find(|t| t.title() == v).map_or(0, |t| t.id);
                            (id as i64).to_variant()
                        } else {
                            v.to_variant()
                        };
                        a.activate(Some(&v));
                    }
                    None => {
                        log(&mut out, format!("unknown action {name}"));
                        failures += 1;
                    }
                }
            }
            // a tab dragged: pressed at `x` in the tab strip (`,lower`: the lower view's tab bar), then the pointer to
            // (`tx`, `ty`) in that widget, then let go: `tabdrag:<x>,<tx>,<ty>[,lower]`; with `,hold` at the end it's
            // still held (`print:tabdrop`), then `tabrelease` lets it go, `tabrelease:esc` gives it up
            "tabdrag" => {
                let n: Vec<&str> = arg.split(',').map(str::trim).collect();
                let num = |i: usize| n.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
                let lower = n.get(3) == Some(&"lower");
                let hold = n.last() == Some(&"hold");
                if lower {
                    ui.tabs_pressed(1, 1, num(0), true);
                } else {
                    ui.tabs_pressed(1, 1, num(0), false);
                }
                ui.tab_drag_begin(num(0), lower);
                // (along the way, as a hand would: the tab passes its neighbors one by one)
                let steps = 8;
                for k in 1..=steps {
                    let f = k as f64 / steps as f64;
                    ui.tab_drag_update(num(0) + (num(1) - num(0)) * f, num(2) * f, lower);
                }
                if !hold {
                    ui.tab_drag_end(true);
                }
                settle(30).await;
            }
            "tabrelease" => {
                ui.tab_drag_end(arg != "esc");
                settle(30).await;
            }
            // a click on the tab strip at x (`tabclick:<x>[,<button>[,<clicks>[,lower]]]`: button 3 for its menu, 2
            // clicks for a double-click, `lower` for the lower view's tab bar); a status bar item is
            // `statusclick:indent|lang|eol|encoding|readonly|ovr`
            "tabclick" => {
                let n: Vec<&str> = arg.split(',').map(str::trim).collect();
                let num = |i: usize| n.get(i).and_then(|v| v.parse().ok()).unwrap_or(1);
                let lower = n.get(3) == Some(&"lower");
                // (`list`: the list of all tabs' button, at the strip's end)
                let end = ui.strip.borrow().first().map_or(0.0, |s| s.x0 + s.width);
                let x = if n[0] == "list" { end - 14.0 } else { n[0].parse().unwrap_or(0.0) };
                ui.tabs_pressed(num(1), num(2) as i32, x, lower);
            }
            // GNOME's interface setting changed (under GSETTINGS_BACKEND=memory: the test's own): `gsettings:<key>=<value>`
            "gsettings" => {
                let (k, v) = arg.split_once('=').unwrap_or((arg, ""));
                // (GNOME's interface settings; its accessibility ones for high-contrast)
                let schema = if k == "high-contrast" { "org.gnome.desktop.a11y.interface" } else { "org.gnome.desktop.interface" };
                let ok = gio::SettingsSchemaSource::default().and_then(|s| s.lookup(schema, true)).is_some_and(|s| s.has_key(k))
                    && if k == "high-contrast" {
                        gio::Settings::new(schema).set_boolean(k, v == "true").is_ok()
                    } else {
                        gio::Settings::new(schema).set_string(k, v).is_ok()
                    };
                log(&mut out, format!("gsettings {k}: {}", if ok { "set" } else { "no such setting" }));
                settle(50).await;
            }
            // JSON and XML: a click on the path bar's segment `i`, on the panel's row `k` (`rowclick:<k>[,chevron|double]`)
            "pathclick" => {
                let i: usize = arg.trim().parse().unwrap_or(0);
                ui.with(|a| a.jump_path(i));
            }
            "rowclick" => {
                let (k, how) = arg.split_once(',').unwrap_or((arg, ""));
                let k: usize = k.trim().parse().unwrap_or(0);
                ui.with(|a| a.struct_click(k, how == "chevron", how == "double"));
            }
            "statusclick" => {
                use super::chrome::StatusItem;
                let k = match arg.trim() {
                    "indent" => StatusItem::Indent,
                    "lang" => StatusItem::Lang,
                    "eol" => StatusItem::Eol,
                    "encoding" => StatusItem::Encoding,
                    "readonly" => StatusItem::ReadOnly,
                    "ovr" => StatusItem::Overtype,
                    _ => StatusItem::Size,
                };
                let at = ui.status_items.borrow().iter().find(|(i, _, _)| *i == k).map(|&(_, x, w)| x + w / 2.0);
                match at {
                    Some(x) => ui.status_pressed(x),
                    None => log(&mut out, format!("statusclick: no item {k:?}")),
                }
            }
            "cmd" => match commands().into_iter().find(|(n, _, _)| *n == arg) {
                Some((_, cmd, _)) => ui.command(cmd),
                None => {
                    log(&mut out, format!("unknown command {arg}"));
                    failures += 1;
                }
            },
            "find" => {
                ui.command(Cmd::Find);
                ui.find_entry_for_test().set_text(&unescape(arg));
            }
            // the find box's text as typed, without Find (which sets Enter back to Find next): the bar open already
            "findtype" => ui.find_entry_for_test().set_text(&unescape(arg)),
            "replace" => {
                ui.command(Cmd::Replace);
                ui.replace_entry_for_test().set_text(&unescape(arg));
            }
            "goto" => {
                test.answers.borrow_mut().push_front(arg.to_string());
                ui.command(Cmd::GotoLine);
            }
            // saveas:<file>: Save as, answered with that file
            "saveas" => {
                let path = std::path::absolute(arg).unwrap_or_else(|_| PathBuf::from(arg));
                test.answers.borrow_mut().push_front(path.to_string_lossy().into_owned());
                ui.command(Cmd::SaveAs);
            }
            // scrollto:<0..1>: the scrollbar moved to that fraction, as a drag would
            "scrollto" => {
                let f: f64 = arg.parse().unwrap_or(0.5);
                let adj = if ui.keyboard_pane() == 1 { ui.vbar2.adjustment() } else { ui.vbar.adjustment() };
                adj.set_value((adj.upper() - adj.page_size()).max(0.0) * f.clamp(0.0, 1.0));
            }
            "answer" => {
                let mut a = test.answers.borrow_mut();
                for x in arg.split(',') {
                    a.push_back(x.trim().to_string());
                }
            }
            "lang" => match crate::highlight::Lang::ALL.iter().find(|l| l.label().eq_ignore_ascii_case(arg)) {
                Some(&l) => ui.command(Cmd::SetLang(l)),
                None => {
                    log(&mut out, format!("unknown language {arg}"));
                    failures += 1;
                }
            },
            "set" => {
                let (k, v) = arg.split_once('=').unwrap_or((arg, ""));
                ui.with(|a| {
                    match k {
                        "wrap" => {
                            a.settings.wrap = v == "true";
                            a.style.wrap = a.settings.wrap;
                        }
                        "line_numbers" => {
                            a.settings.line_numbers = v == "true";
                            a.style.line_numbers = a.settings.line_numbers;
                        }
                        "font_size" => {
                            a.settings.font_size = v.parse().unwrap_or(11.0);
                            a.restyle = true;
                        }
                        // (the desktop's high contrast, as if it were switched on or off)
                        "high_contrast" => {
                            a.system_hc = v == "true";
                            a.apply_theme();
                        }
                        // (saves act as if the file's access list couldn't be kept: `SaveError::Access`)
                        "refuse_access" => crate::core::io::TEST_REFUSE_ACCESS
                            .store(v == "true", std::sync::atomic::Ordering::Relaxed),
                        "print_colors" => a.settings.print_colors = v == "true",
                        "print_line_numbers" => a.settings.print_line_numbers = v == "true",
                        "print_header" => a.settings.print_header = v == "true",
                        "print_margins" => {
                            if let [l, t, r, b] = v.split(',').filter_map(|x| x.trim().parse().ok()).collect::<Vec<u32>>()[..] {
                                a.settings.print_margins = [l, t, r, b];
                            }
                        }
                        _ => {}
                    }
                    a.dirty_view = true;
                });
                settle(20).await;
            }
            "wait" => settle(arg.parse().unwrap_or(100)).await,
            // another program writes a file (`outside:<path>|<text>`, `\n` a line break), unseen until the next look
            "outside" => {
                let (p, t) = arg.split_once('|').unwrap_or((arg, ""));
                if let Err(e) = std::fs::write(p, t.replace("\\n", "\n")) {
                    log(&mut out, format!("outside {p}: {e}"));
                }
            }
            "jobs" => jobs(arg == "counts").await,
            // `make:<file>|json|<MB>` (or `log`): a big file of made-up text (CI's speed check, tests/speed-linux.txt)
            "make" => {
                let mut p = arg.split('|');
                let (file, kind) = (p.next().unwrap_or(""), p.next().unwrap_or("log"));
                let mb = p.next().and_then(|m| m.trim().parse().ok()).unwrap_or(1);
                if let Err(e) = std::fs::write(file, crate::test_file(kind, mb)) {
                    log(&mut out, format!("FAIL make {file}: {e}"));
                    failures += 1;
                }
            }
            // `paints:<n>[|refresh|text|status|tabs]`: n times what a key costs the window (`Ui::refresh`) and drawing
            // it, nothing saved; or only that part of it
            "paints" => {
                settle(30).await;
                let (n, part) = arg.split_once('|').unwrap_or((arg, ""));
                for _ in 0..n.parse::<usize>().unwrap_or(1) {
                    if let Err(e) = frame(part) {
                        log(&mut out, format!("paints: {e}"));
                        failures += 1;
                        break;
                    }
                }
            }
            "shot" => {
                // (a window that's being resized or mapped draws nothing for a moment: tried again then)
                let mut r = Err(String::new());
                for _ in 0..20 {
                    settle(30).await;
                    r = shot(arg);
                    if r.is_ok() {
                        break;
                    }
                }
                if let Err(e) = r {
                    log(&mut out, format!("shot {arg}: {e}"));
                    failures += 1;
                }
            }
            "print" => {
                let v = value(arg, &test);
                log(&mut out, format!("{arg}: {v}"));
            }
            "expect" => {
                let (k, want) = arg.split_once('=').unwrap_or((arg, ""));
                let got = value(k, &test);
                if got == unescape(want) {
                    log(&mut out, format!("ok {k}"));
                } else {
                    log(&mut out, format!("FAIL {k}: expected {:?}, got {:?}", unescape(want), got));
                    failures += 1;
                }
            }
            "t" => {
                let now = Instant::now();
                // (`t:<label>|<ms>`: a step that takes longer fails: CI's speed check, tests/speed-linux.txt)
                let (label, budget) = crate::budget_of(arg);
                let took = (now - mark).as_secs_f64() * 1000.0;
                log(&mut out, format!("[{:8.1} ms | +{took:8.1} ms] {label}", (now - started).as_secs_f64() * 1000.0));
                if let Some(b) = budget.filter(|&b| took > b) {
                    log(&mut out, format!("FAIL {label}: {took:.0} ms, more than its {b:.0}"));
                    failures += 1;
                }
                mark = now;
            }
            "persist" => {}
            "printpdf" => {
                // printpdf:<file>[|selection]: the tab printed into a PDF file (no dialog)
                let (file, selection) = match arg.split_once('|') {
                    Some((f, s)) => (f, s == "selection"),
                    None => (arg, false),
                };
                let path = std::path::absolute(file).unwrap_or_else(|_| std::path::PathBuf::from(file));
                super::print::run(&ui, Some((path, selection)), false);
            }
            "session" => {
                if std::env::var_os("SLATE_DATA_DIR").is_none() {
                    log(&mut out, format!("session:{arg} needs SLATE_DATA_DIR"));
                    failures += 1;
                } else if arg == "save" {
                    let ok = ui.app.try_borrow_mut().map(|mut a| session::save(&mut a)).unwrap_or(false);
                    if !ok {
                        log(&mut out, "session: not all written".into());
                    }
                } else if arg == "soon" {
                    // (as the timer does: on another thread)
                    ui.with(|a| {
                        let notify = a.notify.clone();
                        session::start(a, notify);
                    });
                } else if arg == "restore" {
                    ui.with(|a| {
                        a.tabs.clear();
                        // (a new start: no split until the session's comes back)
                        (a.split, a.split_place) = (None, None);
                        a.split_asides.clear();
                        (a.panes_kept, a.split_blank) = (None, None);
                        session::restore(a, false);
                        if a.tabs.is_empty() {
                            a.new_untitled();
                        }
                    });
                }
            }
            "quit" => {
                ui.try_quit();
                settle(50).await;
            }
            other => {
                log(&mut out, format!("unknown command {other}"));
                failures += 1;
            }
        }
        // (let the window draw and lay out between commands)
        settle(5).await;
    }
    if let Some(p) = std::env::var_os("SLATE_TEST_LOG") {
        if let Ok(mut f) = std::fs::File::create(p) {
            for l in &out {
                let _ = writeln!(f, "{l}");
            }
        }
    }
    failures
}

fn value(what: &str, test: &Test) -> String {
    let Some(ui) = get_ui() else { return String::new() };
    let Ok(a) = ui.app.try_borrow() else { return "(busy)".into() };
    let tab = a.tab();
    match what {
        "text" => String::from_utf8_lossy(&tab.doc.read(0, tab.doc.len().min(1 << 20))).into_owned(),
        "sel" => format!("{}..{}", tab.view.sel.anchor, tab.view.sel.caret),
        // the words spelled wrong on screen, and the checker's language
        "wrong" => {
            drop(a);
            let g = ui.geom();
            let focused = ui.area().has_focus();
            let wrong = ui.guarded(|a| a.misspelled(&g, focused)).unwrap_or_default();
            let Ok(a) = ui.app.try_borrow() else { return "(busy)".into() };
            let tab = a.tab();
            wrong.iter().map(|&(s, e)| String::from_utf8_lossy(&tab.doc.read(s, e)).into_owned()).collect::<Vec<_>>().join(" ")
        }
        "speller" => match &a.speller {
            super::app::Spelling::Ready(s) => s.lang.clone(),
            super::app::Spelling::Unavailable => "none".into(),
            _ => "not yet".into(),
        },
        // what an input method is composing: `<text>|<cursor, bytes>|<clauses: start-end, * converting>`, or `none`
        "composing" => match &tab.view.composing {
            Some(c) => {
                let cl: Vec<String> = c.clauses.iter().map(|&(s, e, t)| format!("{s}-{e}{}", if t { "*" } else { "" })).collect();
                format!("{}|{}|{}", c.text, c.cursor, cl.join(","))
            }
            None => "none".into(),
        },
        "status" => super::chrome::status_texts(&a).0,
        "statusbar" => {
            let (l, r, _) = super::chrome::status_texts(&a);
            format!("{l} | {}", r.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join(" | "))
        }
        "title" => ui.window.title().map(|t| t.to_string()).unwrap_or_default(),
        // (whether the caret's timer runs: it stops once the caret has been still a while)
        "blink" => {
            let timer = ui.blink_timer.take();
            let on = timer.is_some();
            ui.blink_timer.set(timer);
            if on { "blinking" } else { "still" }.into()
        }
        "tabs" => a.tabs.len().to_string(),
        "tabnames" => a.tabs.iter().map(|t| t.title()).collect::<Vec<_>>().join(", "),
        "lang" => tab.lang.label().to_string(),
        "asked" => test.asked.borrow().join("; "),
        "clipboard" => test.clipboard.borrow().clone(),
        "find" => format!("{:?}", a.find.found.as_ref().map(|f| f.1.count)),
        // View → Split: which way, the bar's place, which view has the keyboard, and what each view shows (title,
        // selection, top), or none
        "split" => match a.split {
            None => "none".into(),
            Some(s) => {
                let other = a.tabs.iter().find(|t| t.id == s.other);
                let twin = s.other == tab.id;
                let ov = other.and_then(|t| if twin { t.view2.as_ref() } else { Some(&t.view) });
                let place = |v: Option<&super::view::View>| {
                    v.map_or("?".into(), |v| format!("{}..{} top {}", v.sel.anchor, v.sel.caret, v.top))
                };
                format!(
                    "{} {:.2}, keyboard in the {}: {} {} | other: {}{} {}",
                    if s.dir == crate::split::Dir::Right { "right" } else { "down" },
                    s.share,
                    if s.second { "second" } else { "first" },
                    tab.title(),
                    place(Some(&tab.view)),
                    other.map_or("?".into(), |t| t.title()),
                    if twin { " (same tab)" } else { "" },
                    place(ov),
                )
            }
        },
        // splits put aside (each: the keyboard view's tab, then the other's; `same` when one tab is in both), or none
        "asides" => {
            let title = |id: u64| a.tabs.iter().find(|t| t.id == id).map_or("?".into(), |t| t.title());
            let each = a.split_asides.iter().map(|x| match x.twin() {
                Some(t) => format!("{} (same)", title(t)),
                None => format!("{} + {}", title(x.shown), title(x.split.other)),
            });
            let v: Vec<String> = each.collect();
            if v.is_empty() { "none".into() } else { v.join("; ") }
        }
        // the text areas as laid out (x,y wxh in the window), and which has the keyboard (`*`) and GTK's focus (`f`)
        "splitrects" => {
            drop(a);
            ui.split_rects_for_test()
        }
        // multiple cursors: every selection in the text's order, the main one starred (`a..b`, a caret `a`)
        "carets" => tab
            .view
            .carets
            .ordered(tab.view.sel)
            .iter()
            .map(|(s, from)| {
                let at = if s.is_empty() { s.caret.to_string() } else { format!("{}..{}", s.anchor, s.caret) };
                if from.is_none() { format!("*{at}") } else { at }
            })
            .collect::<Vec<_>>()
            .join(" "),
        // keys-<action>: the keys an action has now (`set_accels`)
        w if w.starts_with("keys-") => {
            ui.gtk_app.accels_for_action(&format!("win.{}", &w[5..])).iter().map(|s| s.to_string()).collect::<Vec<_>>().join(", ")
        }
        "findlabel" => ui.find_count.text().to_string(),
        // the find bar's tooltips that name a command's keys (the user's: `Keymap::tip`)
        "tips" => ui.key_tips.iter().map(|(b, ..)| b.tooltip_text().map(|t| t.to_string()).unwrap_or_default()).collect::<Vec<_>>().join(" | "),
        // whether the gutter shows line numbers (not in a tab of results)
        "gutter" => (if ui.gutter_width(&a) > 0.0 { "numbers" } else { "none" }).into(),
        "matches" => format!("{:?}", a.visible_matches(0, tab.doc.len())),
        "dirty" => tab.doc.is_dirty().to_string(),
        "lines" => tab.doc.line_count().map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
        "len" => tab.doc.len().to_string(),
        "topline" => tab.doc.line_of(tab.view.top).map(|l| (l + 1).to_string()).unwrap_or_default(),
        // (as Windows prints it, for the same benchmarks: resident anonymous memory as "private", what's resident
        // and its peak)
        "mem" => {
            let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
            let mb = |key: &str| {
                status
                    .lines()
                    .find_map(|l| l.strip_prefix(key))
                    .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                    .unwrap_or(0)
                    >> 10
            };
            format!("private {} MB, working set {} MB, peak {} MB", mb("RssAnon:"), mb("VmRSS:"), mb("VmHWM:"))
        }
        // (milliseconds since the process started: the start's steps, then this command)
        "startup" => {
            super::mark("now");
            super::marks().iter().map(|(w, ms)| format!("{w} {ms:.1}")).collect::<Vec<_>>().join(" | ")
        }
        "top" => format!("{}+{}", tab.view.top, tab.view.top_row),
        // the scrollbar's thumb: its share of the bar, as the adjustment has it (`edit::thumb_share`)
        "thumb" => {
            let adj = if ui.keyboard_pane() == 1 { ui.vbar2.adjustment() } else { ui.vbar.adjustment() };
            format!("{:.4}", (adj.page_size() / adj.upper().max(1.0)).min(1.0))
        }
        "wrap" => a.settings.wrap.to_string(),
        "zoom" => format!("{:.0}%", a.look(false).zoom * 100.0),
        // each view's word wrap and zoom (the one with the keyboard first; View → Split's other after `|`), and the
        // styles drawn with
        "look" => {
            let l = |l: crate::split::Look, s: Option<&super::view::Style>| {
                let drawn = s.map_or("none".to_string(), |s| format!("{}{:.0}%", if s.wrap { "wrap " } else { "" }, s.look.zoom * 100.0));
                format!("{}{:.0}% (drawn {drawn})", if l.wrap { "wrap " } else { "" }, l.zoom * 100.0)
            };
            let mut out = l(a.look(false), Some(&a.style));
            if a.split.is_some() {
                out += &format!(" | {}", l(a.look(true), a.style2.as_ref()));
            }
            out
        }
        "theme" => if a.theme.dark { "dark" } else { "light" }.to_string(),
        "contrast" => if a.theme.hc { "high" } else { "normal" }.to_string(),
        // the files in the session folder
        "session" => {
            let mut v: Vec<String> = std::fs::read_dir(crate::settings::data_dir().join("session"))
                .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default();
            v.sort();
            v.join(" ")
        }
        "notice" => tab.notice.clone().unwrap_or_default(),
        "encoding" => tab.doc.encoding.label(),
        // the path bar's path, and the panel's rows (+ open, * selected; "(old)" while they're from before an edit)
        "path" => match &tab.structure.path {
            Some(p) => tab.structure.path_text(p),
            None => "none".into(),
        },
        "rows" => {
            let s = &tab.structure;
            let rows: Vec<String> = s
                .rows
                .iter()
                .map(|r| format!("{}{}{}", r.label, if r.expanded { "+" } else { "" }, if s.selected == Some(r.key) { "*" } else { "" }))
                .collect();
            format!("{}{}", if s.rows_current(&tab.doc) { "" } else { "(old) " }, rows.join(" "))
        }
        "shown" => format!(
            "path bar {}, panel {}, find bar {}",
            ui.path_bar.is_visible(),
            ui.panel.is_visible(),
            ui.find_box.is_visible()
        ),
        "menubar" => ui.menu_row.is_visible().to_string(),
        // Settings → Interface text size: the tab strip's and the status bar's heights
        "uisize" => format!("tabs {}, status {}", ui.tabs.content_height(), ui.status.content_height()),
        // (the lower view's tab bar's height, with a tab bar for each view)
        "uisize2" => ui.tabs2.content_height().to_string(),
        // the window's rows from the top, of those that move (Settings → Find bar → At the bottom)
        "bars" => {
            let mut names = Vec::new();
            let mut w = ui.find_box.parent().and_then(|p| p.first_child());
            while let Some(c) = w {
                if c == ui.find_box.clone().upcast::<gtk4::Widget>() {
                    names.push("find");
                } else if c == ui.notice.clone().upcast::<gtk4::Widget>() {
                    names.push("notice");
                } else if c == ui.path_bar.clone().upcast::<gtk4::Widget>() {
                    names.push("path");
                } else if c == ui.status.clone().upcast::<gtk4::Widget>() {
                    names.push("status");
                }
                w = c.next_sibling();
            }
            names.join(", ")
        }
        "indent" => format!("{:?}{}", tab.indent, if tab.indent_picked { " (picked)" } else { "" }),
        "font" => format!("{} {}", a.settings.font, a.settings.font_size),
        "settings" => format!(
            "restore_session {} json_indent {} tab_size {} use_spaces {} recent {}",
            a.settings.restore_session,
            a.settings.json_indent,
            a.settings.tab_size,
            a.settings.use_spaces,
            a.settings.recent.len()
        ),
        // (the tab strip as drawn: tabs shown and whether the arrows and the list are there)
        "strip" => ui.strip.borrow().first().map_or("none".to_string(), |s| {
            format!("{} of {} shown{} in {}", s.tabs.len(), a.tabs.len(), if s.arrows { ", arrows" } else { "" }, s.width)
        }),
        // a tab bar for each view: each bar's tabs, the one its view shows starred (`**` the keyboard's), or `one`
        // each tab's middle in its widget (`lower`: the lower view's bar), and where the lower bar is (y in `tabs`)
        "tabrects" => {
            let mut parts = Vec::new();
            for (strips, w) in [(ui.strip.borrow().clone(), "top"), (ui.strip2.borrow().clone(), "lower")] {
                for s in &strips {
                    for &(i, x, wd) in &s.tabs {
                        parts.push(format!("{}@{:.0} {w}", a.tabs[i].title(), x + wd / 2.0));
                    }
                }
            }
            #[allow(deprecated)]
            let y2 = ui.tabs2.translate_coordinates(&ui.tabs, 0.0, 0.0).map_or(-1.0, |p| p.1);
            if ui.tabs2.is_visible() {
                parts.push(format!("lower at {y2:.0}"));
            }
            parts.join(" | ")
        }
        // where the find bar is: `row` (across the window), or over view 0 or 1 (`pane 1`), `bottom` at its foot
        "findplace" => match ui.find_place.get() {
            None => "row".into(),
            Some((p, b)) => format!("pane {p}{}", if b { " bottom" } else { "" }),
        },
        // a tab bar for each view: the second bar's tabs (marked as in `tabbars`) and where it is (beside the first
        // at the top, or over the lower view), or `none`
        "bar1" if !a.bars() => "none".into(),
        "bar1" => {
            let marks = |i: usize| if i == a.active { "**" } else if Some(i) == a.bar_shown(1) { "*" } else { "" };
            let names: Vec<String> = a.bar_tabs(1).map(|i| format!("{}{}", marks(i), a.tabs[i].title())).collect();
            let lower = a.split.is_some_and(|s| s.dir == crate::split::Dir::Down);
            format!("{} {}", names.join(", "), if lower { "over the lower view" } else { "beside" })
        }
        // a tab dragged: the pane it would go into let go there, before which tab of its bar (or `end`) and the mark's
        // place; over the text, that alone. And the tabs marked as split (View → Split this tab)
        "splitmarks" => {
            let way = |i: usize| a.split_mark(i).map(|d| format!("{} {}", a.tabs[i].title(), if d == crate::split::Dir::Right { "right" } else { "down" }));
            let v: Vec<String> = (0..a.tabs.len()).filter_map(way).collect();
            if v.is_empty() { "none".into() } else { v.join(", ") }
        }
        "tabdrop" => {
            let d = ui.dragged(&a);
            match d.drop {
                None => if d.tab.is_some() { "dragging" } else { "none" }.into(),
                Some(d) if d.text => format!("pane{}", d.to),
                Some(crate::split::TabDrop { to, at, .. }) => {
                    let before = at.map_or("end".into(), |j| a.tabs[j].title());
                    let strips: Vec<_> = ui.strip.borrow().iter().chain(ui.strip2.borrow().iter()).cloned().collect();
                    format!("bar{to} {before} at {:.0}", strips.iter().find_map(|s| d.mark(s)).unwrap_or(-1.0))
                }
            }
        }
        // the two panes closed: the pane each tab was in when they did (`-`: new since), or `none`
        "panes" if a.panes_kept.is_none() => "none".into(),
        "panes" => {
            let side = |t: &super::app::Tab| t.pane.map_or("-".into(), |s| s.to_string());
            a.tabs.iter().map(|t| format!("{} {}", t.title(), side(t))).collect::<Vec<_>>().join(", ")
        }
        "tabbars" if !a.bars() => "one".into(),
        "tabbars" => (0..2)
            .map(|side| {
                let shown = a.bar_shown(side);
                let names: Vec<String> = a
                    .bar_tabs(side)
                    .map(|i| {
                        let mark = if i == a.active { "**" } else if Some(i) == shown { "*" } else { "" };
                        format!("{mark}{}", a.tabs[i].title())
                    })
                    .collect();
                names.join(", ")
            })
            .collect::<Vec<_>>()
            .join(" | "),
        // `--wait`s noted: their tabs
        "waits" => format!("{:?}", a.waits.iter().map(|(_, ids)| ids.len()).collect::<Vec<_>>()),
        // the find and replace boxes, and Find in selection's range
        "findtext" => format!("{:?} / {:?} / scope {:?}", ui.find_entry.text(), ui.replace_entry.text(), tab.view.scope),
        // the searches kept (newest first) and where Up and Down are in them
        "history" => format!("{:?} at {:?}", a.settings.find_history, a.find.history_at),
        "readonly" => (tab.read_only || tab.filter.is_some()).to_string(),
        // the find bar: closed, or Find or Replace (as Windows' `print:findbar`); the tab shown's title
        "findbar" => if a.find.open { if a.find.replace { "Replace" } else { "Find" } } else { "closed" }.to_string(),
        // what Enter in the find box does (the bar's list), and what its button shows
        "onenter" => format!("{} ({})", a.find.on_enter.name(), a.find.on_enter.label()),
        "tabtitle" => tab.title(),
        // (the lines bookmarked, 1-based)
        "bookmarks" => tab.view.bookmarks.iter().filter_map(|&b| tab.doc.line_of(b)).map(|l| (l + 1).to_string()).collect::<Vec<_>>().join(","),
        // (a tab of matching lines: the line in its file of each of its lines, 1-based)
        "filter" => match &tab.filter {
            Some(f) => (0..f.map.lines.min(50)).filter_map(|l| f.map.source(l)).map(|l| (l + 1).to_string()).collect::<Vec<_>>().join(","),
            None => "none".into(),
        },
        other => format!("(unknown: {other})"),
    }
}

/// Renders the window into a PNG.
/// `paints:`: the window refreshed (as after a key), and what a key redraws drawn into pictures: the text area with
/// the keyboard, the status bar, the tab strip.
fn frame(part: &str) -> Result<(), String> {
    use gtk4::cairo::{Context, Format, ImageSurface};
    let ui = get_ui().ok_or("no window")?;
    let all = part.is_empty();
    if all || part == "refresh" {
        ui.refresh();
    }
    let canvas = |w: i32, h: i32| -> Result<Context, String> {
        let s = ImageSurface::create(Format::ARgb32, w.max(1), h.max(1)).map_err(|e| e.to_string())?;
        Context::new(&s).map_err(|e| e.to_string())
    };
    let (pane, area) = (ui.keyboard_pane(), ui.area());
    if all || part == "text" {
        let (w, h) = (area.width(), area.height());
        ui.paint_text(pane, area, &canvas(w, h)?, w as f64, h as f64);
    }
    let app = ui.app.try_borrow().map_err(|_| "busy")?;
    if all || part == "status" {
        let (w, h) = (ui.status.width(), ui.status.height());
        super::chrome::paint_status(&canvas(w, h)?, &ui.status.pango_context(), &app, w as f64, h as f64);
    }
    if all || part == "tabs" {
        let (w, h) = (ui.tabs.width(), ui.tabs.height());
        let strips = ui.top_strips(&app, w as f64);
        super::chrome::paint_tabs(&canvas(w, h)?, &ui.tabs.pango_context(), &app, &strips, h as f64, None, ui.dragged(&app));
    }
    Ok(())
}

fn shot(path: &str) -> Result<(), String> {
    let ui = get_ui().ok_or("no window")?;
    let w = ui.window.width().max(1) as f64;
    let h = ui.window.height().max(1) as f64;
    let paintable = gtk4::WidgetPaintable::new(Some(&ui.window));
    let snap = gtk4::Snapshot::new();
    paintable.snapshot(&snap, w, h);
    let node = snap.to_node().ok_or("nothing drawn")?;
    let renderer = ui.window.native().and_then(|n| n.renderer()).ok_or("no renderer")?;
    let tex = renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, w as f32, h as f32)));
    tex.save_to_png(path).map_err(|e| e.to_string())
}
