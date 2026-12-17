## Slate 0.25.0 beta 4 (0.24.94)

**A beta:** what 0.25.0 will bring, to try before it's released. It's a pre-release: Slate's own updates, the Microsoft Store, winget, Scoop, Chocolatey, the website and apt don't offer it, and 0.25.0 replaces it by itself when it's out.

- **Windows:** with *Settings → Get beta versions* on, Slate offers this beta by itself; or download `Slate.exe` below (signed) and run it.
- **Linux:** `sudo apt install ./slate-linux-amd64.deb` (or `-arm64`) from below. 0.25.0 comes through `sudo apt upgrade` as usual; to go back sooner, `sudo apt install --allow-downgrades slate=0.24.0`.

The split, as Gavin asked after trying it (discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)), and closing HTML tags as you type (Mike's ask, discussion [#2](https://github.com/jamesccupps/Slate/discussions/2)). On Windows and Linux.

### Since beta 3
Five more of Gavin's:
- **Settings → Drag selected text to move it** (issue [#29](https://github.com/jamesccupps/Slate/issues/29)). On, as before and as in most editors, pressing inside the selection and dragging moves the text (Ctrl copies it). Turn it off and a press inside the selection starts a new selection there, like anywhere else, so you can select part of what's selected.
- **The current line stays highlighted while you type in the find bar** (discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)), to find, replace, filter the lines or go to a line, so you can still see where you are and, in a split, which view the find bar works on. On Linux the other view of a split no longer highlights its current line either, so on both systems only the view you're in has it.
- **Ctrl+drag adds a selection** with multiple cursors on (issue [#30](https://github.com/jamesccupps/Slate/issues/30)): where Ctrl+click adds a cursor, keep the button down and drag to select from there, as many times as you like; the others stay. One dragged over another becomes one with it.
- **Windows, with the menu bar hidden:** after Alt shows it, clicking one of its menus opens that menu (issue [#31](https://github.com/jamesccupps/Slate/issues/31)). The click used to hide the bar first and then land on whatever had been under it.
- **Windows: the dot of an unsaved tab stays** while the mouse is on its close button (issue [#33](https://github.com/jamesccupps/Slate/issues/33)), and shows beside the close button on an unsaved tab the mouse is over, where the button used to take its place.

### New
- **A split belongs to its file.** Pick another tab, open a file or make a new tab, and it's shown alone, the whole window wide; go back to the split file and its split comes back as you left it: both places, and the view you were in. Each split file keeps its own, and they come back with your tabs the next time Slate starts.
- **Two files side by side:** right-click any tab and choose **Show beside**, then the tab to show it next to; the file whose tab comes first goes on the left (or above). The two then act as one split: pick either tab and both come back.
- **Find in all tabs, Find in files and Matching lines from a split** show their results in the view you're in, beside the file. Close the results and that view shows what it had again, at the same place, and the split stays.
- **Settings → Close HTML and XML tags as you type** (on by default): typing the `>` of `<div class="x">` adds `</div>` after the cursor, and typing `</` finishes the tag that's still open. Not after `/>`, for HTML's elements that never close (`<br>`, `<img>` and the like), or in a comment, a script or a style. Undo takes away what was added and leaves what you typed.
- **Settings → Drag selected text to move it**, on by default (see above).
- **Ctrl+drag** with multiple cursors on adds one more selection (see above).

### Better
- **The scrollbar's thumb keeps one size** all through a file. It was sized by how much of the file's bytes were on screen, so it shrank over a run of short lines (one character each, say) and grew again over long ones. Now, once Slate has counted the lines, it's the rows on screen out of the file's rows, the same wherever you are; while a big file's lines are still being counted, it's sized by bytes as before. If you liked the old way (the thumb showing how dense the text on screen is), **Settings → Size the scrollbar by the text on screen** brings it back; it's off to begin with.
- **One mark for the view you're typing in:** while the split shows, the other view is dimmed a little (in high contrast, a line in the accent color runs along the top of yours instead), and your view's tab is underlined in the accent color. The other view's tab is still highlighted, without an underline.
- The current line stays highlighted while the find bar has the keyboard, and only the view you're in has it.
- Windows: with the menu bar hidden and shown with Alt, a click on one of its menus opens it.
- Windows: an unsaved tab's dot no longer goes away while the mouse is on the tab or its close button.

### Coming later
A tab bar for each view of the split, with tabs you can drag from one to the other and a find bar in each view (Gavin's suggestion), is on the roadmap for after 0.25.0, with Word wrap and zoom for each view (issue [#32](https://github.com/jamesccupps/Slate/issues/32)).
