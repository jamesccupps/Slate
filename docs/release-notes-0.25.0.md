## Slate 0.25.0

**Download:** on Windows, `Slate.exe` below (64-bit Windows 10 or 11, signed); Slate 0.2.0 or newer offers this update in its status bar by itself. On Linux, Slate installed from its package updates with `sudo apt upgrade`; to install it, see the [README](https://github.com/jamesccupps/Slate#linux-and-raspberry-pi). Slate is also in the [Microsoft Store](https://apps.microsoft.com/detail/XP9M7CBVGZVGD3), winget (`winget install JamesCupps.Slate`), Chocolatey (`choco install slate`) and Scoop.

The split, as Gavin asked after trying it in 0.24.0 (discussion [#27](https://github.com/jamesccupps/Slate/discussions/27), issues [#29](https://github.com/jamesccupps/Slate/issues/29) to [#33](https://github.com/jamesccupps/Slate/issues/33)), and closing HTML and XML tags as you type (Mike's ask, discussion [#2](https://github.com/jamesccupps/Slate/discussions/2)). On Windows and Linux. Thanks to both for trying the five betas.

### New
- **A split belongs to its file.** Pick another tab, open a file or make a new tab, and it's shown alone, the whole window wide; go back to the split file and its split comes back as you left it: both places, and the view you were in. Each split file keeps its own, and they come back with your tabs the next time Slate starts.
- **Two files side by side:** right-click any tab and choose **Show beside**, then the tab to show it next to; the file whose tab comes first goes on the left (or above). The two then act as one split: pick either tab and both come back.
- **Find in all tabs, Find in files and Matching lines from a split** show their results in the view you're in, beside the file. Close the results and that view shows what it had again, at the same place, and the split stays.
- **Settings → Close HTML and XML tags as you type** (on by default): typing the `>` of `<div class="x">` adds `</div>` after the cursor, and typing `</` finishes the tag that's still open. Not after `/>`, for HTML's elements that never close (`<br>`, `<img>` and the like), or in a comment, a script or a style. Undo takes away what was added and leaves what you typed.
- **Settings → Drag selected text to move it** (issue [#29](https://github.com/jamesccupps/Slate/issues/29)). On, as before and as in most editors, pressing inside the selection and dragging moves the text (Ctrl copies it). Turn it off and a press inside the selection starts a new selection there, like anywhere else, so you can select part of what's selected.
- **Ctrl+drag adds a selection** with multiple cursors on (issue [#30](https://github.com/jamesccupps/Slate/issues/30)): where Ctrl+click adds a cursor, keep the button down and drag to select from there, as many times as you like; the others stay. One dragged over another becomes one with it.

### Better
- **The scrollbar's thumb keeps one size** all through a file. It was sized by how much of the file's bytes were on screen, so it shrank over a run of short lines (one character each, say) and grew again over long ones. Now, once Slate has counted the lines, it's the rows on screen out of the file's rows, the same wherever you are; while a big file's lines are still being counted, it's sized by bytes as before. If you liked the old way (the thumb showing how dense the text on screen is), **Settings → Size the scrollbar by the text on screen** brings it back; it's off to begin with.
- **One mark for the view you're typing in:** while the split shows, the other view is dimmed a little (in high contrast, a line in the accent color runs along the top of yours instead), and your view's tab is underlined in the accent color. The other view's tab is still highlighted, without an underline.
- **The current line stays highlighted while you type in the find bar** (discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)), to find, replace, filter the lines or go to a line, so you can still see where you are and, in a split, which view the find bar works on. Only the view you're in has it (on Linux the other view had one too).
- Windows: the dot of an unsaved tab stays while the mouse is on the tab or its close button (issue [#33](https://github.com/jamesccupps/Slate/issues/33)); it shows beside the close button, where the button used to take its place.

### Fixed
- **Format → Indentation stays as you set it for a tab** when Slate starts again (Mike, discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)). A tab whose text was indented with spaces and was set to Tabs came back with spaces: its indentation was worked out from its text again.
- Windows, with the menu bar hidden: after Alt shows it, clicking one of its menus opens that menu (issue [#31](https://github.com/jamesccupps/Slate/issues/31)). The click used to hide the bar first and then land on whatever had been under it.

### Next
A tab bar for each view of the split, with tabs you can drag from one to the other and a find bar in each view (Gavin's suggestion), and Word wrap and zoom for each view (issue [#32](https://github.com/jamesccupps/Slate/issues/32)), are planned for 0.26.0. With *Settings → Get beta versions* on (Windows), its betas are offered as they come.
