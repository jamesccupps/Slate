## Slate 0.24.0 beta 2 (0.23.92)

**A beta:** what 0.24.0 will bring, to try before it's released. It's a pre-release: Slate's own updates, winget, Scoop, the website and apt don't offer it, and 0.24.0 replaces it by itself when it's out.

- **Windows:** download `Slate.exe` below (signed) and run it. On beta 1 with *Settings → Get beta versions* on, Slate offers this one by itself. *Get beta versions* is on in a beta, so later betas are offered too; turn it off and Slate offers to go back to the latest stable version right away (or keeps this beta until 0.24.0 is out).
- **Linux:** `sudo apt install ./slate-linux-amd64.deb` (or `-arm64`) from below. 0.24.0 comes through `sudo apt upgrade` as usual; to go back sooner, `sudo apt install --allow-downgrades slate=0.23.0`.

### Since beta 1
- Format and Minify of a big JSON or XML file right after another task no longer compete with the path bar reading the text that's about to be replaced: 197 MB of XML, Minify right after a Format 1.2 → 0.95 s, faster than 0.23.0 too.
- A reload to a shorter file: the other view shows the text with its cursor, not one empty line.
- Settings → Get beta versions turned off on a stable version offers the stable update again if there was one.
- Windows: another file put where a big file with unsaved changes was is reported, even when it looks the same (size and time).
- With Get beta versions on, beta 1 offers this beta as an update by itself.

### New in the betas
- **Settings → Get beta versions** (Windows): betas of the next version are offered as updates too; off again on a beta, Slate offers to go back to the latest stable version.

Two views of your text, and joining lines (issue [#28](https://github.com/jamesccupps/Slate/issues/28) and discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)), on Windows and Linux.

### New
- **View → Split → Split right** (Ctrl+\\) shows the text in two views side by side; **Split down** puts one above the other. Each view has its own cursor, selection and place in the text.
- Both views can show the same file: an edit in one shows in the other at once, and the other one doesn't scroll when lines are added or taken away above what it shows. Or each can show a file of its own: pick another tab, open a file or make a new tab, and it goes in the view you're in, while the other view keeps what it shows.
- **F6** (or a click) moves to the other view. Clicking the tab the other view shows moves there too; that tab is marked on the tab strip.
- With one file in both views, **Ctrl+W** closes the view you're in (its tab stays open), and the other view has the whole window again; with two different files it closes the tab you're in, as always. View → Split → Close the other view keeps the one you're in, as does choosing the direction that's already checked. A tab's own Close (its ×, or its right-click menu) still closes the tab; closing a tab one of the views shows ends the split, and the other view's tab fills the window.
- Drag the bar between the views to make one bigger (a double-click on it puts it back in the middle), or use **Alt+=** and **Alt+-** (or Alt with the keypad's + and -). A line in the accent color along its top marks the view you're in. The wheel over the other view scrolls it without moving to it.
- The split comes back with your tabs the next time Slate starts.
- **Edit → Lines → Join** (Ctrl+J) makes the selected lines one line: the spaces and tabs where they meet go, blank lines go, and one space goes between them; the first line keeps its indentation. With nothing selected, it joins the line you're on with the next. One Undo puts the lines back.
- Every new command is in Help → Keyboard shortcuts, and its keys can be changed in Settings → Change keyboard shortcuts….

### Better
- Format and Minify (JSON, XML) keep the cursor in the value it was in, by its path, instead of sending it to the top. In a big file whose structure isn't read yet, the cursor goes there once it is (unless you've moved it meanwhile).

### Faster
- Text with symbols such as ✓, arrows or box drawing in it is colored as fast as plain text on Windows 11 (Windows 10 draws it as before): in an 850 MB one-line JSON with a ✓ in its notes, without word wrap, Page Down is 6.5 times faster, typing 3.5 times and Undo 7 times, with a third less memory. The current match's text there shows dark on its orange too, as elsewhere.
- Word wrap off, a long row of plain ASCII (a minified file) is laid out only where it shows (both apps): paging through one takes a quarter less time on Windows, half on Linux.
- Every frame does less: what it works out (texts' layouts, line numbers, the matches and the words to spell check on screen) is kept for the next while it's the same. Windows draws a frame 20-28% faster with the find bar open or spell check on, typing in a JSON with the structure panel 25% faster; on Linux the tab strip is drawn again only when it changes.
- Changing the line endings of a big file is three times faster (400 MB: a quarter of a second).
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
