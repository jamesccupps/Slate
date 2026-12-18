## Slate 0.26.0 beta 1 (0.25.91)

**A beta:** what 0.26.0 will bring, to try before it's released. It's a pre-release: Slate's own updates, the Microsoft Store, winget, Scoop, Chocolatey, the website and apt don't offer it, and 0.26.0 replaces it by itself when it's out.

- **Windows:** with *Settings → Get beta versions* on, Slate offers this beta by itself; or download `Slate.exe` below (signed) and run it.
- **Linux:** `sudo apt install ./slate-linux-amd64.deb` (or `-arm64`) from below. 0.26.0 comes through `sudo apt upgrade` as usual; to go back sooner, `sudo apt install --allow-downgrades slate=0.25.0`.

The first part of what's next for the split, from Gavin's issue [#32](https://github.com/jamesccupps/Slate/issues/32). On Windows and Linux.

### New
- **Word wrap and zoom for each view of the split.** With the split showing, *View → Word wrap* (Alt+Z) and the zoom (Ctrl+Plus, Ctrl+Minus, Ctrl+0) change the view you're typing in and leave the other as it is: wrap one view and not the other, or zoom one out to see more of the file at once. Ctrl+wheel zooms the view under the mouse. Each view keeps its own when you switch between them (F6) and when the split is put aside and comes back, and the split keeps them the next time Slate starts. The status bar and the View menu show the view you're in. With one view, nothing changes: word wrap and the zoom are your settings, for every tab, as before, and a new split's two views start with them. When the split closes, the view that stays goes back to your settings.

### Better
- **Reopen closed tab (Ctrl+Shift+T) keeps a tab's language and indentation** if you picked them (*Format → Language*, *Format → Indentation*), as a restart has since 0.25.0. It used to work them out from the file again.

### Coming next
A tab bar for each view of the split, with tabs you can drag from one to the other and a find bar in each view (Gavin's suggestion in discussion [#27](https://github.com/jamesccupps/Slate/discussions/27)), in a later beta.
