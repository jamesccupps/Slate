## Slate 0.22.0

**Download:** on Windows, `Slate.exe` below (64-bit Windows 10 or 11, signed); Slate 0.2.0 or newer offers this update in its status bar by itself. On Linux, Slate installed from its package updates with `sudo apt upgrade`; to install it, see the [README](https://github.com/jamesccupps/Slate#linux-and-raspberry-pi).

The find bar's searches in one place (discussion #19), Search again for a tab of results (issue #15), and HTML's headings in the structure panel (discussion #2), on Windows and Linux.

### New
- **What Enter does in the find box** is a list on the find bar: Find next, Find previous, Find in all tabs, Find in files, Show only matching lines, or Show lines not matching. Click it, or press Alt+Down in the find box. Shift+Enter finds the previous match. The list takes the place of the matching-lines button.
- **The searches set it**: Find (Ctrl+F), Find in all tabs, Find in files (Ctrl+Shift+F), Show only matching lines (Alt+L) and Show lines not matching. With the find bar closed they open it with the selection as the search; with it open they put the keyboard back in its box and leave the search as it is. Nothing runs until you press Enter. Find next and Find previous (F3, Shift+F3) set it too, and never open a closed bar (with no search, they say to type one).
- **The Edit menu has 19 items**, the rest in submenus: Insert, Go to, Select, Multiple cursors, Change case, Lines and Toggle. The searches are together: Find, Find in all tabs, Find in files, Show only matching lines, Search again; then Replace and Replace in all tabs.
- **The View menu**: Word wrap, Show whitespace, Spell check, the structure panel, Highlight the search, Remove the search's highlight, Clear all highlights, Zoom, Character at the caret.
- **New commands** (no keys unless you give them some in Settings → Change keyboard shortcuts…): Insert → File name (`insert-filename`), Select → Word (`select-word`), Select → Line down / Line up (`select-line-down`, `select-line-up`: whole lines, the way Shift+Down and Shift+Up move), View → Highlight the search / Remove the search's highlight (`highlight-search`, `unhighlight-search`).
- **Search again** (issue #15): F5 in a tab of results (Find in all tabs, Find in files) or of matching lines, or Edit → Search again, makes its lines again from the same search, in the same tab, the cursor staying on its line. Handy while you work through the places a search found.
- **HTML structure panel** (View → HTML structure panel, Ctrl+Shift+O): the headings of an HTML page, `<h1>` to `<h6>`, as a tree, each under the one it comes under, the way Markdown's are. A click on one goes there; Go to line takes a heading's text. Headings in comments, scripts and styles aren't listed.

### Fixed
- **A command given Ctrl+Space** in the shortcuts file no longer types a space after it (Windows): `select-word = Ctrl+Space` selected the word, and the space then replaced it.
