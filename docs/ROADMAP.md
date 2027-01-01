# Slate roadmap

Where Slate is going, in order. The order follows what Slate is for: **never lose the user's work**, then be right,
then be fast, then add features, and only the features people actually use. Sizes: **S** = up to half a day,
**M** = one to three days, **L** = more.

Unsorted ideas that aren't planned yet live in [IDEAS.md](IDEAS.md).

## Not planned

Plugins, project or workspace panels, language servers (IntelliSense), a terminal, Git: they'd make Slate slower to
start and heavier, and turn it into another IDE. Slate is the editor that opens anything instantly. Nor macros or a
scripting language (discussion #26): scripts in any language drive Slate through its command line (`slate --insert`).

## 0.3.0: the audit release

In October 2026 the whole app was audited in four parts (the engine; formats and coloring; the editor and window;
updates, setup and docs), and everything that could lose work, write the wrong bytes or get in the way was fixed.
The details are in the [0.3.0 release notes](release-notes-0.3.0.md). In short:

- **Unsaved work:** the session can't lose text any more (lenient reading, flushed writes, only Slate's own backups
  deleted, stray backups come back as tabs, a crash while restoring is caught), and it's written in the background.
- **Files:** a big file another program rewrites isn't saved mixed with the user's edits; lossy ANSI saves ask first;
  mostly-UTF-8 files stay UTF-8 byte for byte; read errors never become wrong line numbers; saving works on network
  shares and FAT drives; disk checks run in the background.
- **Editing:** per-file indentation, whole-character caret moves, line-wise paste, one-step undo when typing over a
  selection, instant bulk indent/comment, AltGr-safe shortcuts, the Alt menu bar, touchpad-friendly scrolling.
- **Formats:** XML keeps meaningful whitespace; JSON with comments and cut-short JSON get a structure; colors stay
  right after stray quotes, in heredocs, PHP pages and MySQL dumps; fast on pathological lines.
- **Updates and CI:** the old version comes back if a new one can't start; hourly checks; CI checks the tag against
  the version, smoke-tests the built exe and fills in the release notes.

## 0.4.0

What the plan's first round added: unsaved changes to big files (over 64 MiB) survive closing; tabs whose network
share doesn't answer wait and retry; files open and reload on another thread; high contrast and a system caret for
Magnifier; show whitespace, matching brackets, reopen closed tab, close all / close saved, overtype, word and
character counts, a list of tabs, `file:line`; 13 more languages and better detection; Markdown code blocks in
their language; an XML path bar and structure panel; crash reports without telemetry; the MIT license. Details in the
[0.4.0 release notes](release-notes-0.4.0.md).

## 0.5.0

PPCL, the language of Siemens APOGEE and Desigo field panels, built against real Desigo exports and the command
lists of Siemens' manual: colored much as Desigo's editor shows it, with the mistakes that need no parsing in red
(line numbers out of order, open quotes, a `GOTO` without a line number, operators PPCL hasn't got), recognized by
its numbered lines in the `.txt` files Desigo exports (and as `.ppcl`, or a `.pcl` that reads like it), and Toggle
comment puts the `C` after each line's number. Prompts follow dark mode. Details in the
[0.5.0 release notes](release-notes-0.5.0.md).

## 0.6.0

Seven more languages: Dart, Scala, Objective-C and Objective-C++, G-code, Inno Setup (with Pascal Script in its
`[Code]` section) and NSIS, none slower than C. Details in the [0.6.0 release notes](release-notes-0.6.0.md).

## 0.7.0: speed and polish

The second audit, in five parts (the engine; colors; the text view; the window around it; starting, the session and
updates), weighted to speed and polish. Text is drawn by Slate's own renderer, only what's in view: long lines
packed with colors draw 10 to 100 times faster, and memory stays low while paging through huge ones. Coloring code is
about twice as fast, ANSI and UTF-16 files open several times faster. Search finds regex matches across its steps
exactly, and runs regexes in the background. Crisp lines at 125% and 150%, tooltips, pressed states, a scrollbar in
the structure panel, a hanging indent with word wrap. Details in the [0.7.0 release notes](release-notes-0.7.0.md).

## 0.8.0: Linux

Slate on Linux, Raspberry Pi included: the same engine, colors and editing operations (now shared: `src/core`,
`src/highlight`, `src/edit.rs`, `src/theme.rs`, `src/settings.rs`, with the engine's few system calls behind
`core::os`) in a GTK 4 window (`src/gtk`), built for x86-64 and ARM64 on Debian 12 and packaged as a `.deb`. Huge files
open as fast as on Windows; colors are drawn with the glyphs, only what's in view. Details in the
[0.8.0 release notes](release-notes-0.8.0.md).

## 0.9.0: the third audit

An outside audit (October 2026) of both versions, checked finding by finding. The Linux version's session now follows
Windows' rules (a session file it can't read or write never costs unsaved text; written on another thread; logging
out and shutting down write it first), a file that can't be opened no longer ends it, and its menus, shortcuts and
commands match Windows' (Line endings for the whole text, Format by language, Open recent). On both: saves keep a
file's permissions, encryption, streams and extended attributes; a same-length rewrite by another program is
noticed; absurdly deep JSON or XML and huge Format results no longer use gigabytes; `file:line:col` works on Windows;
searching JSON for a key and value is 3-5 times faster, sorting about twice as fast, typing with the path bar on no
longer rescans the file per key. Details in the [0.9.0 release notes](release-notes-0.9.0.md).

## 0.9.1

The audit's remaining release and update findings, and the speed 0.9.0 lost in two places. Updates check the
signing identity as well as the name; a second Slate hands its files only to a Slate running as the same user with
the same rights; on Linux the menu actions aren't published on D-Bus; the apt repository's index expires a year after
signing and is signed again monthly; the workflows' actions are pinned to commits. Counting and Replace all in big
files are about 10% faster than in 0.8.2 (0.9.0 had made them 5% slower), and searches like `Wool socks` are back to
full speed. Details in the [0.9.1 release notes](release-notes-0.9.1.md).

## 0.10.0: Print

File → Print (Ctrl+P) on both: the system's print dialog, the file or the selection in its colors, line numbers and
page numbers, long lines breaking between words; up to 10,000 pages (asked about past 100). Also what an outside
recheck of 0.9.1 found: Linux logging out with a session it can't write asks about unsaved tabs, Save as UTF-16 no
longer ends in an ANSI save, a line-ending change keeps the caret on its line, Save As on Linux, the scrollbar's
marks, uninstalling right before a reinstall, and the apt repository checked as apt checks it before it's published;
a pretty-printed JSON's structure a third faster. Details in the [0.10.0 release notes](release-notes-0.10.0.md).

## 0.11.0: the lines that matter

Show only matching lines (Alt+L, or the lines that don't match): a tab of their own, read only, numbered as in the
file, Enter or a double-click going to the line there; filtering such a tab again keeps the file's numbers. 809,820
lines out of a 400 MB log in 0.3 s. Bookmarks (Ctrl+F2, F2, Shift+F2), kept with the tabs. Read-only tabs, on by
themselves for files that can't be written. Details in the [0.11.0 release notes](release-notes-0.11.0.md).

## 0.12.0: screen readers, and a security review

Screen readers on Windows read the text (UI Automation: `src/ui/uia.rs`): the line, word or character at the caret,
the selection, edits and the tab's name, on huge files too. A security review's fixes: Slate.exe takes its DLLs from
System32 only, saving keeps a file's own permissions in every case, and the parsers were fuzzed (14,000 inputs, no
crash or hang). Details in the [0.12.0 release notes](release-notes-0.12.0.md).

## 0.12.1: polish

A review of every screen on Windows and Linux (light, dark and high contrast; 100% to 200%; windows down to the
smallest size), and what it found fixed: the tab strip keeps the tab you're on in view, the accent color in the shade
Windows 11's apps use on each theme, status bar messages that went away too late (or, on Linux, never), the find bar's
matches following the tab on Linux. Details in the [0.12.1 release notes](release-notes-0.12.1.md).

## 0.12.2: the fourth audit

Check as strict as JSON and XML are (UTF-8 and one value per line; XML's characters, character references and the
declaration's place), with the characters checked on a second thread so it takes no longer; saving leaves alone a
file you aren't allowed to change; no update by itself where Windows can't check Slate's signature; names that aren't
valid Unicode kept; the apt repository without an expiry date; the .deb with checksums, a Debian-format copyright and
a changelog. Details in the [0.12.2 release notes](release-notes-0.12.2.md).

## 0.12.3: quicker to open, lighter on big files

The window no longer waits for a slow graphics driver: its first frames are drawn in software (WARP) until the card's
device is ready (on an NVIDIA PC the first frame at ~90 ms instead of ~250 ms), and it comes on the screen with its
first frame drawn, without the white flash it always had. Sort and the other line tools write their result as they
go (a 400 MB log sorted in 2.8 s instead of 4.5 s, in 490 MB instead of 830 MB). An idle Slate on Linux sleeps.
Details in the [0.12.3 release notes](release-notes-0.12.3.md).

## 0.12.4

Windows: a tab of a file opened from inside a zip (Explorer's temp folder, cleaned up later) no longer waits for ever
after a restart: a folder gone from the PC's own disk counts as gone. "Open files with Slate…" says that Windows asks
once per kind of file, and afterwards which usual kinds open with Slate. Details in the
[0.12.4 release notes](release-notes-0.12.4.md).

## 0.12.5

A review of the whole program: Save as… and Open… for a new document start in the last folder used (or Documents);
Windows' tab strip shows whole tabs only; Keyboard shortcuts takes the place of an empty new tab; Copy path says when
the clipboard couldn't be used; Linux keeps the tab shown when a file can't be opened, and in a narrow window keeps
the line and column in the status bar and room for the search box. Details in the
[0.12.5 release notes](release-notes-0.12.5.md).

## 0.13.0

The first round of the *Soon* list (the user, October 2026: "do the soon items"): CSV and TSV Check, Sort by this
column and the column's name in the status bar; invisible and look-alike characters shown; View → Character at the
caret; Find in selection, a search history, `\n` and `\t` in regular expression replacements, a button for Show only
matching lines; `slate --read-only`, `slate --wait` and `slate -`; the taskbar's jump list (Linux: the desktop's
recent files). Details in the [0.13.0 release notes](release-notes-0.13.0.md).

## 0.14.0

The second round of the *Soon* list: print preview (Windows: a window of its own with the printer's pages; Linux:
GTK's) and page setup, with print options (colors, line numbers, header and footer, margins); column selection
(Alt+drag, Shift+Alt+arrows) and drag and drop of text; searches kept highlighted in colors of their own, Show
only matching lines for any of them; Find next and previous through all open tabs (Alt+A); a tab of matching lines
that follows its file as it grows; Count all, Show only matching lines, Sort and Remove duplicates on several
cores; the JSON structure panel keeping open array elements open when elements are put before them, and its clicks
going to the right place while it catches up. Details in the [0.14.0 release notes](release-notes-0.14.0.md).

## 0.15.0

The third round of the *Soon* list: spell check like Notepad's (Windows' own spell checker; Enchant on Linux), only
the words on screen and only prose (plain text, Markdown's, comments in code), with suggestions, Add to dictionary
and Ignore on the right-click menu; input methods' compositions drawn in the text at the cursor (IMM32 on Windows,
GTK's preedit on Linux); the tabs in the title bar, as in Windows 11's Notepad (Windows: Slate's own frame and window
buttons, with Snap layouts; Linux: the strip and the desktop's window buttons as GTK's title bar). Details in the
[0.15.0 release notes](release-notes-0.15.0.md).

## 0.16.0

Linux caught up with Windows: the JSON/XML path bar and structure panel (the structure model now shared,
`src/structure.rs`), show whitespace, the matching bracket, overtype, word and character counts, the Encoding,
Indentation, Font and Formatting indent menus and the status bar's, Reload, Show in folder, Copy file path, Close
other / saved / all tabs, the tab's menu and the list of tabs, Restore last session, Open settings folder, Report a
problem, the theme button, and the desktop's light or dark followed while running. Both apps: Format → Convert
(Base64, URL encoding, JSON escapes, SHA-256), EditorConfig, Go to line with a JSON or XML path. Windows: Slate's
data folder and registry keys named "Slate Text Editor" (`%LOCALAPPDATA%\Slate Text Editor`, moved once from
plain "Slate"), and started again with its tabs after Windows restarts for an update. Details in the
[0.16.0 release notes](release-notes-0.16.0.md).

## 0.17.0: Linux on a real desktop

Linux checked on Ubuntu 24.04 with GNOME on Wayland (scaling 100% to 200%, logging out and back, a reboot, the file
manager, the dialogs) and timed against Windows on the same PC: high contrast, GNOME's Dark back to Light followed,
Alt+C / Alt+W / Alt+R in the find box, keyboard selections pasted with a middle click; the engine as fast as on
Windows. Details in the [0.17.0 release notes](release-notes-0.17.0.md).

## 0.16.1, 0.17.1, 0.17.2

0.16.1: the updater checks the download's own version. 0.17.1: 0.16.1 and 0.17.0 could update themselves again (they
read the version from the first place the bytes appeared, which was their own code; `scripts/check-version.ps1`
keeps every build readable that way). 0.17.2: fixes from an outside review: Linux pipes and devices refused,
`--version` and `--help`, piped-in text streamed to a file, column selections and drags on huge lines.

## 0.18.0: a security report, a user's wishes, the review's small items

A private report (GHSA-fwvq-4jjf-qg8c): on Linux a save that can't give the new file the old one's access list (ACL)
stops and asks instead of saying "Saved", and the list goes on before the mode. From a user's list (GitHub
Discussions): Go to matching bracket and Select inside brackets (Ctrl+M, Ctrl+Shift+M), the menu bar's letters
underlined when Windows' Underline access keys is on, View → Close Slate with the last tab. The review's P3 items:
tag characters ("ASCII smuggling") shown, `+` no hex digit, EditorConfig ranges in choices, XPath `*[n]`, the
locale's date order on Linux, caps on huge JSON keys and XML names, panic guards in callbacks, leftover piped text
cleaned up, a fuzzer that covers far more. CI: clippy, cargo-deny, Dependabot for the crates. Details in the
[0.18.0 release notes](release-notes-0.18.0.md).

## 0.19.0: a user's issues

From the same user's GitHub issues (#5, #6), everything new off until turned on: multiple cursors (Edit → Multiple
cursors: Ctrl+click, above/below, next and all matches, line starts and ends), Help → Change keyboard shortcuts (a
file over each app's own keys, `crate::shortcuts`), View → Find bar (close on going back to the text, one for each
tab), and the find bar's count no longer blinking while typing in the text. Benchmarks against 0.18.0 on both
platforms: the same. Details in the [0.19.0 release notes](release-notes-0.19.0.md).

## 0.19.2: a review of 0.19.0's features

0.19.1 wasn't released; its two fixes went into 0.19.2: a click in the text that closes the find bar lands where it
was made (the bar closes once the clicks are over, a double-click time after the release, issue #6), and Linux
Ctrl+Up / Down scroll past the caret. Then the fixes from a full review on 2026-11-21 (speed the same as 0.18.0 and
0.19.0 on both platforms, no P1): Save looks at the file again before writing; multiple cursors move by one rule
(Home to the indentation, Up/Down by lines) and Ctrl+double-click adds the word; the shortcuts file's comma key, a
bad line keeping its command's keys, Windows' `Ctrl+?` and Alt+letter; Linux menus by Left/Right on Wayland, the
Print dialog's Text tab, the indentation after Format, numbered Untitled tabs; and small ones (an empty regex
match inside CRLF, moving mixed line endings, EditorConfig for new files, no spell check in binary files, test
mode never opening Windows' Open dialog or Explorer). Details in the
[0.19.2 release notes](release-notes-0.19.2.md). What the review found that 0.19.2 didn't take is *Next*, item 4.

## 0.19.3

Two fixes for issues a user opened after 0.19.2: Windows' Format → Language (and the status bar's language menu)
in dark colors when menus are (its three columns made Windows draw it light: plain text, then the languages in
letter groups, `Lang::menu_groups`, issue #16), and Undo and Redo after typing at several cursors put all of them
back (issue #5). Details in the [0.19.3 release notes](release-notes-0.19.3.md).

## 0.20.0

The nine things a user asked for after 0.19.2 (issues #7 to #15), on both platforms: Find in all tabs, Find in
files and Replace in all tabs (#15); Go back / forward and files reopening where you left them (#11); F7 and Change
every … to (#12); Open selected file or link (#7); your own file endings (#13); Interface text size (#8); Hide the
menu bar (#10); the find bar at the bottom (#9); a Settings menu (#14). Details in the
[0.20.0 release notes](release-notes-0.20.0.md). Not done from those issues: a command palette (*Later*), a list
to pick a place to go back to, hiding the status bar (its messages need a place). Reviewed as a beta
twice (2026-11-25, another chat): no slowdown against 0.19.3 on either platform; its findings (a Linux reopened
place inside a character, Replace in all tabs' replacement and bookkeeping, Esc and the status for Find in files,
binary files read whole, Change every in code and links, F7's time, the interface size's reach, Linux's Open selected
making new files, Alt after Alt+drag, and the smaller ones) are fixed, with the Linux menu bar's endless switching (in
0.19 too) found in the VM; the second round's nine small ones too (F7 now goes round the text in parts). Windows' Edit menu items for the new commands have no access letters: every
letter in their words is another item's.

## 0.20.1

Two small things a user noticed in 0.20.0 (discussion #19): the tooltips that name a key (the find bar's Next,
Previous and matching-lines buttons, Windows' New tab, Replace, Go to line…) name the user's keys from the shortcuts
file (`Keymap::tip`), and a tab of results (Find in all tabs, Find in files) has no line numbers, as each of its
lines names its own. *Not planned* moved to the top of this file (discussion #18). Details in the
[0.20.1 release notes](release-notes-0.20.1.md).

## 0.21.0

Markdown's headings in the structure panel (issue #20): `#` and underlined ones, not those in code, a front matter
or a comment, as a tree whose sections start open (`core::mdnav`, the model's Markdown mode); the caret's heading is
selected and a click goes to one; Go to line takes a heading's text. No path bar for Markdown: it's on by default and
would have put a bar over every Markdown file. Details in the [0.21.0 release notes](release-notes-0.21.0.md).

## 0.22.0

The find bar's searches in one place (discussion #19, tried first as a test build): a list on the bar says what Enter
in the find box does (Find next or previous, Find in all tabs, Find in files, matching lines or not; `edit::OnEnter`),
which the searches set, opening the bar rather than running at once; the Edit menu in 19 items with submenus and the
View menu with the highlights; new commands (insert a file name, select a word or whole lines, highlight or not).
Search again for a tab of results or of matching lines (issue #15; F5 there; `many::Again`). HTML's headings in the
structure panel (discussion #2; `core::htmlnav`, the same tree as Markdown's). A command given Ctrl+Space no longer
types a space after it (Windows). Details in the [0.22.0 release notes](release-notes-0.22.0.md).

## 0.22.1

Two Linux fixes found trying 0.22.0 on the test VM's desktop: Alt+Down and Alt+Up in the find box ran
move-line's accelerators (GTK runs them before the box has the key) and moved the text's lines; now Alt+Down opens
the list of what Enter does there (`Ui::key_in_window`). Search again marks the matches in its new lines at once
(the view's old rows went). Details in the [0.22.1 release notes](release-notes-0.22.1.md).

## 0.22.2

Issue #25: with Enter set to Find in all tabs or Find in files, typing the search no longer searches the tab shown
(no match selected, no count, no red "No results" that only meant "not in this tab"); the bar's arrows and
Shift+Enter still search it, counted from then on. Both apps. serde_json 1.0.157 (three RustSec advisories against
1.0.154 failed CI's Dependencies job; only Slate's own settings and session files go through it). Details in the
[0.22.2 release notes](release-notes-0.22.2.md).

## 0.23.0

`slate --insert <file>` and `slate --insert -` (discussion #26): a file's text, or the text piped in (less one line
break at its end), put in the running Slate's tab shown, at its cursor, as a paste is (one Undo); read, checked and
converted to UTF-8 by the start that was asked (`cli::read_insert`), never on the window's thread, and handed over in
a file only Slate writes, as `slate -`'s text is. A tab that can't take it gives it a new tab; no Slate running, a new
tab too. Both apps; CI runs it with real processes on Windows. Details in the
[0.23.0 release notes](release-notes-0.23.0.md).

## 0.24.0

Two of Gavin's asks. **Join lines** (issue #28): Edit → Lines → Join (Ctrl+J), the selected lines as one with
spaces (or the caret's line and the next). **Split** (discussion #27, the first part of its three): View → Split →
Split right (Ctrl+\) or Split down, the text in two views, one tab twice or two tabs; F6, Alt+= / Alt+-, Ctrl+W closes the
view with the keyboard while one file is in both (else the tab, as always); kept in the session. Both apps. Not done from #27: several windows of Slate tiled, and
comparing two files (still under *Later*). Also: the review rounds' fixes and a speed pass (one huge line without
wrap, per-frame caches, line endings, coloring), and betas: pre-releases numbered X.Y.9N with Settings → Get beta
versions (0.24.0 betas 1 and 2 were 0.23.91 and 0.23.92). Details in the [0.24.0 release notes](release-notes-0.24.0.md).

## 0.25.0

Gavin's follow-up on the split (discussion #27): **a split belongs to its file**: another tab is shown alone, and the
split waits and comes back with its file (each split file its own; kept in the session); a tab's menu → **Show
beside** puts two files side by side, as one split; **Find in all tabs, Find in files and Matching lines** from a
split go into the view you're in, and closing them puts back what it showed, where it was. After beta 2 (Gavin's
second follow-up): one mark for the view with the keyboard (the view without it dimmed, the tab with it underlined;
in high contrast a line along the view's top instead), **Show beside** on every tab's menu as a list of the other
tabs, and two files side by side in the order their tabs have in the strip. After beta 3: the current line stays
highlighted while the find bar has the keyboard, in the view with it only (#27), **Settings → Drag selected text to
move it** (on by default; off, a press in the selection starts a new one: issue #29, Gavin's), Ctrl+drag for one more
selection with multiple cursors (#30), on Windows a click on a menu of the hidden menu bar shown with Alt opens it
(#31), and the unsaved-changes dot stays beside a tab's close button under the mouse (#33). After beta 4: a tab's
indentation picked in Format → Indentation is kept when Slate starts again (Mike, in #27; it was guessed from the
text again). Mike's ask (discussion #2): **Settings → Close HTML and XML tags as you type** (on by default). The
scrollbar's thumb one size throughout a file once its lines are counted (it was sized by the bytes on screen, so it
shrank over short lines; Settings → Size the scrollbar by the text on screen keeps that way). Both apps. Betas:
0.24.92 to 0.24.95. Details in the [0.25.0 release notes](release-notes-0.25.0.md).

## 0.26.0 (not released yet)

Gavin's discussion #27: **a tab bar for each view**: two files side by side each have their tab bar over their view
(side by side, both in the window's top band; one above the other, the lower one on top of its view); a tab picked in a
bar shows in its view, the split staying; a tab's menu → Move to the other pane, Show beside, or a tab dragged into the
other bar (dragging tabs along a bar on Linux too, new there); new tabs and results go into the bar with the keyboard;
Ctrl+Tab and Close others stay in a bar; a bar's last tab gone, one bar again; kept in the session. Since beta 2, as
Gavin asked after trying the first: **two panes of their own, apart from one file split in two**: View → Split view
(Ctrl+Shift+\) opens and closes them, every tab going back to the side it was on, after a restart too; side by side or
one above the other; swap sides; a tab dragged over the other pane marked where it goes; Settings → Open results in the
other pane. Since beta 3 the menus say **Split view** and **Split this tab** (a tab split in two has a mark), the split
view opens with an empty tab beside the others, and a tab dragged onto a half of the text opens it. One file in both views keeps one tab in one bar. The find bar sits over the view with the keyboard. Gavin's
issue #32: **Word wrap and zoom for
each view of the split**: with the split showing, View → Word wrap and the zoom change the view with the keyboard
alone (the wheel with Ctrl, the view under the pointer); each view keeps its own through F6, the split put aside and a
restart (`crate::split::Look`, in the session). One view alone shows the settings, as before, and a split's views start
with them; the view left when the split closes goes back to them. Reopen closed tab (Ctrl+Shift+T) keeps a tab's
language and indentation picked by hand, as a restart does. Both apps. Betas: 0.25.91 (beta 1), 0.25.92 (beta 2), 0.25.93
(beta 3). Before it went out, a
review with random tab, split and editing scripts run on both apps and compared step by step: Linux's line and column
counted bytes, and the smaller ones in its notes.

## 0.27.0 (planned)

**The interface in other languages (L)**, issue #35, Brazilian Portuguese first, translated by a contributor. In two
parts, the first one here, so that a translation is one file and nothing else:

- The groundwork, once 0.26.0 is out: a table of texts built in and keyed by the English text, shared by both apps
  (no files to load, no new dependency; in English nothing is looked up, so starting stays as fast); a text that isn't
  in the table shows in English. Every menu, message, dialog and tooltip goes through it, on Windows and Linux: about
  1,300 texts, some 260 of them with a number or a name filled in (whole sentences with places for them, and the one
  and the many as two texts: no sentences put together from pieces). The system's language by default, and a choice in
  Settings.
- The translation: one file a language, sorted, with unit tests that every entry's places match the English ones and
  that no entry is left over from a text that's gone. A list of what isn't translated yet, for whoever keeps it up.
- To look at then: longer texts in the menus, the find bar and the narrow windows; the menus' access keys; test mode
  always in English (the smoke tests read the texts). What's saved stays the same in any language (settings, the
  session, `shortcuts.txt`'s command names).

The website, the README and the release notes stay in English for now.

## Next

1. **Accessibility: screen readers, the rest (M).** The text is read since 0.12.0 (checked in test mode and by a real
   UI Automation client, `tests/uia-client.ps1`). Next:
   - Trying it with Narrator and NVDA (focus events can only be checked in a real, focused window).
   - Notifications (`UiaRaiseNotificationEvent`, Windows 10 1709+) for what the status bar says ("Saved", "Not
     found", a search's count) and for the line a Find next lands on while the find box has the keyboard.
   - The tab strip (a Tab with its tab items, selectable), the status bar (a StatusBar: NVDA reads it with
     NVDA+End) and the menu bar (its titles as menu items while Alt has it; the menus are Windows' own and read already).
   - The JSON and XML path bar and structure panel (a tree), and Linux: Orca needs GTK 4.14's `GtkAccessibleText`
     for a view Slate draws itself (Debian 12 and Raspberry Pi OS 12 have GTK 4.8).
2. **Release basics (S–M).** Slate.exe is signed since 0.8.0 (Azure Artifact Signing, in CI); since 0.8.1 the
   updater checks that an update is signed by the same publisher, and `Slate.exe --install` installs silently for
   winget (`JamesCupps.Slate`, submitted with 0.8.1, in winget since 2026-12-09 at 0.16.1). Next: a winget
   manifest PR made by CI for each release (needs a GitHub token of the user's as a secret). (Scoop since
   2026-11-09: the user's bucket updates itself from each release; Chocolatey and the Microsoft Store since
   2026-12-15.)
   (Licensed MIT since October 2026.)
3. **Big unsaved files, the rest (S–M).** Keep a big document's newline index in the session so putting it back
   doesn't count the lines again, and keep big documents that Format or Replace All rewrote (today closing still asks
   about those). (Its `.data` is already written anew, with only what the text uses, once most of it isn't.)

4. **The 2026-11-21 review's leftovers.** Found in 0.19.0's features and around them; none loses work or crashes.
   - Typing at thousands of cursors, and its Undo (M): every key adds one op per cursor (`Document::record` joins an
     insert to the step's last op only), so at 10,000 cursors a key takes up to ~250 ms and one Undo of 120 keys
     ~26 s. Join each cursor's insert to its own op (`multi_edit` knows the order); an Undo over many ops on a job or
     with "Working…"; then the piece table's faster `locate` (L). Until then a lower `CARETS_MAX` (2,000?) is honest.
   - Windows: a long notice is cut to one line with no way to read the rest (wrap it to two or three lines, or the
     whole text as its tooltip; for the shortcuts file the first problem and "and 5 more") (S–M).
   - Close all tabs (and the other Close … commands) ask about each unsaved tab in turn: one question first, "Save
     changes to 12 tabs?" with Save all / Don't save / Review each / Cancel (M).
   - A big file another program changed in place: besides "Reload (lose my changes)", "Put my changes in a new tab",
     as the session's restore already does (M).
   - Multiple cursors, small ones (S each): Enter after `{` indents a level and `{` gets its closing bracket as with
     one cursor; Ctrl+Delete with two cursors in one word deletes the next word too; Add next match / Select all
     matches from a caret (nothing selected) could match whole words, as VS Code does (a choice: say so in Help if it
     stays); high contrast draws only the main selection's text in the highlight's text color; screen readers hear
     only the main cursor (`GetSelection` could return all, with a "3 cursors" notification: item 1).
   - The status bar's size is the text's in memory (UTF-8), not the file's for UTF-16 and ANSI (S–M); a file with
     both kinds of line break says one kind ("Mixed") (S); many unsaved tabs all read "Untitle…" (cut in the middle,
     or name them by their first words) (S–M).
   - Wording (S): Ctrl+M with the partner over 1 MB away says "No brackets around the caret" (say "more than 1 MB
     away", or ask the JSON/XML structure index), Add next match "No other match" when none is within 64 MB; the two
     apps word the binary-file and deleted-file notices differently (one text each in shared code); Linux shows the
     status message in place of the caret's position for 6 s.
   - Linux: the Open dialog starts in "Recent", not the file's folder (S). Printing lays the whole document out in
     begin-print, on the UI thread (200,000 lines: ~7 s), with a progress callback that never cancels (S–M).
   - Tests and tools (S): the bench scripts' first mark includes the open.
   - From the review before (2026-11-14), still open: symbols for crash dumps (`strip = true`, no symbols artifact);
     three `expect`s in `gfx.rs` (brush, text format, text layout); the updater keeping the download open until the
     rename; an AppStream metainfo file for Linux.
   - Docs (S): the README's known limits could say other programs can't replace (rename over) a file over 64 MB
     while Slate has it open; the README's long unwrapped lines; a comment that the release job doesn't wait for
     `cargo deny` on purpose. (THIRD-PARTY-NOTICES' versions against Cargo.lock: a unit test since 0.24.)
   - Code (when a file is opened anyway): the two apps' `exec`s are the same command list written twice (the
     multiple-cursor rules in `edit.rs` show the better way: the `keeps` list, the notices' texts and what happens
     after a task are the next to share).

## Soon

Nothing waiting: the *Soon* list of 0.13.0 is done (0.13.0, 0.14.0, 0.15.0), and 0.16.0 took the Linux list and a
few small items from *Later*. The next picks come from *Next* and *Later*.

## Later

- **A split inside a pane (L)**, Gavin on #27: with two panes, one file split in two as well, up to four views. Slate is
  built around two at most (the view with the keyboard and the other: drawing, the session, the find bar, screen
  readers), so it waits until the panes have settled and to hear how often it would be used.
- **Linux, the rest:** keeping big unsaved documents in the session (`.pieces`/`.data`, as on Windows: its engine in
  `ui/session.rs` shared, with a restore flow for GTK) (M); Flatpak or AppImage for distributions
  without GTK 4.8 (S–M); an accessibility pass with Orca (M; GTK 4.8 has no accessible text for a custom-drawn view:
  GTK 4.14's `GtkAccessibleText`).
- **Maybe: a Markdown preview** (a rendered view next to the text, off by default) (M). Only if people ask for
  it: Slate is meant to stay quick and open anything, so it must cost nothing while it isn't used.
- **A command palette** (Ctrl+Shift+P) over every command and setting (M; on Linux it would also be the settings
  window it hasn't got).
- **Compare** with the file as saved, or two tabs (M–L, up to some size; the split's two views since 0.24 would
  show it). (Two views of one document: done in 0.24.)
- Several windows; drag a tab out into its own window (L).
- (Done in 0.26.0 beta 1, discussion #27: a tab bar for each view. Left for later: a find bar shown over both views at
  once, and starting the bars by dragging a tab onto a view.)
- (Done in 0.26.0 beta 1, issue #32: Word wrap and zoom for each view. Spell check, which only checks the rows on
  screen, and the structure panel, whose scan runs on a job, stay one setting for all.)
- **Possible, from discussion #27 (Gavin):** the views of one file grouped under its tab (its results and matching
  lines as splits of it, the structure panel with it) (L; since 0.25 results go into the view and closing them puts the
  file back, the everyday part).
- **Possible, from discussion #34 (Gavin): a Tools file** (M), for running other programs on the file you're in: like
  `shortcuts.txt`, each line a key and a command line, with the tab's file put in (`{path}`, `{dir}`, `{name}`,
  `{ext}`, `{line}`, `{selection}`), saved first if it has unsaved changes: Ctrl+Alt+R could run `O:\open\{ext}.bat
  "{path}"`. The other half of `slate --insert` (Slate hands the file to a script; the script hands text back), so
  scripts no longer read the file's folder out of the window title. Both apps. Not plugins: Slate runs only what the
  user wrote in their own file, each in a process of its own. Ask Gavin first whether it would replace his AutoHotkey
  hotkeys. (A fuzzy "go to file" picker isn't planned: fzf does it, as #34 shows, and a Tools line can start it.)
- **The caret's commands in the shortcuts file** (S, from #34): to the start and end of the line, selecting to them,
  deleting to the line's end or start, so Emacs-style keys (Ctrl+B, Ctrl+E, Ctrl+K) need no AutoHotkey.
- **Maybe: close brackets and quotes as you type** (S–M, from #34, where Gavin types the pairs with hotkeys): a
  setting, off by default; as with Close HTML and XML tags, not in a comment or a string, typing the closing one
  steps over it, and Undo takes away what was added. (Today Enter after `{` indents and a `}` typed on a line of its
  own lines up with its `{`; nothing is added.)
- **Using Slate from scripts** (S, docs, from #34): a Help and README section on what scripts can count on: the
  command line (`--insert`, `--wait`, `-`, `name:line`), the window title (`*name - folder - Slate`: the folder in
  full, `*` while unsaved) and the recent files in `settings.json`; and the same list in INTERNALS, as things that
  don't change (people's scripts read them).
- **Slate as the editor other programs use** (S–M): programs that let you pick an outside editor (Git's
  `core.editor`, a file manager's Edit, WinSCP, SQL tools) can use `slate --wait`, which returns when the tab closes;
  `file:line`, `some-command | slate -` and `--insert` do the rest. To do: try `--wait` with a few real ones (one
  that hands over a temporary file and deletes it afterwards, one that waits on the process), and put recipes in the
  "Using Slate from scripts" section. Possible later (S each, projects of their own): small add-ons that hand a file
  to Slate, such as a VS Code "Open in Slate" for files too big for it. Not planned: an editor control other programs
  put in their own windows, as Scintilla is (L+: Slate's Windows code owns its whole window, and the control's API
  would freeze its internals), or an Explorer preview handler (it would run inside Explorer's process); the engine
  (`src/core`) as a Rust library only if someone asks for it (M–L: a stable API to keep).
- A hex view for binary files (M). Files with only CR line endings converted on open (S).
- Smooth scrolling (M). Right-to-left text (S–M). Any font and size (S).
- More code pages: Shift-JIS, GBK, Windows-125x, ISO-8859-x (M).
- Save as administrator through an elevated helper (M). An ARM64 build next to the x64 one (M; `Slate.exe` stays
  x64, since every installed Slate downloads that name).
- Drawing (what the 0.7.0 audit measured and left): with word wrap off, Page Down in a huge colored line took
  ~70 ms laying out 32 new 8 KiB segments (done in 0.24.0 for rows of printable ASCII: only the columns in view are
  laid out; a row with other characters is still laid out whole); Ctrl+End in a 30 MB code file takes ~250 ms on the UI thread, as the coloring index lexes the whole
  file (a faster states-only path in `code.rs`, or catching up over several frames with guessed colors) (S–M); the
  caret blink presents the whole window (FLIP_SEQUENTIAL with `Present1` dirty rects), up to three frames can queue
  while scrolling (`SetMaximumFrameLatency(1)`), and ClearType is used even when the user turned it off — each needs
  checking on a real screen (S each); while a big file's lines are counted, the line numbers' width is a guess, so
  the text moves once they're counted (S); emoji cost ~0.5 ms each to draw (a glyph cache) (M).
- The path bar and structure panel scan the JSON again once typing pauses after an edit (in the background, ~1.5 s
  for 800 MB): keep the lists through edits that don't change the structure, rescanning only the container edited
  (S–M); in a list kept sparse, one huge child is read again on every caret move inside it (keep a checkpoint after
  any child over 1 MiB) (S). Line tools on a selection run on the UI thread (sorting 16 MB takes ~0.2 s), and
  changing case is limited to 16 MB selections: run both like the whole document's line tools (S).
- The session: documents from a few MB up to 64 MiB are copied whole at least every 20 s while being edited (an
  hour on a 60 MB file writes ~10 GB): the pieces scheme above a few MB (S–M); at the start, copies are read on the UI
  thread and copied twice (S). Memory: per-tab layout and block caches kept while a tab is hidden, and undo keeping a
  Format's or Replace all's whole previous text in memory (trim, or spill to disk) (S–M). Typing after a snapshot
  starts a new piece (an append-only add store) (M).
- Engine: a piece tree with O(log n) lookups for documents with hundreds of thousands of edits (M); in files over
  64 MiB, regex matches longer than 1 MiB (Find next/previous) or 16 MiB (Count all, Replace all) that cross a
  search window: carry the regex's state across windows (M); UTF-16 files with unpaired surrogates kept byte-exact (S);
  saving where Slate can't create files, and keeping hard links (S–M); trimming what undo history keeps alive (S);
  Home/End on a big file whose lines are still being counted shouldn't read far (S); a big edited file whose time
  alone changed (touched, synced unchanged) can't be saved (only Reload): a whole-file hash taken while its lines are
  counted, if that costs the count nothing, would tell (S–M); the JSON outline stops at a container nested over
  50,000 deep: reading past it cost every scan 3-6%, tried twice (S).
- Work still on the UI thread that can take a while (from the 0.18.0 review): Linux's print layout of a long document
  (up to 10,000 pages; Windows lays it out on a job's thread), Linux's session restore reading every unsaved tab's
  copy before the window shows, and Go to line with a JSON key in an object of millions of keys (every key read;
  XML's same-name lists are taken directly since 0.18.0) (S–M each).
- Tests: the key bindings checked against the help lists and the README (S; since 0.19.0 unit tests check each app's
  keys against `crate::shortcuts`' list); the close and quit
  prompts and the updater's swap in the smoke tests (S–M).
- Colors: a misdetected heredoc should end sooner than at its end word; exact states for lexers with look-ahead at
  the 8 KiB cuts of very long lines; VB ` _` continued comments, AutoHotkey continuation sections, R raw strings, C#
  holes inside nested interpolated strings, quotes inside Swift `\(…)` and Kotlin `${…}` holes, CSS
  `(min-width:768px)` without a space, C# members with capitals taken for types (S each). PHP, Lua, Ruby, Perl, R,
  Dart, Scala, PowerShell and shell scripts color at 15–25 cycles a byte: a fast path like the C family's (S each).
  XML panel rows could show their `[n]` (S).
- Window: the title's text dimmed while the window isn't active; the dark title bar on Windows 10 before 20H1; the
  structure panel by keyboard; tooltips for cut-short path bar parts and notices; dragging a tab scrolling a full
  tab strip (S each).
- Sort lines: `1.10` after `1.9` when the lines look like versions; `ß` as `ss` (S).
- Line tools keep mixed line endings instead of using the most common one (S). Indenting or commenting a selection
  whose last line ends in a lone CR treats it like the other lines (S).
- Updates: when closing is cancelled after an update was put in place, the next start should still be watched (and
  undone if it fails), and a setting a newer version wrote that this one can't read should survive this one saving
  (it matters when an update is undone) (S each).
- A new version that hangs while starting should be undone like one that fails (S). A file handed to a Slate
  that answers too late (after 10 s) opens in both windows (S).
- Size: of the 3.4 MB, regex's Unicode tables are 380 KB. Without the age, boolean-property and break tables
  (`\p{Age=…}`, `\p{Alphabetic}`, `\p{Emoji}`, grapheme/word/sentence break classes) it's 155 KB smaller; without
  general categories and scripts too (`\p{L}`, `\p{Greek}`), 240 KB. Case-insensitive search in every language and
  `\w`, `\d`, `\s`, `\b` stay either way. To decide (S).

## Infrastructure

- Reproducible builds: a build cache, no home paths or timestamps in the exe (S). (The toolchain is pinned:
  `RUST_VERSION` in `build.yml`.)
- Symbols kept for each release (the exe ships stripped, so a minidump from Help → Report a problem can't be read):
  a debug file per release kept somewhere that doesn't expire, without changing the signed exe (S–M).
- CI: automated updater tests against a local stand-in for GitHub,
  and test-mode commands for the timers (S). (The smoke test writes a session and puts it back.)
- Test on what the development PC doesn't have: a FAT/exFAT drive, a Chinese/Japanese/Korean system locale, the
  "Use UTF-8 worldwide" option, a high-DPI second monitor and a taskbar on the side (S each).
- Check on a real screen whether switching the theme with the find bar open repaints its boxes (S).

## Known limits

These are trade-offs (mostly to keep huge files instant), not bugs:

- With word wrap off, a line longer than about 4 KiB still shows in rows of 8 KiB, and Home/End work per row.
- The scrollbar marks the first 1,000,000 matches of a search.
- In regular expressions a lone `\r` counts as a line break for `^` and `$`.
- A big document that Format, Replace All or a line-ending change rewrote isn't kept between runs yet (see *Next*),
  so closing asks about it.
- On keyboard layouts where Ctrl+Alt+S types a character (Polish, for one), Save All is in the File menu only.
