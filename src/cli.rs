//! The command line's own answers: `slate --version` and `slate --help` (both apps), and the switches each knows.

/// What `slate --version` prints.
pub fn version_text() -> String {
    format!("Slate {}\n", env!("CARGO_PKG_VERSION"))
}

/// What `slate --help` prints.
pub fn help_text() -> String {
    let mut s = format!(
        "Slate {}: a fast, simple text editor that opens files of any size.\n\
         \n\
         Usage: slate [switches] [--] [files]\n\
         \n\
         \x20 <file>:<line>[:<column>]  Open the file at that line (and column)\n\
         \x20 -                         Open the text piped in (standard input) in a new tab\n\
         \x20 --read-only               Open the files read only\n\
         \x20 --wait                    Return once the tabs opened for this are closed (git's core.editor)\n\
         \x20 --insert <file>           Put the file's text in at the cursor of the Slate running, as a paste\n\
         \x20 --insert -                The same with the text piped in, less one line break at its end\n\
         \x20 --version                 Print Slate's version\n\
         \x20 --help                    Print this\n\
         \x20 --                        Only files after this, also names that start with -\n",
        env!("CARGO_PKG_VERSION")
    );
    if cfg!(windows) {
        s.push_str(
            "\n\
             \x20 --install                 Set Slate up for this user without asking (winget, scripts)\n\
             \x20 --unassociate             Stop opening files with Slate\n\
             \x20 --uninstall [--quiet]     Remove Slate\n",
        );
    }
    s.push_str("\nhttps://github.com/jamesccupps/Slate\n");
    s
}

/// The first argument (before a `--`) that looks like a switch but isn't one of `known`, or a lone `-`.
pub fn unknown_switch<'a>(args: &'a [String], known: &[&str]) -> Option<&'a str> {
    args.iter().take_while(|a| *a != "--").map(String::as_str).find(|a| a.starts_with('-') && *a != "-" && !known.contains(a))
}

/// Where `--insert` is in `args` (switches only, before any `--`; its file, or `-`, comes after it). An error to
/// print when nothing comes after it or it's there twice.
pub fn find_insert(args: &[String]) -> Result<Option<usize>, String> {
    let mut at = args.iter().take_while(|a| *a != "--").enumerate().filter(|(_, a)| *a == "--insert").map(|(i, _)| i);
    let Some(i) = at.next() else { return Ok(None) };
    if at.next().is_some() {
        return Err("--insert can be given once".into());
    }
    match args.get(i + 1) {
        Some(f) if f != "--" => Ok(Some(i)),
        _ => Err("--insert needs a file after it (or - for the text piped in)".into()),
    }
}

/// The most `--insert` takes: what a document holds in memory.
pub const INSERT_MAX: u64 = crate::core::io::MEM_LIMIT;

/// What `slate --insert <file>` puts in (`None`: `-`, standard input), read by the Slate started for it (the window
/// never waits for a slow drive or a pipe): `insert_text`. An error to print: no such file, not text, too big.
pub fn read_insert(file: Option<&std::path::Path>) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let Some(f) = file else {
        let mut data = Vec::new();
        let read = std::io::stdin().lock().take(INSERT_MAX + 1).read_to_end(&mut data);
        read.map_err(|e| format!("can't insert the text piped in: {e}"))?;
        return insert_text(data, true).map_err(|why| format!("can't insert the text piped in: {why}"));
    };
    let fail = |why: String| format!("can't insert {}: {why}", f.display());
    let io_why = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => "there's no such file".to_string(),
        std::io::ErrorKind::PermissionDenied => "access to it was denied".to_string(),
        _ => e.to_string(),
    };
    let m = std::fs::metadata(f).map_err(|e| fail(io_why(e)))?;
    if m.is_dir() {
        return Err(fail("it's a folder".into()));
    }
    if m.len() > INSERT_MAX {
        return Err(fail(format!("it's over {} MB (open it instead)", INSERT_MAX >> 20)));
    }
    let mut data = Vec::new();
    std::fs::File::open(f).and_then(|h| h.take(INSERT_MAX + 1).read_to_end(&mut data)).map_err(|e| fail(io_why(e)))?;
    insert_text(data, false).map_err(fail)
}

/// The bytes read for `--insert` as the text to put in: converted to UTF-8 from the encoding they're in, as opening
/// them would (a byte order mark left out). `piped` (standard input): one line break at the end left out, as `fzf`
/// and `echo` end with one, so a line goes in where the cursor is; a file's text goes in as it is. An error (why)
/// for more than `INSERT_MAX`, or what looks like a program or a picture rather than text.
pub fn insert_text(data: Vec<u8>, piped: bool) -> Result<Vec<u8>, String> {
    if data.len() as u64 > INSERT_MAX {
        return Err(format!("it's over {} MB", INSERT_MAX >> 20));
    }
    if crate::core::io::binary_head(&data, data.len() > 8192) {
        return Err("it doesn't look like text (a program or a picture?)".into());
    }
    let mut text = crate::core::io::decode_bytes(data, None).text;
    if piped {
        let cut = if text.ends_with(b"\r\n") { 2 } else { text.ends_with(b"\n") as usize };
        text.truncate(text.len() - cut);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_are_told_from_files() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let known = ["--read-only", "--wait"];
        assert_eq!(unknown_switch(&v(&["--wait", "notes.txt", "-"]), &known), None);
        assert_eq!(unknown_switch(&v(&["--bogus", "notes.txt"]), &known), Some("--bogus"));
        assert_eq!(unknown_switch(&v(&["-x"]), &known), Some("-x"));
        // after `--`, everything is a file
        assert_eq!(unknown_switch(&v(&["--", "--bogus"]), &known), None);
        assert!(help_text().contains("--read-only") && version_text().starts_with("Slate "));
    }

    #[test]
    fn insert_is_found_once_with_its_file() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(find_insert(&v(&["a.txt"])), Ok(None));
        assert_eq!(find_insert(&v(&["--insert", "t.txt"])), Ok(Some(0)));
        assert_eq!(find_insert(&v(&["a.txt", "--insert", "-"])), Ok(Some(1)));
        // (its file may look like a switch: it's the file)
        assert_eq!(find_insert(&v(&["--insert", "--read-only"])), Ok(Some(0)));
        assert!(find_insert(&v(&["--insert"])).is_err());
        assert!(find_insert(&v(&["--insert", "--"])).is_err());
        assert!(find_insert(&v(&["--insert", "a", "--insert", "b"])).is_err());
        // after `--` it's a file named that
        assert_eq!(find_insert(&v(&["--", "--insert"])), Ok(None));
        assert!(help_text().contains("--insert <file>"));
    }

    #[test]
    fn inserted_text_is_converted_and_checked() {
        let t = |b: &[u8], piped| insert_text(b.to_vec(), piped);
        assert_eq!(t(b"a\nb\n", false).unwrap(), b"a\nb\n");
        // piped: one line break off its end, no more
        assert_eq!(t(b"line\n", true).unwrap(), b"line");
        assert_eq!(t(b"line\r\n", true).unwrap(), b"line");
        assert_eq!(t(b"a\n\n", true).unwrap(), b"a\n");
        assert_eq!(t(b"", true).unwrap(), b"");
        // UTF-8's byte order mark left out; UTF-16 (with or without one) converted
        assert_eq!(t(b"\xEF\xBB\xBFcaf\xC3\xA9", false).unwrap(), "café".as_bytes());
        let le: Vec<u8> = [0xFF, 0xFE].into_iter().chain("héllo\r\n".encode_utf16().flat_map(|u| u.to_le_bytes())).collect();
        assert_eq!(t(&le, true).unwrap(), "héllo".as_bytes());
        let be: Vec<u8> = "plain ASCII text, long enough".encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
        assert_eq!(t(&be, false).unwrap(), b"plain ASCII text, long enough");
        // not text
        assert!(t(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", false).is_err());
        assert!(t(&[0u8; 9000], false).is_err());
    }

    #[test]
    fn insert_reads_the_file_or_says_why_not() {
        let dir = std::env::temp_dir().join(format!("slate-cli-insert-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("t.txt");
        std::fs::write(&f, b"<template>\n").unwrap();
        assert_eq!(read_insert(Some(&f)).unwrap(), b"<template>\n");
        let e = read_insert(Some(&dir.join("none.txt"))).unwrap_err();
        assert!(e.contains("none.txt") && e.contains("no such file"), "{e}");
        assert!(read_insert(Some(&dir)).unwrap_err().contains("folder"));
        // too big: said before reading any of it
        let big = dir.join("big.txt");
        std::fs::File::create(&big).unwrap().set_len(INSERT_MAX + 1).unwrap();
        assert!(read_insert(Some(&big)).unwrap_err().contains("over 64 MB"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
