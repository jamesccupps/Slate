## Slate 0.21.0

**Download:** on Windows, `Slate.exe` below (64-bit Windows 10 or 11, signed); Slate 0.2.0 or newer offers this update in its status bar by itself. On Linux, Slate installed from its package updates with `sudo apt upgrade`; to install it, see the [README](https://github.com/jamesccupps/Slate#linux-and-raspberry-pi).

Markdown's headings in the structure panel (issue #20), on Windows and Linux.

### New
- **Markdown structure panel** (View → Markdown structure panel, Ctrl+Shift+O): the headings of a Markdown file as a tree, both kinds (`# Title` and a line underlined with `===` or `---`), each under the one it comes under. A click on one goes there, and a section's arrow (or a double-click) closes and opens it. The heading the cursor is in is marked as you move, and a closed section it's in opens while it's there. Lines that only look like headings aren't listed: those in code blocks, in a front matter at the top, or in an HTML comment.
- **Go to line takes a heading** in a Markdown file: type its text (any case, the start of it is enough) to go there.
