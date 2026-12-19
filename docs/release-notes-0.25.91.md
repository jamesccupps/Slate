## Slate 0.26.0 beta 1 (0.25.91)

**A beta:** what 0.26.0 will bring, to try before it's released. It's a pre-release: Slate's own updates, the Microsoft Store, winget, Scoop, Chocolatey, the website and apt don't offer it, and 0.26.0 replaces it by itself when it's out.

- **Windows:** with *Settings → Get beta versions* on, Slate offers this beta by itself; or download `Slate.exe` below (signed) and run it.
- **Linux:** `sudo apt install ./slate-linux-amd64.deb` (or `-arm64`) from below. 0.26.0 comes through `sudo apt upgrade` as usual; to go back sooner, `sudo apt install --allow-downgrades slate=0.25.0`.

What's next for the split, from Gavin's suggestions (discussion [#27](https://github.com/jamesccupps/Slate/discussions/27) and issue [#32](https://github.com/jamesccupps/Slate/issues/32)). On Windows and Linux.

### New
- **A tab bar for each view.** Two files side by side now each have their own tab bar, over their own view: side by side, the two bars share the top of the window, split where the views meet; one above the other, the lower view's bar sits on top of it. Pick a tab in a bar and it shows in that view, and the other view stays as it is. To start, right-click a tab and choose **Move to the other view** (also in *View → Split*), or **Show beside** and the tab to put next to it, or drag a tab from one bar to the other; a tab dragged along its bar changes places with the tabs it passes, on Linux too now. A new tab, a file you open and Find in all tabs' results go into the bar you're in. Ctrl+Tab, *Close others* and *Close tabs to the right* stay in that bar. Closing a view's tab shows the next tab of its bar there; when a bar's last tab closes or moves away, you're back to one bar. *View → Split → Close the other view* puts all the tabs back in one bar. Slate keeps both bars and their tabs the next time it starts. One file in both views (*Split right*, Ctrl+\\) still has one tab, in one bar, as before.
- **The find bar sits over the view you're typing in** while there's a tab bar for each view (at its top, or at its foot with *Settings → Find bar → At the bottom*), and moves with you to the other view.
- **Word wrap and zoom for each view of the split.** With the split showing, *View → Word wrap* (Alt+Z) and the zoom (Ctrl+Plus, Ctrl+Minus, Ctrl+0) change the view you're typing in and leave the other as it is: wrap one view and not the other, or zoom one out to see more of the file at once. Ctrl+wheel zooms the view under the mouse. Each view keeps its own when you switch between them (F6) and when the split is put aside and comes back, and the split keeps them the next time Slate starts. The status bar and the View menu show the view you're in. With one view, nothing changes: word wrap and the zoom are your settings, for every tab, as before, and a new split's two views start with them. When the split closes, the view that stays goes back to your settings.

### Better
- **Reopen closed tab (Ctrl+Shift+T) keeps a tab's language and indentation** if you picked them (*Format → Language*, *Format → Indentation*), as a restart has since 0.25.0. It used to work them out from the file again.

### Changed
- **Show beside** puts the tab you pick into a tab bar of its own over the other view, where 0.25 kept both tabs in the one strip.
