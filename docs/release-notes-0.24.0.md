## Slate 0.24.0

**Download:** on Windows, `Slate.exe` below (64-bit Windows 10 or 11, signed); Slate 0.2.0 or newer offers this update in its status bar by itself. On Linux, Slate installed from its package updates with `sudo apt upgrade`; to install it, see the [README](https://github.com/jamesccupps/Slate#linux-and-raspberry-pi). Slate is also in winget: `winget install JamesCupps.Slate`.

Two views of your text, and joining lines (issue [#28](https://github.com/jamesccupps/Slate/issues/28) and discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)), on Windows and Linux.

### New
- **View → Split → Split right** (Ctrl+\\) shows the text in two views side by side; **Split down** puts one above the other. Each view has its own cursor, selection and place in the text.
- Both views can show the same file: an edit in one shows in the other at once, and the other one doesn't scroll when lines are added or taken away above what it shows. Or each can show a file of its own: pick another tab, open a file or make a new tab, and it goes in the view you're in, while the other view keeps what it shows.
- **F6** (or a click) moves to the other view. Clicking the tab the other view shows moves there too; that tab is marked on the tab strip.
- With one file in both views, **Ctrl+W** closes the view you're in (its tab stays open), and the other view has the whole window again; with two different files it closes the tab you're in, as always. View → Split → Close the other view keeps the one you're in, as does choosing the direction that's already checked. A tab's own Close (its ×, or its right-click menu) still closes the tab; closing a tab one of the views shows ends the split, and the other view's tab fills the window.
- Drag the bar between the views to make one bigger (a double-click on it puts it back in the middle), or use **Alt+=** and **Alt+-** (or Alt with the keypad's + and -). A line in the accent color along its top marks the view you're in. The wheel over the other view scrolls it without moving to it.
- The split comes back with your tabs the next time Slate starts.
- **Edit → Lines → Join** (Ctrl+J) makes the selected lines one line: the spaces and tabs where they meet go, blank lines go, and one space goes between them; the first line keeps its indentation. With nothing selected, it joins the line you're on with the next. One Undo puts the lines back.
- **Settings → Get beta versions** (Windows): betas of the next version are offered as updates too (GitHub pre-releases, which nothing else offers); turned off on a beta, Slate asks whether to go back to the latest stable version now or stay on the beta until the next version replaces it.
- Every new command is in Help → Keyboard shortcuts, and its keys can be changed in Settings → Change keyboard shortcuts….

### Better
- Format and Minify (JSON, XML) keep the cursor in the value it was in, by its path, instead of sending it to the top. In a big file whose structure isn't read yet, the cursor goes there once it is (unless you've moved it meanwhile).

### Faster
- Text with symbols such as ✓, arrows or box drawing in it is colored as fast as plain text on Windows 11 (Windows 10 draws it as before): in an 850 MB one-line JSON with a ✓ in its notes, without word wrap, Page Down is 6.5 times faster, typing 3.5 times and Undo 7 times, with a third less memory. The current match's text there shows dark on its orange too, as elsewhere.
- Word wrap off, a long row of plain ASCII (a minified file) is laid out only where it shows (both apps): paging through one takes a quarter less time on Windows, half on Linux.
- Every frame does less: what it works out (texts' layouts, line numbers, the matches and the words to spell check on screen) is kept for the next while it's the same. Windows draws a frame 20-28% faster with the find bar open or spell check on, typing in a JSON with the structure panel 25% faster; on Linux the tab strip is drawn again only when it changes.
- Changing the line endings of a big file is three times faster (400 MB: a quarter of a second).
- Format or Minify of a big JSON or XML file right after another one no longer competes with the path bar reading the text that's about to be replaced (197 MB of XML: about a fifth faster than 0.23.0).
- Paging down through code, Ctrl+Left / Ctrl+Right over long words, Format of big XML and counting a common word (with less memory) do less work.
- Line tools on big files (Sort, Remove duplicates) skip two passes over the text; settings are read once at startup; Find in files, URL encoding and a few others do less work.

### Fixed
- Multiple cursors: Add cursor above or below, and Up or Down with several cursors, far into a very long line (a minified file) no longer read all of the line first: the window doesn't freeze.
- F7 finds a word spelled wrong when the cursor is inside it, not only the ones after it.
- Trim spaces at the ends of lines takes only spaces and tabs (a form feed at a line's end stays).
- CSV: the status bar's column number is right after a doubled quote inside a quoted field (`"say ""hi, you"""`), and Sort by column sees a date after a space (`, 12/31/2026`) as a date.
- Linux: saving a file whose extended attributes can't be read asks first, as for attributes that can't be kept, instead of saving without them.
- Printing a very long line no longer cuts it between a CR and its LF.
- `.editorconfig`: Slate looks up to 32 folders up, as it says, however many `.editorconfig` files it meets on the way.
- No spell check in the shortcuts file, however its path is written.
- Windows: another program putting a new file where a big file with unsaved changes was is reported, even when the new file has the same size and time.
