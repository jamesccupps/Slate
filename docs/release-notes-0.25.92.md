## Slate 0.26.0 beta 2 (0.25.92)

**A beta:** what 0.26.0 will bring, to try before it's released. It's a pre-release: Slate's own updates, the Microsoft Store, winget, Scoop, Chocolatey, the website and apt don't offer it, and 0.26.0 replaces it by itself when it's out.

- **Windows:** with *Settings → Get beta versions* on, Slate offers this beta by itself; or download `Slate.exe` below (signed) and run it.
- **Linux:** `sudo apt install ./slate-linux-amd64.deb` (or `-arm64`) from below. 0.26.0 comes through `sudo apt upgrade` as usual; to go back sooner, `sudo apt install --allow-downgrades slate=0.25.0`.

Two panes get a place of their own, as Gavin suggested after trying [beta 1](https://github.com/jamesccupps/Slate/releases/tag/v0.25.91) (discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)). On Windows and Linux. What beta 1 brought (a tab bar for each view, word wrap and zoom for each view) is in its notes.

### New
- **View → Panes: two files, each pane with its own tabs,** apart from *View → Split*, which shows one file twice. **Two panes** (Ctrl+Shift+\) opens them and closes them. Closed, all the tabs are in one bar; open them again and **every tab goes back to the side it was on**, each pane showing what it showed, at the size it had. Slate remembers that the next time it starts, too. The first time, you get the tab you're in and the one next to it; with only one tab, an empty one opens beside it.
- **Swap sides** puts the left pane on the right (or the upper one below), with its tabs, size, word wrap and zoom. **Side by side** and **One above the other** change the way the panes lie.
- **Settings → Open results in the other pane.** With two panes, *Find in all tabs* and *Find in files* list what they found, and *Show only matching lines* its lines, in the pane beside the one you're searching from. Press Enter on a result and a file that isn't open yet opens beside the list.

### Better
- **Dragging a tab shows what will happen.** The tab you hold is outlined and the pointer changes. Over the other pane, a mark shows where the tab will land, and it moves when you let go (beta 1 moved it as soon as the pointer got there). Drop it on the pane's text and it goes to the end of that pane's tabs. Esc gives the drag up.
- **Ctrl+\ no longer closes the panes.** With two files side by side, *Split right* put all the tabs back in one bar, with no way back. Split is for one file now, and says so while two panes are open.

### Fixed
- **Linux: your own shortcuts with Shift and a symbol** (`Ctrl+Shift+/`, say, in *Settings → Change keyboard shortcuts…*) did nothing, as the keyboard sends another character with Shift. They work now, whatever the keyboard's layout.

### Changed
- A tab's menu says **Move to the other pane** (it was *Move to the other view*), and that item has moved from *View → Split* to *View → Panes*.
