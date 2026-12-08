## Slate 0.22.2

**Download:** on Windows, `Slate.exe` below (64-bit Windows 10 or 11, signed); Slate 0.2.0 or newer offers this update in its status bar by itself. On Linux, Slate installed from its package updates with `sudo apt upgrade`; to install it, see the [README](https://github.com/jamesccupps/Slate#linux-and-raspberry-pi).

One fix to the find bar, on Windows and Linux.

### Fixed
- **No "No results" while you type a search for Find in all tabs or Find in files** ([#25](https://github.com/jamesccupps/Slate/issues/25)). With Enter set to either one, the find box still searched the tab you were in as you typed, so a red *No results* only meant "not in this tab", and the cursor jumped to a match there. Now typing doesn't search the tab you're in: the cursor stays where it is, and nothing is counted or marked until you press Enter. The results tab then says how many lines it found, "0 lines" included. The arrows next to the box (and Shift+Enter) still find in the tab you're in, and count its matches from then on.

### Behind the scenes
- serde_json, the library that reads and writes Slate's own settings and session files, updated to 1.0.157 for three new security advisories (RUSTSEC-2026-0649, -0650 and -0659). Slate doesn't read the files you open with it.
