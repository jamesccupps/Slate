## Slate 0.26.0 beta 3 (0.25.93)

**A beta:** what 0.26.0 will bring, to try before it's released. It's a pre-release: Slate's own updates, the Microsoft Store, winget, Scoop, Chocolatey, the website and apt don't offer it, and 0.26.0 replaces it by itself when it's out.

- **Windows:** with *Settings → Get beta versions* on, Slate offers this beta by itself; or download `Slate.exe` below (signed) and run it.
- **Linux:** `sudo apt install ./slate-linux-amd64.deb` (or `-arm64`) from below. 0.26.0 comes through `sudo apt upgrade` as usual; to go back sooner, `sudo apt install --allow-downgrades slate=0.25.0`.

The split view is easier to find and to start. On Windows and Linux. What the betas before brought is in their notes: [beta 1](https://github.com/jamesccupps/Slate/releases/tag/v0.25.91) (a tab bar for each view, word wrap and zoom for each view) and [beta 2](https://github.com/jamesccupps/Slate/releases/tag/v0.25.92) (two panes that keep their tabs, results in the other pane).

### New
- **Drag a tab onto the left or right half of the text** to open the split view with it there. The half it goes to is highlighted while you hold it, and the other side shows the file you were in. With the panes one above the other, it's the upper or the lower half. Esc gives it up.
- **A tab that's split in two has a small mark** before its name, also while you're in another tab, so you can see which one brings its split back.

### Changed
- **The menus say what each split is.** *View → Panes* is now **View → Split view**: two files, each side with its own tabs (Ctrl+Shift+\). *View → Split* is now **View → Split this tab**: one file twice (Ctrl+\). The keys and the commands' names in `shortcuts.txt` are the same.
- **The split view opens with an empty tab beside your tabs,** where beta 2 moved one of them across. Open a file there or drag a tab over and the empty one goes; close the split view without using it and it goes too.

### Better
- **A tab dragged out of a pane leaves it showing the file you were in before,** not the tab's neighbor.
- *Move this tab to the other pane* can have a key of its own (`move-to-other-view` in *Settings → Change keyboard shortcuts…*).
