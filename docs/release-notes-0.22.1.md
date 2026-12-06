## Slate 0.22.1

**Download:** on Windows, `Slate.exe` below (64-bit Windows 10 or 11, signed); Slate 0.2.0 or newer offers this update in its status bar by itself. On Linux, Slate installed from its package updates with `sudo apt upgrade`; to install it, see the [README](https://github.com/jamesccupps/Slate#linux-and-raspberry-pi).

Two fixes for Linux, found trying 0.22.0 on a desktop. Windows is the same as 0.22.0.

### Fixed
- **Alt+Down in the find box** opens the list of what Enter does, as the tooltip says (Linux). It moved a line of the text down instead, and Alt+Up moved one up: they're the keys for moving lines, which ran first. In the find bar's boxes they no longer move the text's lines; Edit → Lines → Move up / Move down still do.
- **Search again marks every match** in its new lines at once (Linux): a match past where the old list ended wasn't marked until something drew the window again. The same for a tab of matching lines made again.
