//! Opening and saving files.
//!
//! Small files (up to `MEM_LIMIT`) are read into memory and the file is closed again, like Notepad. Bigger files
//! are read on demand straight from disk, so even multi-GB files open instantly; their newline index is built in
//! the background. Files in UTF-16 or the ANSI code page are converted to UTF-8 when opened (big ones into a
//! self-deleting temp file) and converted back when saved. All of opening (`open`, `reload`) is meant for another
//! thread: anything that asks the file system can take long on a network drive.
//!
//! A file is only taken as ANSI if its text converts back to exactly its bytes; otherwise it stays UTF-8, where
//! every byte is kept as it is.
//!
//! Saving writes a hidden temp file next to the target and then swaps it into place with a POSIX-semantics
//! rename, which works even while Slate still reads the old file (big files, undo history): open handles keep
//! seeing the old content. Where that rename isn't supported (network shares, FAT drives) a plain rename is
//! tried, and for a file Slate still has open, ReplaceFile. On Linux a rename is all it takes (it's atomic, and
//! open files keep reading the old one); the new file gets the old one's permissions and owner where it may. A
//! failed or cancelled save leaves the original untouched. Saving refuses to write text that ANSI can't hold (unless asked to) and text read from a file
//! another program has written into meanwhile (see `Source::changed_in_place`).

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::buffer::{Buffer, Snapshot};
use super::document::{DiskInfo, Document};
use super::job::{Ctx, Failure, Job, Notify};
use super::os;
use super::source::{FileId, IndexBuilder, Source, create_temp_file, stamp_of};
use super::text::{
    self, AnsiCheck, AnsiDecoder, AnsiEncoder, Encoding, Utf16Decoder, Utf16Encoder, detect_encoding, detect_eol,
};

/// Files up to this size are read into memory.
pub const MEM_LIMIT: u64 = 64 << 20;
const SAMPLE: u64 = 1 << 20;
/// Opening or saving over what isn't a file (Linux).
#[cfg(unix)]
const NOT_REGULAR: &str = "That isn't a regular file (it's a pipe, a device or a socket).";
const CHUNK: u64 = 4 << 20;

pub enum Loading {
    /// Ready to use.
    Ready(Document),
    /// Usable now; the newline index is being built (see `Document::is_ready`).
    Indexing(Document, Job<bool>),
    /// A big file in another encoding is being converted first.
    Converting(Job<io::Result<Document>>),
}

/// Whether a file looks like a program, image or other binary rather than text: zero bytes near the start, or in
/// one opened as UTF-16 (which the same first 8 KiB decide), a character zero.
pub fn looks_binary(path: &Path) -> bool {
    use std::io::Read;
    let mut head = vec![0u8; 8192];
    let n = File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    binary_head(&head[..n], n == 8192)
}

/// `looks_binary` on the first (up to) 8 KiB of the bytes, `truncated` if more follow.
pub fn binary_head(head: &[u8], truncated: bool) -> bool {
    let head = &head[..head.len().min(8192)];
    match detect_encoding(head, truncated) {
        (Encoding::Utf16Le | Encoding::Utf16Be, bom) => head[bom..].as_chunks::<2>().0.contains(&[0, 0]),
        _ => memchr::memchr(0, head).is_some(),
    }
}

pub fn disk_info(path: &Path) -> Option<DiskInfo> {
    let m = fs::metadata(path).ok()?;
    Some(DiskInfo { len: m.len(), modified: m.modified().ok()? })
}

/// `disk_info`, telling a file that isn't there (Some(None): its folder says so) from one that doesn't answer (None:
/// a network share that dropped, access denied for a moment, a drive or folder that isn't there).
pub fn disk_answer(path: &Path) -> Option<Option<DiskInfo>> {
    match fs::metadata(path) {
        Ok(m) => m.modified().ok().map(|t| Some(DiskInfo { len: m.len(), modified: t })),
        Err(e) if not_there(path, &e) => Some(None),
        Err(_) => None,
    }
}

/// Save's look at its own file just before writing it: the file as it is now, when another program changed it since
/// the document last read or wrote it (`old`) and the user hasn't been told of that change (`seen`: what the look that
/// told them found). A file that isn't there, or doesn't answer, isn't such a change (saving puts it back, or says why
/// it can't). The poll for changes (every 2 s, and when the window comes back) tells of the rest.
pub fn changed_outside(path: &Path, old: Option<DiskInfo>, seen: Option<Option<DiskInfo>>) -> Option<DiskInfo> {
    let old = old?;
    let now = disk_answer(path)??;
    (!old.same(now) && seen != Some(Some(now))).then_some(now)
}

/// Whether `e` (from opening `path`) means the file isn't there any more: not found in a folder that is, or (Windows)
/// a folder on the way isn't there on a fixed disk of this PC (`os::gone_from_local_disk`). A drive or folder that
/// isn't there otherwise (a USB stick, a VHD that isn't attached, a share) may come back, so that doesn't count.
pub fn not_there(path: &Path, e: &io::Error) -> bool {
    (os::is_not_found(e) && path.parent().is_some_and(Path::is_dir)) || os::gone_from_local_disk(path, e)
}

/// Whether opening `path` failed (`e`) for something that may pass by itself: another program has the file, a
/// network drive doesn't answer, a drive or folder isn't there (a USB stick that isn't plugged in).
pub fn transient(path: &Path, e: &io::Error) -> bool {
    if not_there(path, e) {
        return false;
    }
    os::is_not_found(e) || os::is_transient(e)
}

pub use os::free_space;

/// Opening reports its progress in these steps (`Ctx::set`): the file's size isn't known before it starts.
pub const OPEN_STEPS: u64 = 1000;

/// What opening a file came to (`open`, `reload`).
pub struct Opened {
    /// The file it read (see `open_either`).
    pub path: PathBuf,
    pub loading: io::Result<Loading>,
    /// The file's canonical path (to tell whether a tab has it open already under another name).
    pub canon: Option<PathBuf>,
    /// It looks like a binary file (`looks_binary`).
    pub binary: bool,
    /// It isn't there, but its folder is: a new file, which saving creates (if `open` was asked to look).
    pub creatable: bool,
    /// It can't be written (read-only on disk, or another's): its tab opens read only.
    pub read_only: bool,
    /// What EditorConfig says for it (read here, on the job's thread: its folders can be slow to answer).
    pub editorconfig: crate::editorconfig::Props,
}

impl Failure for Opened {
    fn failure(msg: &str) -> Opened {
        let loading = Err(io::Error::other(msg.to_string()));
        Opened { path: PathBuf::new(), loading, canon: None, binary: false, creatable: false, read_only: false, editorconfig: Default::default() }
    }
}

/// Opens `path` for a new tab, with everything that asks the file system, so it can run on another thread (a
/// network drive can take long to answer). `create`: look whether a file that isn't there can be a new one.
pub fn open(path: &Path, notify: Notify, create: bool, ctx: &Ctx) -> Opened {
    let loading = open_with(path, notify, None, None, ctx);
    let there = loading.is_ok();
    let missing = matches!(&loading, Err(e) if e.kind() == io::ErrorKind::NotFound);
    Opened {
        path: path.to_path_buf(),
        loading,
        canon: if there { fs::canonicalize(path).ok() } else { None },
        binary: there && looks_binary(path),
        creatable: create && missing && path.parent().is_some_and(Path::is_dir),
        read_only: there && !os::can_write(path),
        editorconfig: crate::editorconfig::for_file(path),
    }
}

/// `open`, and if `path` isn't there, `or` instead (`notes.txt:120` from a command line: `notes.txt`, at line 120;
/// `create` is for that one).
pub fn open_either(path: &Path, or: &Path, notify: Notify, create: bool, ctx: &Ctx) -> Opened {
    let o = open(path, notify.clone(), false, ctx);
    match &o.loading {
        // (on Windows `notes.txt:120:5` is no name at all: an alternate stream `120` of a type `5`)
        Err(e) if e.kind() == io::ErrorKind::NotFound || os::is_bad_name(e) => open(or, notify, create, ctx),
        _ => o,
    }
}

/// Whether saving `path` keeps who owns it. On Linux a save puts a new file in its place, which is this user's, in this
/// user's group unless the old one's is a group this user is in (`copy_identity` gives it that); only root can give a
/// file away. So a file of another user's that this one may write (a shared group's, an ACL's), or of a group this user
/// isn't in, would change hands: the web server's group, the colleague the file was shared by, losing access. True for a
/// file that isn't there, and on Windows (a new file there gets the old one's permissions).
pub fn owner_kept(path: &Path) -> bool {
    os::owner_kept(path)
}

/// Reads `path` again (see `open_with`), on another thread like `open`.
pub fn reload(path: &Path, notify: Notify, prev: Option<Arc<Source>>, force: Option<Encoding>, ctx: &Ctx) -> Opened {
    let loading = open_with(path, notify, prev, force, ctx);
    let editorconfig = crate::editorconfig::for_file(path);
    Opened { path: path.to_path_buf(), loading, canon: None, binary: false, creatable: false, read_only: false, editorconfig }
}

/// Opens `path`. `prev` is the source of the same file opened earlier (a reload): if the file only grew, its
/// index is reused. `force` overrides the detected encoding. Progress goes to `ctx` (in `OPEN_STEPS`), which can
/// also stop it.
pub fn open_with(
    path: &Path,
    notify: Notify,
    prev: Option<Arc<Source>>,
    force: Option<Encoding>,
    ctx: &Ctx,
) -> io::Result<Loading> {
    let meta = fs::metadata(path)?;
    if meta.is_dir() {
        return Err(io::Error::other("That is a folder, not a file."));
    }
    // (a pipe with no writer would hold the reading thread for ever, and closing the tab couldn't stop it; a device
    // like /dev/zero reads as size 0 and endlessly. /proc's files are regular, size 0, and read to their end.)
    #[cfg(unix)]
    if !meta.file_type().is_file() {
        return Err(io::Error::other(NOT_REGULAR));
    }
    let disk = disk_info(path);
    // (a file that grew past the limit meanwhile, or was replaced by a big one, is read as a big one)
    if meta.len() <= MEM_LIMIT
        && let Some(data) = read_whole(path, MEM_LIMIT, ctx)?
    {
        let mut doc = document_from_bytes_as(data, force);
        doc.path = Some(path.to_path_buf());
        doc.disk = disk;
        return Ok(Loading::Ready(doc));
    }
    let src = Source::open_file(path)?;
    if let Some(prev) = prev {
        if prev.file_path() == Some(path) {
            src.reuse_index_from(&prev);
        }
    }
    let src = Arc::new(src);
    let mut sample = Vec::new();
    src.read_into(0, SAMPLE, &mut sample);
    let truncated = src.len() > SAMPLE;
    let (encoding, bom) = match force {
        Some(e) => (e, if sample.starts_with(e.bom()) { e.bom().len() } else { 0 }),
        None => match detect_encoding(&sample, truncated) {
            (Encoding::Ansi, _) if !text::ansi_fits(&sample, truncated) => (Encoding::Utf8, 0),
            d => d,
        },
    };
    if encoding.is_native() {
        let mut doc = Document::new_pending(src.clone(), bom as u64);
        doc.path = Some(path.to_path_buf());
        doc.encoding = encoding;
        doc.bom = bom > 0;
        doc.eol = detect_eol(&sample[bom..]);
        doc.disk = disk;
        let total = src.len();
        let job = Job::spawn(total, notify, move |ctx| src.build_index(&ctx.cancel, &ctx.progress));
        return Ok(Loading::Indexing(doc, job));
    }
    let path = path.to_path_buf();
    let total = src.len();
    Ok(Loading::Converting(Job::spawn(total, notify, move |ctx| {
        let mut doc = match convert_to_temp(&src, encoding, bom as u64, force.is_none(), ctx) {
            // Detected as ANSI, but further on it doesn't convert to text and back exactly: keep its bytes as they
            // are instead (UTF-8, read straight from the file like any big file).
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                if !src.build_index(&ctx.cancel, &ctx.progress) {
                    let why = src.index_error().unwrap_or_else(|| "cancelled".into());
                    return Err(io::Error::other(why));
                }
                let mut doc = Document::new_pending(src.clone(), 0);
                doc.eol = detect_eol(&sample);
                doc
            }
            r => r?,
        };
        doc.path = Some(path);
        doc.disk = disk;
        Ok(doc)
    })))
}

/// All of a file's bytes, read a part at a time (for progress, and to stop when the tab is closed meanwhile).
/// None: it's bigger than `limit` (now).
fn read_whole(path: &Path, limit: u64, ctx: &Ctx) -> io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    if len > limit {
        return Ok(None);
    }
    let mut data = Vec::new();
    data.try_reserve_exact(len as usize).map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    loop {
        if ctx.cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // (no more than the limit, and one byte to tell it grew past it)
        let room = (limit + 1).saturating_sub(data.len() as u64).min(CHUNK);
        if room == 0 {
            return Ok(None);
        }
        if (&mut f).take(room).read_to_end(&mut data)? == 0 {
            return Ok(Some(data));
        }
        ctx.set((data.len() as u64).saturating_mul(OPEN_STEPS) / len.max(1));
    }
}

/// A document from a whole file's bytes (encoding detected, BOM removed, converted to UTF-8).
pub fn document_from_bytes(data: Vec<u8>) -> Document {
    document_from_bytes_as(data, None)
}

/// Like `document_from_bytes`, optionally forcing the encoding.
pub fn document_from_bytes_as(data: Vec<u8>, force: Option<Encoding>) -> Document {
    let d = decode_bytes(data, force);
    let content = d.text;
    let eol = detect_eol(&content[..content.len().min(SAMPLE as usize)]);
    let nl = bytecount::count(&content, b'\n') as u64;
    let mut doc = Document::from_buffer(Buffer::from_source(Arc::new(Source::from_vec(content)), nl));
    doc.encoding = d.encoding;
    doc.bom = d.bom;
    doc.eol = eol;
    doc.bad_units = d.bad;
    doc
}

/// A whole file's bytes as text: `decode_bytes`.
pub struct Decoded {
    /// UTF-8 (or, for ANSI that wouldn't convert back to the same bytes, the bytes as they are).
    pub text: Vec<u8>,
    pub encoding: Encoding,
    /// It had a byte order mark (not in `text`).
    pub bom: bool,
    /// UTF-16 units without their other half.
    pub bad: u64,
}

/// A whole file's bytes converted to UTF-8 as opening it does: the encoding detected (or `force`d), the BOM removed.
pub fn decode_bytes(mut data: Vec<u8>, force: Option<Encoding>) -> Decoded {
    let (mut encoding, bom) = match force {
        Some(e) => (e, if data.starts_with(e.bom()) && !e.bom().is_empty() { e.bom().len() } else { 0 }),
        None => detect_encoding(&data, false),
    };
    let mut bad = 0;
    let content = match encoding {
        Encoding::Utf8 | Encoding::Utf8Bom => {
            data.drain(..bom);
            data
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let mut out = Vec::with_capacity(data.len());
            let mut d = Utf16Decoder::new(encoding == Encoding::Utf16Be);
            d.push(&data[bom..], &mut out);
            d.finish(&mut out);
            bad = d.bad;
            out
        }
        Encoding::Ansi => {
            let mut out = Vec::with_capacity(data.len() + data.len() / 8);
            let mut d = AnsiDecoder::new();
            d.push(&data, &mut out);
            d.finish(&mut out);
            if force.is_none() && !text::ansi_round_trips(&out, &data) {
                // Detected, but saving the text in ANSI wouldn't give these bytes back: keep them as they are.
                encoding = Encoding::Utf8;
                data
            } else {
                out
            }
        }
    };
    Decoded { text: content, encoding, bom: bom > 0, bad }
}

/// Converts a big file to UTF-8 in a temp file. `verify` (ANSI that was detected, not chosen): stop with
/// `InvalidData` as soon as the text doesn't convert back to exactly the file's bytes.
fn convert_to_temp(src: &Source, encoding: Encoding, bom: u64, verify: bool, ctx: &Ctx) -> io::Result<Document> {
    let mut check = (verify && encoding == Encoding::Ansi).then(AnsiCheck::new);
    let not_ansi = || io::Error::new(io::ErrorKind::InvalidData, "not text in the ANSI code page");
    let (file, temp_path) = create_temp_file()?;
    let mut idx = IndexBuilder::new();
    let mut out_len = 0u64;
    let mut first: Vec<u8> = Vec::new();
    let mut u16d = Utf16Decoder::new(encoding == Encoding::Utf16Be);
    {
        let mut w = BufWriter::with_capacity(1 << 20, &file);
        let mut emit = |out: &[u8]| -> io::Result<()> {
            if first.len() < SAMPLE as usize {
                first.extend_from_slice(&out[..out.len().min(SAMPLE as usize - first.len())]);
            }
            idx.push(out);
            out_len += out.len() as u64;
            w.write_all(out)
        };
        let mut ansi = AnsiDecoder::new();
        let mut out = Vec::with_capacity(CHUNK as usize * 2);
        let mut input = Vec::with_capacity(CHUNK as usize);
        let mut pos = bom;
        while pos < src.len() {
            if ctx.cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            // (read over the last chunk's bytes: zeroing them first would write as much again)
            input.resize((src.len() - pos).min(CHUNK) as usize, 0);
            src.read_to(pos, &mut input);
            pos += input.len() as u64;
            out.clear();
            match encoding {
                Encoding::Ansi => ansi.push(&input, &mut out),
                _ => u16d.push(&input, &mut out),
            }
            if let Some(c) = check.as_mut() {
                c.push(&input, &out);
                if !c.ok() {
                    return Err(not_ansi());
                }
            }
            emit(&out)?;
            ctx.set(pos);
        }
        out.clear();
        match encoding {
            Encoding::Ansi => ansi.finish(&mut out),
            _ => u16d.finish(&mut out),
        }
        if check.take().is_some_and(|c| !c.finish(&out)) {
            return Err(not_ansi());
        }
        emit(&out)?;
        drop(emit);
        w.flush()?;
    }
    if src.read_errors() > 0 {
        return Err(io::Error::other("Part of the file couldn't be read."));
    }
    let nl = idx.newlines();
    let s = Arc::new(Source::from_file(file, out_len, temp_path, true, Some(idx.finish())));
    let mut doc = Document::from_buffer(Buffer::from_source(s, nl));
    doc.encoding = encoding;
    doc.bom = bom > 0;
    doc.eol = detect_eol(&first);
    doc.bad_units = u16d.bad;
    Ok(doc)
}

// ---------------------------------------------------------------------------------------------------------------
// Saving

#[derive(Debug)]
pub enum SaveError {
    Cancelled,
    ReadOnly,
    /// Some characters can't be stored in the ANSI code page (they would become `?`); nothing was written.
    Lossy,
    /// Another program wrote into a file the text is read from (see `Source::changed_in_place`).
    Changed,
    /// Linux: saving would change who owns the file (`owner_kept`); nothing was written.
    Owner,
    /// Linux: the new file couldn't get the old one's access list (ACL), or its group, so people they keep out could
    /// read it (`place::copy_identity`); nothing was replaced.
    Access,
    /// Another program changed the file since Slate read or saved it, and nobody has said so yet (`changed_outside`:
    /// how it is now); nothing was written.
    Outside(DiskInfo),
    Io(String),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Cancelled => write!(f, "Saving was cancelled."),
            SaveError::ReadOnly => write!(f, "The file is read-only, or you aren't allowed to change it."),
            SaveError::Lossy => write!(f, "Some characters can't be saved in ANSI."),
            SaveError::Changed => write!(
                f,
                "Another program changed this file while it was open. Slate reads big files from disk, so the parts \
                 you didn't edit aren't your version any more, and saving would mix the two. Nothing was saved."
            ),
            SaveError::Owner => write!(f, "Saving would change who owns this file."),
            SaveError::Access => write!(
                f,
                "Slate couldn't give the new copy this file's access list (ACL) or its group, so saving would let \
                 people they keep out read it. Nothing was saved."
            ),
            SaveError::Outside(_) => write!(
                f,
                "Another program changed this file just before you saved, so Slate didn't save over its version. \
                 Your changes are still here: save again to keep yours."
            ),
            SaveError::Io(s) => write!(f, "{s}"),
        }
    }
}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        SaveError::Io(friendly_io(&e))
    }
}

pub fn friendly_io(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::PermissionDenied => "Access was denied. The file may be open in another program, or you \
                                            may not have permission to change it."
            .into(),
        io::ErrorKind::NotFound => "The file or folder wasn't found.".into(),
        io::ErrorKind::StorageFull => "The disk is full.".into(),
        #[cfg(windows)]
        _ if matches!(e.raw_os_error(), Some(32 | 33)) => "Another program is using the file.".into(),
        _ => e.to_string(),
    }
}

pub struct Saved {
    pub disk: Option<DiskInfo>,
    /// For big files saved in UTF-8: the saved file as a source, where the text starts in it, and its newline
    /// count, so the document can switch to it (see `Document::rebase_on`).
    pub rebase: Option<(Arc<Source>, u64, u64)>,
    /// Some characters couldn't be represented in the ANSI code page and were saved as `?`.
    pub lossy: bool,
    /// The file's canonical path (to tell whether it's open already when it's opened again).
    pub canon: Option<PathBuf>,
}

static SAVE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Test mode (`set:refuse_access=true`): saves on Linux act as if the file's access list couldn't be kept
/// (`SaveError::Access`), to try the question it asks.
pub static TEST_REFUSE_ACCESS: AtomicBool = AtomicBool::new(false);

/// Saving's steps that differ between Windows and Linux.
#[cfg(windows)]
mod place {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::PSECURITY_DESCRIPTOR;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN as HIDDEN, FILE_BASIC_INFO, FILE_FLAGS_AND_ATTRIBUTES, FILE_RENAME_INFO, FileBasicInfo,
        FileRenameInfoEx, FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, GetFileAttributesW,
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACEFILE_IGNORE_ACL_ERRORS,
        REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW, SetFileAttributesW, SetFileInformationByHandle,
        WIN32_FIND_STREAM_DATA,
    };
    use windows::core::PCWSTR;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const DELETE: u32 = 0x0001_0000;
    const SHARE_READ_DELETE: u32 = 0x1 | 0x4;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const TEMPORARY: u32 = 0x100;
    const ENCRYPTED: u32 = 0x4000;
    const COMPRESSED: u32 = 0x800;
    const KEEP_ATTRIBUTES: u32 = 0x2 | 0x4 | 0x20 | 0x2000; // hidden, system, archive, not content indexed
    const FILE_RENAME_FLAG_REPLACE_IF_EXISTS: u32 = 0x1;
    const FILE_RENAME_FLAG_POSIX_SEMANTICS: u32 = 0x2;

    pub fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    /// The `\\?\` form of an absolute path, which isn't limited to 260 characters. Built from the path's own UTF-16:
    /// a name with a lone surrogate (NTFS allows one) mustn't turn into another name.
    fn verbatim(p: &Path) -> PathBuf {
        use std::os::windows::ffi::OsStringExt;
        let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let w: Vec<u16> = abs.as_os_str().encode_wide().collect();
        let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
        let unc: Vec<u16> = r"\\".encode_utf16().collect();
        let out: Vec<u16> = if w.starts_with(&prefix) {
            return abs;
        } else if w.starts_with(&unc) {
            r"\\?\UNC\".encode_utf16().chain(w[2..].iter().copied()).collect()
        } else {
            prefix.into_iter().chain(w).collect()
        };
        PathBuf::from(std::ffi::OsString::from_wide(&out))
    }

    /// Renames the open file `file` to `target`, replacing it even if it is open elsewhere (NTFS, Windows 10 1809+).
    fn posix_rename(file: &File, target: &Path) -> io::Result<()> {
        let name: Vec<u16> = target.as_os_str().encode_wide().collect();
        let size = std::mem::size_of::<FILE_RENAME_INFO>() + name.len() * 2;
        let mut buf = vec![0u64; size.div_ceil(8)];
        let info = buf.as_mut_ptr() as *mut FILE_RENAME_INFO;
        unsafe {
            (*info).Anonymous.Flags = FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
            (*info).FileNameLength = (name.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(name.as_ptr(), std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(), name.len());
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileRenameInfoEx,
                info as *const core::ffi::c_void,
                size as u32,
            )
        }
        .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
    }

    /// Renames the closed file `from` to `to`, replacing it (fails if `to` is open, even with delete sharing).
    fn move_file(from: &Path, to: &Path) -> bool {
        let (f, t) = (wide(&verbatim(from)), wide(&verbatim(to)));
        unsafe { MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) }
            .is_ok()
    }

    /// Puts the closed file `temp` in place of the existing `target` with ReplaceFile, which works where a rename
    /// over a file that is still open doesn't (Slate reading a big file from a network share or a FAT drive): it
    /// moves the old file aside under a backup name, then moves `temp` in. That isn't atomic, so it is only the last
    /// thing tried; if it stops half way (the old file moved aside, the new one not in), the old one is moved back.
    /// After it worked the backup (the old file, which open handles still read) is deleted. ReplaceFile also gives
    /// the new file the old one's security settings, alternate streams and attributes.
    /// Ok(false): not replaced, the original is as it was. Err(backup): ReplaceFile stopped halfway and the original,
    /// which it had moved to `backup`, couldn't be put back.
    pub fn replace_file(temp: &Path, target: &Path, dir: &Path) -> Result<bool, PathBuf> {
        let n = SAVE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let backup = dir.join(format!(".slate-bak-{}-{n}.tmp", std::process::id()));
        let (t, r, b) = (wide(&verbatim(target)), wide(&verbatim(temp)), wide(&verbatim(&backup)));
        let flags = REPLACEFILE_IGNORE_MERGE_ERRORS | REPLACEFILE_IGNORE_ACL_ERRORS;
        let ok = unsafe { ReplaceFileW(PCWSTR(t.as_ptr()), PCWSTR(r.as_ptr()), PCWSTR(b.as_ptr()), flags, None, None) }
            .is_ok();
        if ok {
            // (it may stay in the folder until Slate lets go of it, on a network share: hidden and temporary, which
            // is what `leftover` looks for)
            unsafe {
                let _ = SetFileAttributesW(PCWSTR(b.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(HIDDEN.0 | TEMPORARY));
            }
            let _ = fs::remove_file(&backup);
        } else if !target.exists() && backup.exists() {
            let back = unsafe { MoveFileExW(PCWSTR(b.as_ptr()), PCWSTR(t.as_ptr()), MOVEFILE_WRITE_THROUGH) }.is_ok();
            if !back {
                // It keeps the original's attributes (hidden, maybe): not temporary, so `leftover` never takes it for
                // one; and visible, if that can be done, so the user finds it.
                let attrs = unsafe { GetFileAttributesW(PCWSTR(b.as_ptr())) };
                if attrs != u32::MAX {
                    unsafe {
                        let _ = SetFileAttributesW(PCWSTR(b.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs & !(HIDDEN.0 | TEMPORARY)));
                    }
                }
                return Err(backup);
            }
        }
        Ok(ok)
    }

    /// Gives the new file the old one's creation time and attributes (and clears our temp "hidden" flag). Who may
    /// open it is `keep_permissions`' (true).
    pub fn copy_identity(file: &File, old: Option<&fs::Metadata>, _old_path: &Path) -> bool {
        let mut info = FILE_BASIC_INFO::default();
        let attrs = old.map_or(0, |m| m.file_attributes() & KEEP_ATTRIBUTES);
        info.FileAttributes = if attrs == 0 { FILE_ATTRIBUTE_NORMAL } else { attrs };
        if let Some(m) = old {
            info.CreationTime = m.creation_time() as i64;
        }
        unsafe {
            let _ = SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileBasicInfo,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<FILE_BASIC_INFO>() as u32,
            );
        }
        true
    }

    /// Creates the hidden temp file a save writes (`p` mustn't exist), encrypted if the file it replaces (`old`) is.
    pub fn create_temp(p: &Path, old: Option<&fs::Metadata>) -> io::Result<File> {
        let encrypted = old.map_or(0, |m| m.file_attributes() & ENCRYPTED);
        // (std refuses create_new without write(true), even with an explicit access mode)
        OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .share_mode(SHARE_READ_DELETE)
            .create_new(true)
            .attributes(FILE_ATTRIBUTE_HIDDEN | encrypted)
            .open(p)
    }

    /// Whether the file at `target` (its metadata `m`) has what a new file renamed into its place wouldn't:
    /// encryption, compression, or alternate data streams (the "downloaded from the internet" mark among them).
    /// ReplaceFile keeps those. (Its permissions: `keep_permissions`.)
    pub fn special(target: &Path, m: &fs::Metadata) -> bool {
        m.file_attributes() & (ENCRYPTED | COMPRESSED) != 0 || has_streams(target)
    }

    /// Whether the file is encrypted (EFS): its temp file has to be, too.
    pub fn encrypted(m: &fs::Metadata) -> bool {
        m.file_attributes() & ENCRYPTED != 0
    }

    pub fn has_streams(target: &Path) -> bool {
        let w = wide(&verbatim(target));
        let mut data = WIN32_FIND_STREAM_DATA::default();
        let Ok(h) = (unsafe { FindFirstStreamW(PCWSTR(w.as_ptr()), FindStreamInfoStandard, &mut data as *mut _ as *mut _, 0) })
        else {
            return false;
        };
        let main: Vec<u16> = "::$DATA".encode_utf16().collect();
        let mut more = false;
        loop {
            let n = data.cStreamName.iter().position(|&c| c == 0).unwrap_or(data.cStreamName.len());
            if data.cStreamName[..n] != main[..] {
                more = true;
                break;
            }
            if unsafe { FindNextStreamW(h, &mut data as *mut _ as *mut _) }.is_err() {
                break;
            }
        }
        unsafe {
            let _ = FindClose(h);
        }
        more
    }

    /// A security descriptor holding the DACL, read by `get(buffer, its size, size needed)`.
    fn read_dacl(get: impl Fn(PSECURITY_DESCRIPTOR, u32, &mut u32) -> bool) -> Option<Vec<u64>> {
        let mut need = 0u32;
        get(PSECURITY_DESCRIPTOR::default(), 0, &mut need);
        if need == 0 || need > 1 << 20 {
            return None;
        }
        let mut buf = vec![0u64; (need as usize).div_ceil(8)];
        get(PSECURITY_DESCRIPTOR(buf.as_mut_ptr() as *mut _), need, &mut need).then_some(buf)
    }

    /// The DACL in a security descriptor read by `read_dacl`: whether it's protected (inherits nothing) and its bytes
    /// (its entries, each with its inherited flag), empty for none.
    fn dacl_of(sd: &mut [u64]) -> Option<(bool, Vec<u8>)> {
        use windows::Win32::Security::{ACL, GetSecurityDescriptorControl, GetSecurityDescriptorDacl};
        const SE_DACL_PROTECTED: u16 = 0x1000;
        let sd = PSECURITY_DESCRIPTOR(sd.as_mut_ptr() as *mut _);
        let (mut control, mut rev) = (0u16, 0u32);
        let (mut present, mut defaulted) = (Default::default(), Default::default());
        let mut dacl: *mut ACL = std::ptr::null_mut();
        unsafe {
            GetSecurityDescriptorControl(sd, &mut control, &mut rev).ok()?;
            GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted).ok()?;
            let bytes = if present.as_bool() && !dacl.is_null() {
                std::slice::from_raw_parts(dacl as *const u8, (*dacl).AclSize as usize).to_vec()
            } else {
                Vec::new()
            };
            Some((control & SE_DACL_PROTECTED != 0, bytes))
        }
    }

    /// Gives `temp` (just made in the folder of the file at `target`, which it will replace) that file's permissions
    /// when they aren't the ones a new file there got: entries of its own, a list that inherits nothing, or the entries
    /// it came with from the folder it was moved from (a private file moved into a shared folder keeps its list, every
    /// entry still marked inherited; a new file in its place would take the shared folder's, and others could read it).
    /// Copied as they are, with SetKernelObjectSecurity, which doesn't work the inherited entries out again from the
    /// folder (SetSecurityInfo and ReplaceFile do). False when they differ and couldn't be copied (or read).
    pub fn keep_permissions(target: &Path, temp: &File, temp_path: &Path) -> bool {
        use windows::Win32::Security::{
            DACL_SECURITY_INFORMATION, GetFileSecurityW, GetKernelObjectSecurity, PROTECTED_DACL_SECURITY_INFORMATION,
            SetKernelObjectSecurity,
        };
        let w = wide(&verbatim(target));
        let info = DACL_SECURITY_INFORMATION.0;
        let handle = HANDLE(temp.as_raw_handle());
        let old = read_dacl(|sd, len, need| unsafe { GetFileSecurityW(PCWSTR(w.as_ptr()), info, sd, len, need).as_bool() });
        let read_new = || read_dacl(|sd, len, need| unsafe { GetKernelObjectSecurity(handle, info, sd, len, need).is_ok() });
        let (mut old, mut new) = match (old, read_new()) {
            (Some(a), Some(b)) => (a, b),
            // (a file system without permissions, FAT: neither has any)
            (None, None) => return true,
            _ => return false,
        };
        let Some(want) = dacl_of(&mut old) else { return false };
        if dacl_of(&mut new).as_ref() == Some(&want) {
            return true;
        }
        // (through a handle of its own: the one writing it hasn't the right to change permissions, and asking for that
        // when it's made would stop saves in a folder that doesn't give it)
        const WRITE_DAC: u32 = 0x0004_0000;
        let Ok(owner) = OpenOptions::new().access_mode(WRITE_DAC).share_mode(0x7).open(verbatim(temp_path)) else { return false };
        let protect = if want.0 { PROTECTED_DACL_SECURITY_INFORMATION.0 } else { 0 };
        let set = unsafe {
            SetKernelObjectSecurity(
                HANDLE(owner.as_raw_handle()),
                windows::Win32::Security::OBJECT_SECURITY_INFORMATION(info | protect),
                PSECURITY_DESCRIPTOR(old.as_mut_ptr() as *mut _),
            )
        };
        drop(owner);
        // (as it is now: the same as the original's)
        set.is_ok() && read_new().is_some_and(|mut n| dacl_of(&mut n).as_ref() == Some(&want))
    }

    /// Puts the written temp file (`file`, at `temp_path`) in place of `target` (see the module docs). Returns
    /// whether it's there, which file was written (after a POSIX rename, the one now at `target` must still be it),
    /// where the original went if ReplaceFile stopped halfway, and (never here: the usual reason, a file in use,
    /// isn't one an error tells apart) why not.
    pub fn swap_in(
        file: File,
        temp_path: &Path,
        target: &Path,
        replacing: bool,
        special: bool,
        dir: &Path,
    ) -> (bool, Option<FileId>, Option<PathBuf>, Option<io::Error>) {
        let mut set_aside = None;
        if special {
            // ReplaceFile first: it keeps what the original has that a new file wouldn't (`special`)
            drop(file);
            let replaced = replace_file(temp_path, target, dir).unwrap_or_else(|backup| {
                set_aside = Some(backup);
                false
            });
            if replaced || set_aside.is_some() {
                return (replaced, None, set_aside, None);
            }
            // It can't, there: saved all the same, as a new file, the usual way (a POSIX rename replaces a big file
            // Slate still reads; then a plain one).
            if let Ok(f) = OpenOptions::new().access_mode(DELETE | GENERIC_READ).share_mode(SHARE_READ_DELETE).open(verbatim(temp_path)) {
                if posix_rename(&f, &verbatim(target)).is_ok() {
                    return (true, stamp_of(&f).map(|s| s.1), None, None);
                }
            }
            return (move_file(temp_path, target), None, None, None);
        }
        let posix = posix_rename(&file, &verbatim(target)).is_ok();
        let written = posix.then(|| stamp_of(&file).map(|s| s.1)).flatten();
        drop(file);
        let renamed = posix
            || move_file(temp_path, target)
            || (replacing
                && replace_file(temp_path, target, dir).unwrap_or_else(|backup| {
                    set_aside = Some(backup);
                    false
                }));
        (renamed, written, set_aside, None)
    }

    /// Whether the save leftover `name` (`.slate-save-…` or `.slate-bak-…`, its metadata `m`) may be deleted once
    /// the Slate that made it is gone. A .slate-bak is a leftover only when it's hidden and temporary (ReplaceFile
    /// worked and the share still held the old file); one that isn't is an original that couldn't be put back:
    /// never deleted.
    pub fn leftover(name: &str, m: Option<&fs::Metadata>) -> bool {
        let both = FILE_ATTRIBUTE_HIDDEN | TEMPORARY;
        !name.starts_with(".slate-bak-") || m.is_some_and(|m| m.file_attributes() & both == both)
    }
}

#[cfg(unix)]
mod place {
    use super::*;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    /// Creates the temp file a save writes (`p` mustn't exist; its name starts with a dot, so it's hidden). Readable
    /// by this user only while it's written when it replaces a file (that may be a secret one; `copy_identity` gives
    /// it the old file's permissions once it's all there); a new file gets the usual ones (`0666` less the umask).
    pub fn create_temp(p: &Path, old: Option<&fs::Metadata>) -> io::Result<File> {
        let mode = if old.is_some() { 0o600 } else { 0o666 };
        std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(mode).open(p)
    }

    /// Never on Unix (see the Windows side).
    pub fn special(_: &Path, _: &fs::Metadata) -> bool {
        false
    }

    pub fn encrypted(_: &fs::Metadata) -> bool {
        false
    }

    /// (`copy_identity` gives the new file the old one's owner, mode and extended attributes.)
    pub fn keep_permissions(_: &Path, _: &File, _: &Path) -> bool {
        true
    }

    /// Gives the new file the old one's owner and group where that's allowed, its extended attributes (ACLs, an SELinux
    /// label…) where allowed, and last its permissions (a change of owner clears setuid and setgid, so they go on
    /// after it). The attributes go on while the file is still this user's alone (`create_temp`'s 0600): with the
    /// mode first, for a moment it had the old mode without the access list that narrows it (an access list sets the
    /// mode's bits to its own as it goes on, and the mode's group bits are then its mask, so setting the mode after
    /// gives the same list).
    ///
    /// Returns whether who may read it is kept. Not when the old file's access list couldn't be put on the new one (a
    /// file system or security policy that refuses it), or its group couldn't though it should have (this user is in
    /// it: else `owner_kept` asked first) and the mode gives that group anything: the new file would let people in
    /// whom the old one kept out. The save then stops unless the user said to go on (`SaveError::Access`).
    pub fn copy_identity(file: &File, old: Option<&fs::Metadata>, old_path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let Some(m) = old else { return true };
        let _ = std::os::unix::fs::fchown(file, Some(m.uid()), Some(m.gid()));
        // (not allowed to give it away: keep the group at least, which may be)
        let _ = std::os::unix::fs::fchown(file, None, Some(m.gid()));
        // setuid and setgid only with the owner and group they were for: else the file would run as whoever saved it
        // (as `cp -p` does)
        let now = file.metadata().ok();
        let mut mode = m.permissions().mode();
        if now.as_ref().is_none_or(|n| n.uid() != m.uid()) {
            mode &= !0o4000;
        }
        let group_kept = now.as_ref().is_some_and(|n| n.gid() == m.gid());
        if !group_kept {
            mode &= !0o2000;
        }
        let acl_kept = copy_xattrs(file, old_path);
        let _ = file.set_permissions(fs::Permissions::from_mode(mode));
        let group_ok = group_kept || mode & 0o070 == 0 || !os::owner_kept(old_path);
        acl_kept && group_ok && !TEST_REFUSE_ACCESS.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    thread_local! {
        /// Tests: the access list isn't put on the new file (on this thread), as when a file system refuses it.
        pub static REFUSE_ACL_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// The old file's extended attributes onto the new one (best effort: some can't be set by this user). Returns
    /// false if its access list (`system.posix_acl_access`, the one that says who may read it) couldn't be read or
    /// put on the new one.
    fn copy_xattrs(file: &File, from: &Path) -> bool {
        use std::os::fd::AsRawFd;
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = std::ffi::CString::new(from.as_os_str().as_bytes()) else { return true };
        // (none to keep: there are none, or the file system has none; another failure says nothing about an access
        // list, so it can't count as kept: the save asks, as for one refused)
        let none = |n: isize| n == 0 || {
            let e = io::Error::last_os_error().raw_os_error().unwrap_or(0);
            [libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS].contains(&e)
        };
        // (how long the list is first: it has no limit)
        let len = unsafe { libc::listxattr(c.as_ptr(), std::ptr::null_mut(), 0) };
        if len <= 0 {
            return none(len);
        }
        let mut names = vec![0u8; len as usize + 256];
        let n = unsafe { libc::listxattr(c.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
        if n <= 0 {
            return none(n);
        }
        let mut kept = true;
        let mut value = Vec::new();
        // (IMA's and EVM's are the kernel's, about the old content: never copied)
        let kernels = |s: &[u8]| s == b"security.ima" || s == b"security.evm";
        for name in names[..n as usize].split(|&b| b == 0).filter(|s| !s.is_empty() && !kernels(s)) {
            let Ok(key) = std::ffi::CString::new(name) else { continue };
            let access_list = name == b"system.posix_acl_access";
            #[cfg(test)]
            let refused = access_list && REFUSE_ACL_HERE.with(|r| r.get());
            #[cfg(not(test))]
            let refused = false;
            let ok = !refused && (|| {
                // (each value's size first: one can be over 64 KiB, and it may grow between the two calls)
                for _ in 0..4 {
                    let size = unsafe { libc::getxattr(c.as_ptr(), key.as_ptr(), std::ptr::null_mut(), 0) };
                    if size < 0 {
                        return false;
                    }
                    value.resize(size as usize, 0);
                    let len = unsafe { libc::getxattr(c.as_ptr(), key.as_ptr(), value.as_mut_ptr().cast(), value.len()) };
                    if len >= 0 {
                        let set = unsafe {
                            libc::fsetxattr(file.as_raw_fd(), key.as_ptr(), value.as_ptr().cast(), len as usize, 0)
                        };
                        return set == 0;
                    }
                    if io::Error::last_os_error().raw_os_error() != Some(libc::ERANGE) {
                        return false;
                    }
                }
                false
            })();
            if access_list && !ok {
                kept = false;
            }
        }
        kept
    }

    /// Puts the written temp file (`file`, at `temp_path`) in place of `target`: a rename, atomic, and open files
    /// keep reading the old one. Returns whether it's there, which file was written, (never here) where an original
    /// went, and the rename's error.
    pub fn swap_in(
        file: File,
        temp_path: &Path,
        target: &Path,
        _replacing: bool,
        _special: bool,
        dir: &Path,
    ) -> (bool, Option<FileId>, Option<PathBuf>, Option<io::Error>) {
        if let Err(e) = fs::rename(temp_path, target) {
            return (false, None, None, Some(e));
        }
        // (the rename itself on disk too, before the save counts as done)
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
        (true, stamp_of(&file).map(|s| s.1), None, None)
    }

    /// Whether the save leftover `name` may be deleted once the Slate that made it is gone.
    pub fn leftover(name: &str, _m: Option<&fs::Metadata>) -> bool {
        name.starts_with(".slate-save-")
    }
}

/// The byte order mark to write: the encoding's, if the document has one.
pub fn bom_bytes(encoding: Encoding, bom: bool) -> &'static [u8] {
    match encoding {
        Encoding::Utf8Bom => encoding.bom(),
        _ if bom => encoding.bom(),
        _ => &[],
    }
}

/// Writes the content (with BOM and encoding) to `w`; returns (index of the written bytes for UTF-8, lossy).
/// Stops with `Lossy` at the first character ANSI can't hold, unless `lossy_ok`.
fn write_content(
    snap: &Snapshot,
    encoding: Encoding,
    bom: bool,
    lossy_ok: bool,
    w: &mut dyn Write,
    ctx: &Ctx,
) -> Result<(Option<IndexBuilder>, bool), SaveError> {
    let bom = bom_bytes(encoding, bom);
    w.write_all(bom)?;
    let mut idx = encoding.is_native().then(IndexBuilder::new);
    if let Some(i) = idx.as_mut() {
        i.push(bom);
    }
    let mut u16e = Utf16Encoder::new(encoding == Encoding::Utf16Be);
    let mut ansi = AnsiEncoder::new();
    let mut out = Vec::new();
    let mut pos = 0u64;
    let mut err: Option<SaveError> = None;
    while pos < snap.len() {
        if ctx.cancelled() {
            return Err(SaveError::Cancelled);
        }
        let end = (pos + CHUNK).min(snap.len());
        snap.chunks(pos, end, &mut |c| {
            let r = match encoding {
                Encoding::Utf8 | Encoding::Utf8Bom => {
                    if let Some(i) = idx.as_mut() {
                        i.push(c);
                    }
                    w.write_all(c)
                }
                Encoding::Utf16Le | Encoding::Utf16Be => {
                    out.clear();
                    u16e.push(c, &mut out);
                    if u16e.lossy && !lossy_ok {
                        err = Some(SaveError::Lossy);
                        return false;
                    }
                    w.write_all(&out)
                }
                Encoding::Ansi => {
                    out.clear();
                    ansi.push(c, &mut out);
                    if ansi.lossy && !lossy_ok {
                        err = Some(SaveError::Lossy);
                        return false;
                    }
                    w.write_all(&out)
                }
            };
            if let Err(e) = r {
                err = Some(e.into());
                return false;
            }
            true
        });
        if let Some(e) = err.take() {
            return Err(e);
        }
        pos = end;
        ctx.set(pos);
    }
    out.clear();
    match encoding {
        Encoding::Utf16Le | Encoding::Utf16Be => u16e.finish(&mut out),
        Encoding::Ansi => ansi.finish(&mut out),
        _ => {}
    }
    if (ansi.lossy || u16e.lossy) && !lossy_ok {
        return Err(SaveError::Lossy);
    }
    w.write_all(&out)?;
    Ok((idx, ansi.lossy || u16e.lossy))
}

/// Removes hidden temp files of saves that never finished (Slate was killed or crashed mid-save) in `dir`, and
/// old versions a `replace_file` couldn't delete. Once an hour per folder: listing a big folder (or one on a share)
/// at every save would slow the saves, and this Slate's own files are never what it removes.
fn clean_stale_temps(dir: &Path) {
    static DONE: std::sync::Mutex<Vec<(PathBuf, std::time::Instant)>> = std::sync::Mutex::new(Vec::new());
    {
        let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
        done.retain(|(_, at)| at.elapsed() < std::time::Duration::from_secs(3600));
        if done.iter().any(|(d, _)| d == dir) {
            return;
        }
        done.push((dir.to_path_buf(), std::time::Instant::now()));
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    let me = std::process::id();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = name
            .strip_prefix(".slate-save-")
            .or_else(|| name.strip_prefix(".slate-bak-"))
            .and_then(|r| r.strip_suffix(".tmp"))
        else {
            continue;
        };
        let Some(pid) = rest.split('-').next().and_then(|p| p.parse::<u32>().ok()) else { continue };
        if pid == me {
            continue;
        }
        if !place::leftover(&name, e.metadata().ok().as_ref()) {
            continue;
        }
        // Only if that Slate is gone and the file is a few minutes old.
        let running = os::process_running(pid);
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 300);
        if !running && old {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Saves `snap` to `path` in `encoding` (with a byte order mark if `bom`). Run on a background thread. Text that
/// ANSI can't hold fails with `Lossy` (writing nothing) unless `lossy_ok`; on Linux a file whose access list or
/// group the new one couldn't get fails with `Access` (nothing replaced) unless `access_ok`.
pub fn save(
    snap: &Snapshot,
    path: &Path,
    encoding: Encoding,
    bom: bool,
    lossy_ok: bool,
    access_ok: bool,
    ctx: &Ctx,
) -> Result<Saved, SaveError> {
    if snap.changed_in_place() {
        return Err(SaveError::Changed);
    }
    // Save through a symbolic link to the file it points at.
    let target: PathBuf = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let old = fs::metadata(&target).ok();
    if let Some(m) = &old {
        if m.is_dir() {
            return Err(SaveError::Io("That is a folder, not a file.".into()));
        }
        // (a pipe or a device would be replaced by a regular file by the rename)
        #[cfg(unix)]
        if !m.file_type().is_file() {
            return Err(SaveError::Io(NOT_REGULAR.into()));
        }
        // (Linux: also a file of someone else's in a folder this user may write, which a rename would replace,
        // taking it over; Windows' `can_write` is the read-only test itself)
        if m.permissions().readonly() || !os::can_write(&target) {
            return Err(SaveError::ReadOnly);
        }
    }
    let errors_before = snap.read_errors();
    let dir = target.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));

    // A short name (not built from the file's name, which could make the path too long).
    let temp = (0..50).find_map(|_| {
        let n = SAVE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let p = dir.join(format!(".slate-save-{}-{n}.tmp", std::process::id()));
        place::create_temp(&p, old.as_ref()).ok().map(|f| (f, p))
    });

    // Never write over the original directly: a cancelled or failed save must leave it as it was.
    let Some((file, temp_path)) = temp else {
        if old.as_ref().is_some_and(place::encrypted) {
            // (saved unencrypted, it would be readable on the disk: not done)
            return Err(SaveError::Io(
                "This file is encrypted, and Windows can't make an encrypted file in that folder (a network share or \
                 a drive without encryption?), so it wasn't saved. Use Save As to save it in a folder on this PC."
                    .into(),
            ));
        }
        return Err(SaveError::Io(
            "Slate couldn't create a temporary file in that folder (no permission?). Try Save As somewhere else."
                .into(),
        ));
    };
    // The original's permissions on the temp file before anything is written into it, so a private file's new text
    // is never readable by those its folder lets read (a big save takes a while). Where they can't be, ReplaceFile
    // puts it in place (`special`), which keeps them.
    let kept = old.is_none() || place::keep_permissions(&target, &file, &temp_path);

    let result = (|| -> Result<(Option<IndexBuilder>, bool), SaveError> {
        let mut w = BufWriter::with_capacity(1 << 20, &file);
        let r = write_content(snap, encoding, bom, lossy_ok, &mut w, ctx)?;
        w.flush()?;
        drop(w);
        if snap.read_errors() != errors_before {
            return Err(SaveError::Io(
                "Part of the original file couldn't be read (was it changed or removed?), so nothing was saved."
                    .into(),
            ));
        }
        // (again: another program may have written to it while this one read it)
        if snap.changed_in_place() {
            return Err(SaveError::Changed);
        }
        // (the old file's owner, permissions and the like first: on the disk with the text, before the swap)
        if !place::copy_identity(&file, old.as_ref(), &target) && !access_ok {
            return Err(SaveError::Access);
        }
        file.sync_all()?;
        Ok(r)
    })();
    let (idx, lossy) = match result {
        Ok(r) => r,
        Err(e) => {
            drop(file);
            let _ = fs::remove_file(&temp_path);
            return Err(e);
        }
    };

    // Swap the new file into place: on Windows a POSIX rename (atomic, and it replaces a file still open with
    // delete sharing, as Slate keeps big files); where the file system doesn't have those (network shares, FAT
    // drives) a plain rename, and if that can't replace the file because Slate still has it open, ReplaceFile.
    // (the original's permissions kept on the new file; where they couldn't be, ReplaceFile tries)
    let special = old.as_ref().is_some_and(|m| place::special(&target, m) || !kept);
    let (renamed, written, set_aside, why) = place::swap_in(file, &temp_path, &target, old.is_some(), special, dir);
    if !renamed {
        let _ = fs::remove_file(&temp_path);
        return Err(SaveError::Io(match (set_aside, why) {
            (Some(b), _) => format!(
                "Windows stopped Slate halfway through replacing the file: the original is now {}. Use Save As to \
                 keep your text.",
                b.display()
            ),
            // (Linux: an open file never stops a rename, but in a shared folder like /tmp only a file's owner may
            // replace it)
            (None, Some(e)) if e.kind() == io::ErrorKind::PermissionDenied => "You aren't allowed to replace this \
                file (in a shared folder, only its owner can). Use Save As to save your text somewhere else."
                .into(),
            (None, Some(e)) => format!("Slate couldn't put the new file in place of the old one ({e}). Use Save As."),
            (None, None) => "Slate couldn't put the new file in place of the old one (it may be in use). Try again, or \
                             use Save As."
                .into(),
        }));
    }

    clean_stale_temps(dir);
    let disk = disk_info(&target);
    let bom_len = bom_bytes(encoding, bom).len() as u64;
    let content_len = disk.map_or(0, |d| d.len).saturating_sub(bom_len);
    let rebase = match idx {
        Some(idx) if content_len > MEM_LIMIT && content_len == snap.len() => {
            let nl = idx.newlines();
            reopen_saved(&target, bom_len + snap.len(), written, idx).map(|s| (s, bom_len, nl))
        }
        _ => None,
    };
    Ok(Saved { disk, rebase, lossy, canon: fs::canonicalize(path).ok() })
}

/// The file just saved at `target` as a source of the `len` bytes written to it (whose index is `idx`): not what
/// another program may have added to it since, and none if the file there isn't `written` (when that's known).
fn reopen_saved(target: &Path, len: u64, written: Option<FileId>, idx: IndexBuilder) -> Option<Arc<Source>> {
    let f = os::shared().read(true).open(target).ok()?;
    if written.is_some_and(|w| stamp_of(&f).map(|s| s.1) != Some(w)) || f.metadata().ok()?.len() < len {
        return None;
    }
    Some(Arc::new(Source::from_file(f, len, target.to_path_buf(), false, Some(idx.finish()))))
}

/// Whether two paths name the same file (compares canonical paths).
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn ctx() -> Ctx {
        Ctx { cancel: Arc::new(AtomicBool::new(false)), progress: Arc::new(AtomicU64::new(0)) }
    }

    fn test_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("slate-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn opening_tells_what_the_tab_needs_to_know() {
        let dir = test_dir("open");
        let notify: Notify = Arc::new(|| {});
        let path = dir.join("notes.txt");
        let text: Vec<u8> = (0..300_000u32).flat_map(|i| format!("line {i}\r\n").into_bytes()).collect();
        fs::write(&path, &text).unwrap();
        let c = ctx();
        let o = open(&path, notify.clone(), false, &c);
        let Ok(Loading::Ready(doc)) = o.loading else { panic!("not read") };
        assert_eq!(doc.read(0, doc.len()), text);
        assert_eq!(doc.path.as_deref(), Some(path.as_path()));
        assert_eq!(o.canon, fs::canonicalize(&path).ok());
        assert!(!o.binary && !o.creatable);
        assert_eq!(c.progress.load(Ordering::Relaxed), OPEN_STEPS);
        // binary; missing (a new file only if asked, and only in a folder that's there)
        fs::write(dir.join("a.exe"), b"MZ\x90\0\x03\0\0\0").unwrap();
        assert!(open(&dir.join("a.exe"), notify.clone(), false, &ctx()).binary);
        let o = open(&dir.join("new.txt"), notify.clone(), true, &ctx());
        assert!(o.loading.is_err() && o.creatable && o.canon.is_none());
        assert!(!open(&dir.join("new.txt"), notify.clone(), false, &ctx()).creatable);
        assert!(!open(&dir.join("no").join("new.txt"), notify.clone(), true, &ctx()).creatable);
        // the tab was closed meanwhile: stops
        let c = ctx();
        c.cancel.store(true, Ordering::Relaxed);
        assert!(open(&path, notify.clone(), false, &c).loading.is_err());
        // a reload looks at nothing else
        let o = reload(&path, notify.clone(), None, Some(Encoding::Utf8), &ctx());
        assert!(matches!(o.loading, Ok(Loading::Ready(_))) && o.canon.is_none());
        // `notes.txt:120` from a command line: the name as given if there is such a file, else the one before ':'
        let o = open_either(&dir.join("notes.txt:120"), &path, notify.clone(), true, &ctx());
        assert_eq!(o.path, path);
        assert!(o.loading.is_ok());
        let o = open_either(&dir.join("new.txt:7"), &dir.join("new.txt"), notify, true, &ctx());
        assert!(o.creatable && o.path == dir.join("new.txt"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn small_files_stay_small_while_read() {
        let dir = test_dir("whole");
        let path = dir.join("a.txt");
        fs::write(&path, vec![b'a'; 5000]).unwrap();
        assert_eq!(read_whole(&path, 5000, &ctx()).unwrap().map(|d| d.len()), Some(5000));
        // bigger than the limit by now (it grew, or another file is there): read as a big one instead
        assert!(read_whole(&path, 4999, &ctx()).unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_what_may_pass_by_itself_is_waited_for() {
        let dir = test_dir("transient");
        let here = dir.join("x.txt");
        let away = dir.join("gone").join("x.txt");
        let os = io::Error::from_raw_os_error;
        // (not found is 2 on both)
        assert!(!transient(&here, &os(2)) && not_there(&here, &os(2)));
        assert!(transient(&away, &os(2)) && !not_there(&away, &os(2)));
        #[cfg(windows)]
        assert!(transient(&here, &os(32)) && transient(&here, &os(53)));
        // A folder on the way that isn't there (ERROR_PATH_NOT_FOUND): gone on this PC's own disk (the test folder's,
        // a fixed one), waited for on a drive that isn't there (a USB stick that isn't plugged in).
        #[cfg(windows)]
        {
            assert!(!transient(&away, &os(3)) && not_there(&away, &os(3)));
            if let Some(letter) = (b'D'..=b'Z').rev().map(char::from).find(|l| !Path::new(&format!("{l}:\\")).exists()) {
                let usb = PathBuf::from(format!("{letter}:\\notes\\x.txt"));
                assert!(transient(&usb, &os(3)) && !not_there(&usb, &os(3)));
            }
        }
        #[cfg(windows)]
        assert!(!transient(&here, &os(5)));
        #[cfg(unix)]
        assert!(transient(&here, &os(libc::ESTALE)) && transient(&here, &os(libc::EHOSTDOWN)));
        #[cfg(unix)]
        assert!(!transient(&here, &os(libc::EACCES)));
        assert!(!transient(&here, &io::Error::other("That is a folder, not a file.")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_replaces_a_file_we_still_read() {
        let dir = test_dir("replace");
        let path = dir.join("big.txt");
        let original: Vec<u8> = (0..200_000u32).flat_map(|i| format!("line {i}\n").into_bytes()).collect();
        fs::write(&path, &original).unwrap();
        // Read it through an open file source, as for big files.
        let src = Arc::new(Source::open_file(&path).unwrap());
        assert!(src.build_index(&AtomicBool::new(false), &AtomicU64::new(0)));
        let mut doc = Document::new_pending(src.clone(), 0);
        assert!(doc.is_ready());
        doc.begin(super::super::document::EditKind::Other, Default::default());
        doc.insert(0, b"edited\n");
        doc.end(Default::default());
        let snap = doc.snapshot();
        let saved = save(&snap, &path, Encoding::Utf8, false, false, false, &ctx()).unwrap();
        let on_disk = fs::read(&path).unwrap();
        assert_eq!(&on_disk[..7], b"edited\n");
        assert_eq!(&on_disk[7..], &original[..]);
        // The old source still reads the old content (and that file wasn't written into: replaced).
        let mut old = Vec::new();
        src.read_into(0, 12, &mut old);
        assert_eq!(&old, b"line 0\nline ");
        assert!(!src.changed_in_place());
        assert_eq!(saved.disk.unwrap().len, on_disk.len() as u64);
        // No temp files left behind.
        let left: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left.len(), 1, "{left:?}");
        drop(doc);
        drop(src);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn encodings_round_trip_through_save() {
        let dir = test_dir("enc");
        for enc in [Encoding::Utf8, Encoding::Utf8Bom, Encoding::Utf16Le, Encoding::Utf16Be, Encoding::Ansi] {
            let path = dir.join(format!("{enc:?}.txt"));
            let mut doc = Document::from_text("Grüße, café\r\nline two\r\n".as_bytes());
            doc.encoding = enc;
            let snap = doc.snapshot();
            save(&snap, &path, enc, true, false, false, &ctx()).unwrap();
            let bytes = fs::read(&path).unwrap();
            let back = document_from_bytes(bytes);
            assert_eq!(back.encoding, enc, "{enc:?}");
            assert_eq!(back.read(0, back.len()), "Grüße, café\r\nline two\r\n".as_bytes(), "{enc:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_only_files_are_refused() {
        let dir = test_dir("ro");
        let path = dir.join("ro.txt");
        fs::write(&path, b"x").unwrap();
        let mut p = fs::metadata(&path).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&path, p.clone()).unwrap();
        let mut doc = Document::from_text(b"y");
        let snap = doc.snapshot();
        assert!(matches!(save(&snap, &path, Encoding::Utf8, false, false, false, &ctx()), Err(SaveError::ReadOnly)));
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        fs::set_permissions(&path, p).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_looks_for_a_change_nobody_was_told_of() {
        let dir = test_dir("outside");
        let path = dir.join("a.txt");
        fs::write(&path, b"mine\n").unwrap();
        let old = disk_info(&path);
        assert_eq!(changed_outside(&path, old, None), None);
        fs::write(&path, b"another program's\n").unwrap();
        let now = disk_info(&path);
        assert_eq!(changed_outside(&path, old, None), now);
        // (told of it: saving again keeps the user's version; a new file, or one that's gone, isn't a change)
        assert_eq!(changed_outside(&path, old, Some(now)), None);
        assert_eq!(changed_outside(&path, None, None), None);
        fs::remove_file(&path).unwrap();
        assert_eq!(changed_outside(&path, old, None), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_refuses_to_write_bytes_the_file_no_longer_has() {
        let dir = test_dir("shrunk");
        let path = dir.join("big.txt");
        let original: Vec<u8> = (0..30_000u32).flat_map(|i| format!("line {i:05}\n").into_bytes()).collect();
        fs::write(&path, &original).unwrap();
        let src = Arc::new(Source::open_file(&path).unwrap());
        assert!(src.build_index(&AtomicBool::new(false), &AtomicU64::new(0)));
        let mut doc = Document::new_pending(src.clone(), 0);
        doc.begin(super::super::document::EditKind::Other, Default::default());
        doc.insert(0, b"edit\n");
        doc.end(Default::default());
        // Another program cuts the file in half; the view reads the missing tail (zeros, counted as errors).
        let f = os::shared().write(true).open(&path).unwrap();
        f.set_len(original.len() as u64 / 2).unwrap();
        drop(f);
        let mid = doc.len() * 3 / 4;
        let tail = doc.read(mid, mid + 100);
        assert!(tail.iter().all(|&b| b == 0));
        let snap = doc.snapshot();
        let other = dir.join("copy.txt");
        let r = save(&snap, &other, Encoding::Utf8, false, false, false, &ctx());
        // (the file it reads from got shorter: changed in place, which is found before reading it)
        assert!(matches!(r, Err(SaveError::Changed)), "{:?}", r.as_ref().map(|_| ()));
        assert!(!other.exists());
        drop(doc);
        drop(src);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utf16_without_bom_stays_without_bom() {
        let dir = test_dir("nobom");
        let path = dir.join("u16.txt");
        let bytes: Vec<u8> = "no byte order mark here\r\n".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        fs::write(&path, &bytes).unwrap();
        let mut doc = document_from_bytes(fs::read(&path).unwrap());
        assert_eq!(doc.encoding, Encoding::Utf16Le);
        assert!(!doc.bom);
        let snap = doc.snapshot();
        save(&snap, &path, doc.encoding, doc.bom, false, false, &ctx()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_file_names_save_safely() {
        let dir = test_dir("longname");
        let name = format!("{}.txt", "n".repeat(235));
        let path = dir.join(&name);
        if fs::write(&path, b"original").is_err() {
            return; // the file system won't take a name this long at all
        }
        let mut doc = Document::from_text(b"changed");
        let snap = doc.snapshot();
        save(&snap, &path, Encoding::Utf8, false, false, false, &ctx()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"changed");
        // a cancelled save leaves the file alone
        let c = ctx();
        c.cancel.store(true, Ordering::Relaxed);
        let mut doc = Document::from_text(&vec![b'x'; 10 << 20]);
        let snap = doc.snapshot();
        assert!(save(&snap, &path, Encoding::Utf8, false, false, false, &c).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"changed");
        let _ = fs::remove_dir_all(&dir);
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> =
            fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[cfg(windows)]
    #[test]
    fn an_original_replace_file_left_aside_is_never_cleaned_up() {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN as HIDDEN, FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
        use windows::core::PCWSTR;
        let dir = test_dir("setaside");
        let yesterday = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
        // Left by a Slate that's gone (no such process): the original, which couldn't be put back (one of them a
        // hidden file of the user's), and a leftover of a ReplaceFile that worked (hidden and temporary).
        let temporary = FILE_FLAGS_AND_ATTRIBUTES(HIDDEN.0 | 0x100);
        for (name, attrs) in [(".slate-bak-4294967280-0.tmp", None), (".slate-bak-4294967280-1.tmp", Some(temporary)), (".slate-bak-4294967280-2.tmp", Some(HIDDEN))] {
            let f = File::create(dir.join(name)).unwrap();
            f.set_modified(yesterday).unwrap();
            drop(f);
            if let Some(a) = attrs {
                let w = place::wide(&dir.join(name));
                unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), a) }.unwrap();
            }
        }
        let mut doc = Document::from_text(b"another file");
        save(&doc.snapshot(), &dir.join("other.txt"), Encoding::Utf8, false, false, false, &ctx()).unwrap();
        assert_eq!(names(&dir), [".slate-bak-4294967280-0.tmp", ".slate-bak-4294967280-2.tmp", "other.txt"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A document over a file read from disk (as for big files), with "EDIT\n" typed at the start.
    fn edited(path: &Path) -> (Document, Arc<Source>) {
        let src = Arc::new(Source::open_file(path).unwrap());
        assert!(src.build_index(&AtomicBool::new(false), &AtomicU64::new(0)));
        let mut doc = Document::new_pending(src.clone(), 0);
        doc.begin(super::super::document::EditKind::Other, Default::default());
        doc.insert(0, b"EDIT\n");
        doc.end(Default::default());
        (doc, src)
    }

    #[test]
    fn text_from_a_file_rewritten_in_place_is_never_saved() {
        let dir = test_dir("io-inplace");
        let path = dir.join("big.log");
        let lines = |tag: &str| -> Vec<u8> {
            (0..60_000u32).flat_map(|i| format!("{tag} line {i:06}\n").into_bytes()).collect()
        };
        let original = lines("old");
        fs::write(&path, &original).unwrap();
        let (mut doc, src) = edited(&path);
        // A log being written: fine, the text is what it was (saving it drops what came after).
        let mut f = os::shared().append(true).open(&path).unwrap();
        f.write_all(b"one more line\n").unwrap();
        drop(f);
        let copy = dir.join("copy.log");
        save(&doc.snapshot(), &copy, Encoding::Utf8, false, false, false, &ctx()).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), [b"EDIT\n".as_slice(), &original].concat());
        // Rewritten by another program (same length): the text would mix both versions, so nothing is written.
        let rewritten = lines("new");
        fs::write(&path, &rewritten).unwrap();
        let snap = doc.snapshot();
        assert!(matches!(save(&snap, &path, Encoding::Utf8, false, false, false, &ctx()), Err(SaveError::Changed)));
        assert!(matches!(save(&snap, &copy, Encoding::Utf8, false, false, false, &ctx()), Err(SaveError::Changed)));
        assert_eq!(fs::read(&path).unwrap(), rewritten);
        assert_eq!(names(&dir), ["big.log", "copy.log"]);
        drop((doc, snap, src));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ansi_saves_that_would_lose_characters_stop_first() {
        if text::ansi_codepage() != 1252 {
            return; // (the characters below are about Windows-1252)
        }
        let dir = test_dir("lossy");
        let path = dir.join("ansi.txt");
        fs::write(&path, b"caf\xE9\r\n").unwrap();
        let mut doc = document_from_bytes(fs::read(&path).unwrap());
        assert_eq!(doc.encoding, Encoding::Ansi);
        doc.begin(super::super::document::EditKind::Other, Default::default());
        doc.insert(0, "→ ✓ ".as_bytes());
        doc.end(Default::default());
        let snap = doc.snapshot();
        assert!(matches!(save(&snap, &path, Encoding::Ansi, false, false, false, &ctx()), Err(SaveError::Lossy)));
        assert_eq!(fs::read(&path).unwrap(), b"caf\xE9\r\n");
        assert_eq!(names(&dir), ["ansi.txt"]);
        // When the user says so.
        let saved = save(&snap, &path, Encoding::Ansi, false, true, false, &ctx()).unwrap();
        assert!(saved.lossy);
        assert_eq!(fs::read(&path).unwrap(), b"? ? caf\xE9\r\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_saved_file_is_read_as_written() {
        // After a big save the text reads the saved file: only what was written to it, from the file written.
        let dir = test_dir("reopen");
        let path = dir.join("big.log");
        let text: Vec<u8> = (0..50_000u32).flat_map(|i| format!("line {i}\n").into_bytes()).collect();
        let index = |data: &[u8]| {
            let mut b = IndexBuilder::new();
            b.push(data);
            b
        };
        fs::write(&path, &text).unwrap();
        let id = stamp_of(&File::open(&path).unwrap()).map(|s| s.1);
        // another program added a line right after the save
        fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"appended\n").unwrap();
        let src = reopen_saved(&path, text.len() as u64, id, index(&text)).unwrap();
        let mut back = Vec::new();
        src.read_into(0, src.len(), &mut back);
        assert!(back == text);
        assert_eq!(src.count_nl(0, src.len()), 50_000);
        // or put another file in its place
        fs::write(dir.join("other.log"), &text).unwrap();
        fs::rename(dir.join("other.log"), &path).unwrap();
        assert!(reopen_saved(&path, text.len() as u64, id, index(&text)).is_none());
        // (where it can't be told which file it is, the bytes are still only those written)
        assert!(reopen_saved(&path, text.len() as u64, None, index(&text)).is_some());
        assert!(reopen_saved(&path, text.len() as u64 + 1, None, index(&text)).is_none());
        drop(src);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_utf16_opens_as_utf16_and_counts_what_it_cant_keep() {
        let le = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect() };
        let dir = test_dir("u16bad");
        // a lone surrogate after the first 8 KiB, or an odd byte at the end: still UTF-16 text (saving asks first,
        // see `Document::bad_units`), and not a binary file
        let mut lone = le(&"plain text, no byte order mark\r\n".repeat(300));
        lone.extend_from_slice(&0xD800u16.to_le_bytes());
        lone.extend_from_slice(&le("more\r\n"));
        let mut odd = le(&"text\r\n".repeat(3000));
        odd.push(b'x');
        for (name, bytes) in [("lone.txt", &lone), ("odd.txt", &odd)] {
            let doc = document_from_bytes(bytes.clone());
            assert_eq!((doc.encoding, doc.bad_units), (Encoding::Utf16Le, 1), "{name}");
            assert!(doc.read(0, 100).starts_with(b"plain text") || doc.read(0, 4) == b"text");
            let path = dir.join(name);
            fs::write(&path, bytes).unwrap();
            assert!(!looks_binary(&path), "{name}");
        }
        // the same in a big file, found while converting it
        let path = dir.join("big.txt");
        let mut big = le(&"line of text\r\n".repeat(20_000));
        big.extend_from_slice(&0xDC00u16.to_le_bytes());
        fs::write(&path, &big).unwrap();
        let src = Source::open_file(&path).unwrap();
        let doc = convert_to_temp(&src, Encoding::Utf16Le, 0, true, &ctx()).unwrap();
        assert_eq!((doc.encoding, doc.bad_units, doc.len()), (Encoding::Utf16Le, 1, 20_000 * 14 + 3));
        drop((doc, src));
        // clean text has none; mostly halves of characters isn't UTF-16
        assert_eq!(document_from_bytes(le(&"text 😃\r\n".repeat(2000))).bad_units, 0);
        let halves: Vec<u8> = (0..2000u16).flat_map(|i| if i % 8 == 0 { 0xD800u16 } else { 0x41 }.to_le_bytes()).collect();
        assert_ne!(document_from_bytes(halves).encoding, Encoding::Utf16Le);
        // numbers in 16 bits read like UTF-16, but have zeros in them: binary
        let path = dir.join("numbers.bin");
        fs::write(&path, (0..5000u16).flat_map(|i| (i % 200).to_le_bytes()).collect::<Vec<u8>>()).unwrap();
        assert!(looks_binary(&path));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mostly_utf8_files_stay_utf8_byte_for_byte() {
        let dir = test_dir("mostly");
        let path = dir.join("t.txt");
        let mut bytes = "Grüße – naïve café ✓ 日本語\r\n".repeat(20).into_bytes();
        bytes.extend_from_slice(b"one stray byte: \xFF\r\n");
        fs::write(&path, &bytes).unwrap();
        let mut doc = document_from_bytes(fs::read(&path).unwrap());
        assert_eq!(doc.encoding, Encoding::Utf8);
        save(&doc.snapshot(), &path, doc.encoding, doc.bom, false, false, &ctx()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utf16_saves_that_would_lose_bytes_stop_first() {
        // (a mostly-UTF-8 file's stray byte can't be written in UTF-16: asked first, as for ANSI)
        let dir = test_dir("u16lossy");
        let path = dir.join("t.txt");
        let mut bytes = "Grüße – naïve café ✓ 日本語\r\n".repeat(20).into_bytes();
        bytes.extend_from_slice(b"one stray byte: \xFF\r\n");
        let mut doc = document_from_bytes(bytes);
        assert_eq!(doc.encoding, Encoding::Utf8);
        assert!(matches!(save(&doc.snapshot(), &path, Encoding::Utf16Le, true, false, false, &ctx()), Err(SaveError::Lossy)));
        assert!(!path.exists());
        let saved = save(&doc.snapshot(), &path, Encoding::Utf16Le, true, true, false, &ctx()).unwrap();
        assert!(saved.lossy && path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_line_and_column_after_a_name_opens_the_file() {
        // (on Windows `lines.txt:3:2` isn't "not found" but no name at all: a stream of a type)
        let dir = test_dir("linecol");
        let path = dir.join("lines.txt");
        fs::write(&path, b"a\nb\nc\n").unwrap();
        let n: Notify = Arc::new(|| {});
        for full in ["lines.txt:3:2", "lines.txt:3"] {
            let o = open_either(&dir.join(full), &path, n.clone(), false, &ctx());
            assert!(o.loading.is_ok(), "{full}: {:?}", o.loading.as_ref().err());
            assert_eq!(o.path, path);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn pipes_and_devices_are_neither_opened_nor_saved_over() {
        use std::os::unix::fs::FileTypeExt;
        let dir = test_dir("fifo");
        let fifo = dir.join("pipe");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let notify: Notify = Arc::new(|| {});
        // (with no writer, reading the pipe would wait for ever: the test would hang, not fail)
        for p in [fifo.as_path(), Path::new("/dev/null")] {
            match open_with(p, notify.clone(), None, None, &ctx()) {
                Err(e) => assert_eq!(e.to_string(), NOT_REGULAR),
                Ok(_) => panic!("{} opened", p.display()),
            }
        }
        let mut doc = Document::from_text(b"text");
        assert!(matches!(save(&doc.snapshot(), &fifo, Encoding::Utf8, false, false, false, &ctx()), Err(SaveError::Io(m)) if m == NOT_REGULAR));
        assert!(fs::symlink_metadata(&fifo).unwrap().file_type().is_fifo());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A file's access list (ACL) goes onto the new file as it was, with its mode; where it can't (a file system or
    /// security policy that refuses it), the save stops and replaces nothing unless the user said to go on.
    #[cfg(unix)]
    #[test]
    fn a_save_keeps_the_access_list_or_stops() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("acl");
        let path = dir.join("private.txt");
        fs::write(&path, b"old\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        // user::rw-, user:65534:---, group::r--, mask::r--, other::r-- (version 2, then each entry's tag,
        // permissions and id)
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in [(1u16, 6u16, u32::MAX), (2, 0, 65534), (4, 4, u32::MAX), (0x10, 4, u32::MAX), (0x20, 4, u32::MAX)] {
            acl.extend(tag.to_le_bytes());
            acl.extend(perm.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let key = c"system.posix_acl_access";
        if unsafe { libc::setxattr(c.as_ptr(), key.as_ptr(), acl.as_ptr().cast(), acl.len(), 0) } != 0 {
            eprintln!("(no access lists on this file system: {})", io::Error::last_os_error());
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let read_acl = || {
            let mut v = vec![0u8; 256];
            let n = unsafe { libc::getxattr(c.as_ptr(), key.as_ptr(), v.as_mut_ptr().cast(), v.len()) };
            (n >= 0).then(|| v[..n as usize].to_vec())
        };
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        let before = read_acl().unwrap();
        let text = |t: &[u8]| Document::from_text(t).snapshot();
        // kept, as it was
        save(&text(b"one\n"), &path, Encoding::Utf8, false, false, false, &ctx()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
        assert_eq!(read_acl(), Some(before.clone()));
        assert_eq!(mode(), 0o644);
        // refused: nothing replaced, and no temp file left
        place::REFUSE_ACL_HERE.with(|r| r.set(true));
        let r = save(&text(b"two\n"), &path, Encoding::Utf8, false, false, false, &ctx());
        assert!(matches!(r, Err(SaveError::Access)), "{:?}", r.as_ref().err());
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
        assert_eq!(read_acl(), Some(before));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        // the user said to go on: saved, with the plain permissions only
        let r = save(&text(b"three\n"), &path, Encoding::Utf8, false, false, true, &ctx());
        place::REFUSE_ACL_HERE.with(|r| r.set(false));
        r.unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"three\n");
        assert_eq!(read_acl(), None);
        assert_eq!(mode(), 0o644);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_save_keeps_the_files_permissions_and_is_private_while_written() {
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("unixmode");
        let path = dir.join("secret.txt");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut doc = Document::from_text(b"new secret");
        save(&doc.snapshot(), &path, Encoding::Utf8, false, false, false, &ctx()).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o7777, 0o600);
        // the temp file a save writes: only its owner can read it
        let old = fs::metadata(&path).ok();
        let temp = dir.join(".slate-save-test.tmp");
        drop(place::create_temp(&temp, old.as_ref()).unwrap());
        assert_eq!(fs::metadata(&temp).unwrap().permissions().mode() & 0o077, 0);
        // a new file gets the usual permissions
        let new = dir.join("new.txt");
        save(&doc.snapshot(), &new, Encoding::Utf8, false, false, false, &ctx()).unwrap();
        assert_ne!(fs::metadata(&new).unwrap().permissions().mode() & 0o044, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_save_keeps_alternate_streams_and_encryption_marks() {
        // (the "downloaded from the internet" mark is such a stream: a rename into place would drop it)
        let dir = test_dir("streams");
        let path = dir.join("downloaded.txt");
        fs::write(&path, b"old").unwrap();
        let mark = PathBuf::from(format!("{}:Zone.Identifier", path.display()));
        fs::write(&mark, b"[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        let m = fs::metadata(&path).unwrap();
        assert!(place::special(&path, &m));
        let mut doc = Document::from_text(b"edited");
        save(&doc.snapshot(), &path, Encoding::Utf8, false, false, false, &ctx()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"edited");
        assert_eq!(fs::read(&mark).unwrap(), b"[ZoneTransfer]\r\nZoneId=3\r\n");
        assert_eq!(names(&dir), ["downloaded.txt"]);
        // a plain file: renamed into place as always
        let plain = dir.join("plain.txt");
        fs::write(&plain, b"x").unwrap();
        assert!(!place::has_streams(&plain));
        assert!(!place::special(&plain, &fs::metadata(&plain).unwrap()));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The DACL of `path` as icacls lists it (one line per entry, the file name taken out).
    #[cfg(windows)]
    fn acl_lines(path: &Path) -> Vec<String> {
        let out = std::process::Command::new("icacls").arg(path).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).replace(&path.display().to_string(), "");
        text.lines().map(|l| l.trim().to_string()).filter(|l| l.contains(':') && !l.starts_with("Successfully")).collect()
    }

    #[cfg(windows)]
    #[test]
    fn a_private_file_moved_into_a_shared_folder_stays_private() {
        // A file made in a folder only its owner can read keeps that list when it's moved (on the same drive) into a
        // folder others can read, every entry still marked inherited. Saving must keep it, not give it the new
        // folder's: others could read it from then on.
        let dir = test_dir("moved-private");
        let (private, shared) = (dir.join("private"), dir.join("shared"));
        fs::create_dir_all(&private).unwrap();
        fs::create_dir_all(&shared).unwrap();
        let me = std::env::var("USERNAME").unwrap();
        let icacls = |args: &[&str]| std::process::Command::new("icacls").args(args).output().unwrap().status.success();
        assert!(icacls(&[private.to_str().unwrap(), "/inheritance:r", "/grant:r", &format!("{me}:(OI)(CI)F")]));
        // (others may read what's in the shared folder)
        assert!(icacls(&[shared.to_str().unwrap(), "/grant", "*S-1-5-32-545:(OI)(CI)R"]));
        let made = private.join("notes.txt");
        fs::write(&made, b"secret").unwrap();
        let path = shared.join("notes.txt");
        fs::rename(&made, &path).unwrap();
        let before = acl_lines(&path);
        assert!(!before.iter().any(|l| l.contains("S-1-5-32-545") || l.contains("BUILTIN\\Users")), "{before:?}");
        let mut doc = Document::from_text(b"still secret");
        save(&doc.snapshot(), &path, Encoding::Utf8, false, false, false, &ctx()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"still secret");
        assert_eq!(acl_lines(&path), before);
        assert_eq!(names(&shared), ["notes.txt"]);
        let _ = icacls(&[private.to_str().unwrap(), "/reset", "/T"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn replace_file_puts_a_file_in_place_of_one_still_open() {
        use place::replace_file;
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;
        let dir = test_dir("replacefile");
        let target = dir.join("t.txt");
        fs::write(&target, b"old content of the file").unwrap();
        // Slate reading it (a big file): open with delete sharing.
        let src = Source::open_file(&target).unwrap();
        let temp = dir.join("new.tmp");
        fs::write(&temp, b"NEW content").unwrap();
        assert_eq!(replace_file(&temp, &target, &dir), Ok(true));
        assert_eq!(fs::read(&target).unwrap(), b"NEW content");
        let mut old = Vec::new();
        src.read_into(0, 23, &mut old);
        assert_eq!(old, b"old content of the file");
        drop(src);
        assert_eq!(names(&dir), ["t.txt"]);
        // Another program has it open without delete sharing: nothing can replace it, and nothing changes.
        let other = OpenOptions::new().read(true).share_mode(0x1).open(&target).unwrap();
        fs::write(&temp, b"newer").unwrap();
        assert_eq!(replace_file(&temp, &target, &dir), Ok(false));
        fs::remove_file(&temp).unwrap();
        let mut doc = Document::from_text(b"newer");
        assert!(save(&doc.snapshot(), &target, Encoding::Utf8, false, false, false, &ctx()).is_err());
        drop(other);
        assert_eq!(fs::read(&target).unwrap(), b"NEW content");
        assert_eq!(names(&dir), ["t.txt"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A file Slate reads from disk, saved on a network share (where the POSIX rename isn't supported and a plain
    /// one can't replace a file still open). Needs `SLATE_TEST_SHARE`: a folder on a share (e.g. reached through
    /// `\\localhost\C$\...`); skipped without it.
    #[cfg(windows)]
    #[test]
    fn files_read_from_a_share_save_over_it() {
        let Some(share) = std::env::var_os("SLATE_TEST_SHARE") else { return };
        let dir = PathBuf::from(share).join(format!("slate-test-{}-share", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.log");
        let original: Vec<u8> = (0..200_000u32).flat_map(|i| format!("line {i}\n").into_bytes()).collect();
        fs::write(&path, &original).unwrap();
        let (mut doc, src) = edited(&path);
        save(&doc.snapshot(), &path, Encoding::Utf8, false, false, false, &ctx()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), [b"EDIT\n".as_slice(), &original].concat());
        let mut old = Vec::new();
        src.read_into(0, 12, &mut old);
        assert_eq!(&old, b"line 0\nline ");
        drop((doc, src));
        assert_eq!(names(&dir), ["big.log"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
