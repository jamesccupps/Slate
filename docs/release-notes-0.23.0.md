## Slate 0.23.0

**Download:** on Windows, `Slate.exe` below (64-bit Windows 10 or 11, signed); Slate 0.2.0 or newer offers this update in its status bar by itself. On Linux, Slate installed from its package updates with `sudo apt upgrade`; to install it, see the [README](https://github.com/jamesccupps/Slate#linux-and-raspberry-pi). Slate is also in winget: `winget install JamesCupps.Slate`.

Scripts can put text in where you're typing (discussion [#26](https://github.com/jamesccupps/Slate/discussions/26)), on Windows and Linux.

### New
- **`slate --insert <file>`** puts the file's text in the Slate that's running, at the cursor of the tab you're in, as a paste would: it replaces the selection, goes in at every cursor when there are several, and one Undo takes it out. The text is converted from the encoding the file is in (UTF-8, UTF-16 or ANSI, its byte order mark left out) and takes the tab's line breaks.
- **`slate --insert -`** does the same with the text piped in, less one line break at its end, so a line from a picker goes in where the cursor is: `fzf < snippets.txt | slate --insert -`.
- A batch file, a PowerShell or shell script, or a hotkey tool can use it to insert templates and snippets: the command line is how scripts drive Slate.
- If the tab you're in can't be changed (it's read only, or still opening), the text goes in a new tab and the status bar says why. If no Slate is running, one starts with the text in a new tab.
- If the file can't be inserted (it isn't there, it's a folder, it isn't text, or it's over 64 MB), `slate` says why where it was run and ends with exit code 1. Nothing is sent.
- The file is read by the `slate` you started, never by the window, so a file on a slow network drive doesn't hold the window up.
