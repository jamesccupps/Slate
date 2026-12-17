## Slate 0.25.0 beta 3 (0.24.93)

**A beta:** what 0.25.0 will bring, to try before it's released. It's a pre-release: Slate's own updates, the Microsoft Store, winget, Scoop, Chocolatey, the website and apt don't offer it, and 0.25.0 replaces it by itself when it's out.

- **Windows:** with *Settings → Get beta versions* on, Slate offers this beta by itself; or download `Slate.exe` below (signed) and run it.
- **Linux:** `sudo apt install ./slate-linux-amd64.deb` (or `-arm64`) from below. 0.25.0 comes through `sudo apt upgrade` as usual; to go back sooner, `sudo apt install --allow-downgrades slate=0.24.0`.

The split, as Gavin asked after trying it (discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)), and closing HTML tags as you type (Mike's ask, discussion [#2](https://github.com/jamesccupps/Slate/discussions/2)). On Windows and Linux.

### Since beta 2
Gavin's second round on the split (discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)):
- **One mark for the view you're typing in.** The other view is dimmed a little, and the line that ran along the top of your view is gone, so it no longer sits right under the tab's underline (most noticeable with the tabs in the title bar and the menu bar hidden). In high contrast nothing is dimmed, and the line along the top stays.
- **Show beside is on every tab's menu**, including the tab you're on and Found and matching-lines tabs: it lists the other tabs, and the one you pick goes beside the tab you right-clicked.
- **Two files side by side follow the tab strip:** the file whose tab comes first is on the left (or above), so each tab sits on its view's side.

### New
- **A split belongs to its file.** Pick another tab, open a file or make a new tab, and it's shown alone, the whole window wide; go back to the split file and its split comes back as you left it: both places, and the view you were in. Each split file keeps its own, and they come back with your tabs the next time Slate starts.
- **Two files side by side:** right-click a tab and choose **Show beside**, then the tab to show it next to. The two then act as one split: pick either tab and both come back.
- **Find in all tabs, Find in files and Matching lines from a split** show their results in the view you're in, beside the file. Close the results and that view shows what it had again, at the same place, and the split stays.
- **Settings → Close HTML and XML tags as you type** (on by default): typing the `>` of `<div class="x">` adds `</div>` after the cursor, and typing `</` finishes the tag that's still open. Not after `/>`, for HTML's elements that never close (`<br>`, `<img>` and the like), or in a comment, a script or a style. Undo takes away what was added and leaves what you typed.

### Better
- **The scrollbar's thumb keeps one size** all through a file. It was sized by how much of the file's bytes were on screen, so it shrank over a run of short lines (one character each, say) and grew again over long ones. Now, once Slate has counted the lines, it's the rows on screen out of the file's rows, the same wherever you are; while a big file's lines are still being counted, it's sized by bytes as before. If you liked the old way (the thumb showing how dense the text on screen is), **Settings → Size the scrollbar by the text on screen** brings it back; it's off to begin with.
- While the split shows, the tab you're typing in is underlined in the accent color and the other view is dimmed. The other view's tab is still highlighted, without an underline.

### Coming later
A tab bar for each view of the split, with tabs you can drag from one to the other and a find bar in each view (Gavin's suggestion), is on the roadmap for after 0.25.0.
