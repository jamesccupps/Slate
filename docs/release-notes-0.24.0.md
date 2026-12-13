## Slate 0.24.0

**Download:** on Windows, `Slate.exe` below (64-bit Windows 10 or 11, signed); Slate 0.2.0 or newer offers this update in its status bar by itself. On Linux, Slate installed from its package updates with `sudo apt upgrade`; to install it, see the [README](https://github.com/jamesccupps/Slate#linux-and-raspberry-pi). Slate is also in winget: `winget install JamesCupps.Slate`.

Two views of your text, and joining lines (issue [#28](https://github.com/jamesccupps/Slate/issues/28) and discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)), on Windows and Linux.

### New
- **View → Split → Split right** (Ctrl+\\) shows the text in two views side by side; **Split down** puts one above the other. Each view has its own cursor, selection and place in the text.
- Both views can show the same file: an edit in one shows in the other at once, and the other one doesn't scroll when lines are added or taken away above what it shows. Or each can show a file of its own: pick another tab, open a file or make a new tab, and it goes in the view you're in, while the other view keeps what it shows.
- **F6** (or a click) moves to the other view. Clicking the tab the other view shows moves there too; that tab is marked on the tab strip.
- **Ctrl+W** closes the view you're in (its tab stays open), and the other view has the whole window again. View → Split → Close the other view keeps the one you're in. A tab's own Close (its ×, or its right-click menu) still closes the tab.
- Drag the bar between the views to make one bigger (a double-click on it puts it back in the middle), or use **Alt+=** and **Alt+-**. The wheel over the other view scrolls it without moving to it.
- The split comes back with your tabs the next time Slate starts.
- **Edit → Lines → Join** (Ctrl+J) makes the selected lines one line: the spaces and tabs where they meet go, blank lines go, and one space goes between them; the first line keeps its indentation. With nothing selected, it joins the line you're on with the next. One Undo puts the lines back.
- Every new command is in Help → Keyboard shortcuts, and its keys can be changed in Settings → Change keyboard shortcuts….
