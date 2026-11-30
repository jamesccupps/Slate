## Slate 0.20.1

**Download:** on Windows, `Slate.exe` below (64-bit Windows 10 or 11, signed); Slate 0.2.0 or newer offers this update in its status bar by itself. On Linux, Slate installed from its package updates with `sudo apt upgrade`; to install it, see the [README](https://github.com/jamesccupps/Slate#linux-and-raspberry-pi).

Two small fixes for things noticed in 0.20.0.

### Windows and Linux
- **Tooltips name your own keys.** The find bar's Next match, Previous match and matching-lines buttons (and on Windows also New tab, Close tab, Replace, the structure panel, Go to line and Reset zoom) said the keys Slate comes with, even after the shortcuts file gave those commands other keys or none. They now say the keys you chose.
- **No line numbers in a tab of results.** The tabs that Find in all tabs and Find in files make no longer show line numbers beside their lines, as each line already says the file and line it's from. A tab of matching lines (View → Show only matching lines) keeps its numbers, those of the lines in the file.
