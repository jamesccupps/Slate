//! Updates from GitHub. Slate asks GitHub for the latest published release of `REPO` (at most once a day, and from
//! Help → Check for updates). A newer one shows up in the status bar. Updating downloads the release's Slate.exe,
//! checks it against the release's Slate.exe.sha256, moves the running exe aside (Windows lets a running program be
//! renamed but not overwritten), puts the new one in its place and restarts. The session brings the tabs and their
//! unsaved text back. If the new version doesn't start (blocked by Windows, or it fails right away), the old one goes
//! back in place and starts instead; old copies are deleted by the next normal start.
//!
//! Releases are made by the GitHub workflow in `.github/workflows/build.yml` when a `v*` tag is pushed (as drafts;
//! a release only counts once it's published). What this needs from a release never changes, as every version
//! already out there reads it: the tag `vX.Y.Z`, and the assets `Slate.exe` and `Slate.exe.sha256`
//! ("<64 hex digits>  Slate.exe").
//!
//! Betas (Settings → Get beta versions) are pre-releases numbered X.Y.9N: beta N of X.(Y+1).0 (`Version::is_beta`).
//! GitHub's "latest" release is never a pre-release, so nothing that asks for it sees them (every Slate on the stable
//! updates, Scoop, the website's button, apt); with betas on, Slate asks for the newest of the last releases
//! (`newest`). The version they're betas of is a higher number, so it replaces them by itself. Turning betas off on
//! one that's newer than the latest stable version offers that version now: the one time Slate installs an older
//! version, only when asked.

use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows::core::{HSTRING, PCWSTR, w};

use crate::core::job::Ctx;

pub const REPO: &str = "jamesccupps/Slate";
/// Downloads bigger than this aren't Slate (the exe is a few MB).
const MAX_EXE: usize = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// `v1.2.3`, `1.2` (build metadata after `+` is ignored). A pre-release (`1.2.3-beta`) isn't a version that
    /// gets offered: None.
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim().trim_start_matches(['v', 'V']);
        let s = s.split('+').next()?;
        if s.is_empty() || s.contains('-') {
            return None;
        }
        let mut parts = s.split('.');
        let mut num = || -> Option<u32> { parts.next().map_or(Some(0), |p| p.parse().ok()) };
        let v = Version(num()?, num()?, num()?);
        // (nothing after the third: "1.2.3.4" isn't 1.2.3)
        parts.next().is_none().then_some(v)
    }

    /// A beta: a patch number of 90 and up is beta N of the next minor version (0.23.91 is 0.24.0 beta 1). A plain
    /// number, so every Slate out there, Scoop and winget compare it as they always have, and the version it's a beta
    /// of is higher: it replaces the beta by itself. (A stable patch release never gets that far.)
    pub fn is_beta(self) -> bool {
        self.2 >= 90
    }

    /// The version a beta leads to (0.23.91: 0.24.0); a stable version's own.
    pub fn leads_to(self) -> Version {
        if self.is_beta() { Version(self.0, self.1 + 1, 0) } else { self }
    }

    /// This Slate's version (test mode can pretend to be an older one; a stray variable outside it would have the
    /// latest release offered for ever).
    pub fn current() -> Version {
        std::env::var("SLATE_UPDATE_TEST_VERSION")
            .ok()
            .filter(|_| super::win::testing())
            .and_then(|v| Version::parse(&v))
            .or_else(|| Version::parse(env!("CARGO_PKG_VERSION")))
            .unwrap_or(Version(0, 0, 0))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        if self.is_beta() {
            return write!(f, "{}.{}.0 beta {}", self.0, self.1 + 1, self.2 - 90);
        }
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// The release's page (what's new).
    pub page: String,
    pub exe_url: String,
    /// Bytes (for progress).
    pub exe_size: u64,
    pub sha_url: String,
}

/// Reads the release from GitHub's answer to `releases/latest`.
pub fn parse_release(json: &[u8]) -> Result<Release, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|_| "GitHub sent something unexpected".to_string())?;
    release_of(&v)
}

/// The newest release in GitHub's answer to `releases` (a list, newest first; betas included), of those that can be
/// used (published, with a version and the files). None that can: the first one's reason.
pub fn parse_releases(json: &[u8]) -> Result<Release, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|_| "GitHub sent something unexpected".to_string())?;
    let list = v.as_array().ok_or("GitHub sent something unexpected")?;
    let all: Vec<Result<Release, String>> =
        list.iter().filter(|r| !r["draft"].as_bool().unwrap_or(false)).map(release_of).collect();
    let best = all.iter().filter_map(|r| r.as_ref().ok()).max_by_key(|r| r.version).cloned();
    match (best, all.into_iter().next()) {
        (Some(r), _) => Ok(r),
        (None, Some(Err(e))) => Err(e),
        _ => Err("There's no published release on GitHub yet".into()),
    }
}

fn release_of(v: &serde_json::Value) -> Result<Release, String> {
    let tag = v["tag_name"].as_str().ok_or("The latest release has no version")?;
    let version = Version::parse(tag).ok_or_else(|| format!("The latest release has an odd version ({tag})"))?;
    let assets = v["assets"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let asset = |name: &str| assets.iter().find(|a| a["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name)));
    // (only from this repository's own release downloads, whatever the answer names)
    let ours = format!("https://github.com/{REPO}/releases/download/");
    let url = |name: &str| -> Result<Option<String>, String> {
        match asset(name).and_then(|a| a["browser_download_url"].as_str()) {
            Some(u) if u.get(..ours.len()).is_some_and(|p| p.eq_ignore_ascii_case(&ours)) => Ok(Some(u.to_string())),
            Some(_) => Err(format!("The latest release's {name} isn't on Slate's release page, so it isn't used")),
            None => Ok(None),
        }
    };
    Ok(Release {
        version,
        page: v["html_url"].as_str().unwrap_or("").to_string(),
        exe_url: url("Slate.exe")?.ok_or("The latest release has no Slate.exe")?,
        exe_size: asset("Slate.exe").and_then(|a| a["size"].as_u64()).unwrap_or(0),
        // (Without it the download can't be checked: such a release isn't offered.)
        sha_url: url("Slate.exe.sha256")?.ok_or("The latest release has no checksum (Slate.exe.sha256)")?,
    })
}

/// The SHA-256 at the start of a `sha256sum`-style line ("<64 hex digits>  Slate.exe").
pub fn parse_sha(text: &[u8]) -> Option<[u8; 32]> {
    let hex = text.trim_ascii_start().get(..64)?;
    let mut out = [0u8; 32];
    for (i, pair) in hex.chunks(2).enumerate() {
        if !pair.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        out[i] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

pub fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) }.is_ok().then_some(out)
}

// ---- HTTPS ----

struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn net_error(e: windows::core::Error) -> String {
    // WinHTTP's own error codes (12xxx)
    match (e.code().0 & 0xFFFF) as u32 {
        12002 => "GitHub didn't answer in time".into(),
        12007 | 12029 => "GitHub can't be reached (no internet connection?)".into(),
        12175 | 12038 | 12044 | 12045 | 12169 => "The secure connection to GitHub failed".into(),
        n => format!("Couldn't reach GitHub (error {n})"),
    }
}

/// GETs an https `url` (following redirects, which release downloads go through) and passes the body to `sink`.
fn get(url: &str, accept: &str, ctx: Option<&Ctx>, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
    let rest = url.strip_prefix("https://").ok_or("Only https downloads are allowed")?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let path = if path.is_empty() { "/" } else { path };
    unsafe {
        let agent = HSTRING::from(format!("Slate/{}", env!("CARGO_PKG_VERSION")));
        let session = Handle(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(net_error(windows::core::Error::from_win32()));
        }
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 30_000);
        let conn = Handle(WinHttpConnect(session.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if conn.0.is_null() {
            return Err(net_error(windows::core::Error::from_win32()));
        }
        let req = Handle(WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if req.0.is_null() {
            return Err(net_error(windows::core::Error::from_win32()));
        }
        let headers: Vec<u16> = format!("Accept: {accept}\r\n").encode_utf16().collect();
        WinHttpSendRequest(req.0, Some(&headers), None, 0, 0, 0).map_err(net_error)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(net_error)?;
        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(net_error)?;
        match status {
            200 => {}
            404 => return Err("There's no published release on GitHub yet".into()),
            403 | 429 => return Err("GitHub is busy right now; try again later".into()),
            s => return Err(format!("GitHub answered with an error ({s})")),
        }
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if ctx.is_some_and(|c| c.cancelled()) {
                return Err("Cancelled".into());
            }
            let mut got = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut got).map_err(net_error)?;
            if got == 0 {
                return Ok(());
            }
            sink(&buf[..got as usize])?;
        }
    }
}

fn get_all(url: &str, accept: &str, max: usize, ctx: Option<&Ctx>) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    get(url, accept, ctx, &mut |chunk| {
        body.extend_from_slice(chunk);
        if let Some(c) = ctx {
            c.set(body.len() as u64);
        }
        if body.len() > max { Err("The download is bigger than expected".into()) } else { Ok(()) }
    })?;
    Ok(body)
}

/// Asks GitHub for the latest published release.
pub fn latest() -> Result<Release, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    parse_release(&get_all(&url, "application/vnd.github+json", 1 << 20, None)?)
}

/// The release to offer: the latest published one, or with `beta`, the newest of the last ten (betas are
/// pre-releases, which "latest" never is).
pub fn newest(beta: bool) -> Result<Release, String> {
    if !beta {
        return latest();
    }
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=10");
    parse_releases(&get_all(&url, "application/vnd.github+json", 4 << 20, None)?)
}

/// Downloads the release's Slate.exe next to the running one and checks it against the release's checksum.
/// Returns the downloaded file.
pub fn download(rel: &Release, ctx: &Ctx) -> Result<PathBuf, String> {
    let want = parse_sha(&get_all(&rel.sha_url, "application/octet-stream", 4096, None)?).ok_or("The release's checksum can't be read")?;
    let exe = get_all(&rel.exe_url, "application/octet-stream", MAX_EXE, Some(ctx))?;
    if !exe.starts_with(b"MZ") || sha256(&exe) != Some(want) {
        return Err("The download doesn't match the release's checksum, so it wasn't installed".into());
    }
    // (its own version, which its signature covers, must be the release's: else whoever could publish a release could
    // hand every copy an older signed Slate under a higher number, after which none would update again)
    if file_version(&exe) != Some(rel.version) {
        return Err(format!("The download isn't Slate {} as the release says, so it wasn't installed", rel.version));
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = me.parent().ok_or("Can't tell where Slate is")?;
    let tmp = dir.join(format!("Slate.update-{}.exe", std::process::id()));
    // On the disk before it takes Slate.exe's place (after a power cut a renamed file can come back empty).
    let written = fs::File::create(&tmp).and_then(|mut f| {
        use std::io::Write;
        f.write_all(&exe)?;
        f.sync_all()
    });
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Can't write to {} ({e})", dir.display()));
    }
    if let Err(e) = same_publisher(&signer_of(&me), &signer_of(&tmp)) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

/// The version an exe's version resource gives (VS_FIXEDFILEINFO, which starts with its signature and its structure's
/// version, 1.0: build.rs writes it), looked for in its resource section only.
///
/// Those 8 bytes are never one constant in Slate's code: 0.16.1 and 0.17.0 had them as one and took the first place
/// they were in a download, which was that constant (in `.rdata`, before the resources), so they refused every update
/// ("The download isn't Slate … as the release says"). They still read a download that way, so a release must have
/// the 8 bytes once, in its version resource: `scripts/check-version.ps1` makes sure of that in every build.
fn file_version(exe: &[u8]) -> Option<Version> {
    let word = |i: usize| Some(u32::from_le_bytes(exe.get(i..i + 4)?.try_into().ok()?));
    let half = |i: usize| Some(u16::from_le_bytes(exe.get(i..i + 2)?.try_into().ok()?) as usize);
    // the PE's section table: the resources' place in the file
    let pe = word(0x3C)? as usize;
    if exe.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let (count, optional) = (half(pe + 6)?, half(pe + 20)?);
    let rsrc = (0..count).map(|k| pe + 24 + optional + k * 40).find(|&s| exe.get(s..s + 8) == Some(b".rsrc\0\0\0"))?;
    let (from, len) = (word(rsrc + 20)? as usize, word(rsrc + 16)? as usize);
    let res = exe.get(from..from.checked_add(len)?.min(exe.len()))?;
    // (the head put together while running, so the program never holds it as one constant)
    let mut head = [0u8; 8];
    head[..4].copy_from_slice(&std::hint::black_box(0xFEEF_04BDu32).to_le_bytes());
    head[4..].copy_from_slice(&std::hint::black_box(0x0001_0000u32).to_le_bytes());
    let at = from + memchr::memmem::find(res, &head)? + 8;
    let (ms, ls) = (word(at)?, word(at + 4)?);
    Some(Version(ms >> 16, ms & 0xFFFF, ls >> 16))
}

/// Who signed a file: the certificate's name ("James Cupps") and the identity behind it. Artifact Signing's
/// certificates last days, but each names the identity it validated as an extended key usage under
/// 1.3.6.1.4.1.311.97, the same in every certificate it makes for that identity (the ones under
/// 1.3.6.1.4.1.311.97.1, the service's own, the same for everyone, aren't counted).
#[derive(Debug, Clone, PartialEq)]
pub struct Signer {
    pub name: String,
    /// Those usages (sorted).
    pub ids: Vec<String>,
}

/// What a file's Authenticode signature says on this PC.
#[derive(Debug, Clone, PartialEq)]
pub enum Signature {
    /// It has none (0.7.0 and older, a local build).
    None,
    /// It checks out here: who signed it.
    Valid(Signer),
    /// It has one that doesn't check out on this PC (a root certificate it doesn't have or doesn't trust, a policy,
    /// a file changed since it was signed): WinVerifyTrust's answer.
    Unverified(i32),
}

/// Identities besides the running exe's own that an update may be signed with. Artifact Signing's identity changes
/// when it's validated again (a new name or address, a new account): add the new one's usage here one release before
/// signing with it, so the copies out there take it.
const ALSO_TRUSTED: &[&str] = &[];

/// An update has to come from the publisher this Slate came from: when the running exe's signature checks out on
/// this PC, the download's must as well, by the same name and with every identity the running one's names (or by an
/// identity in `ALSO_TRUSTED`). A Slate that isn't signed (0.7.0 and older, a local build) has nothing to compare
/// with and goes by the checksum alone. One that is signed but whose signature can't be checked on this PC
/// doesn't update itself: the checksum alone comes from the same release, so it would take whatever that holds.
pub fn same_publisher(current: &Signature, new: &Signature) -> Result<(), String> {
    let a = match current {
        Signature::None => return Ok(()),
        Signature::Unverified(code) => {
            return Err(format!(
                "This Slate is signed, but Windows can't check its signature on this PC (0x{:08X}), so it doesn't \
                 install updates by itself: download the new version from github.com/jamesccupps/Slate",
                *code as u32
            ));
        }
        Signature::Valid(a) => a,
    };
    match new {
        Signature::Valid(b) if a.name == b.name && a.ids.iter().all(|id| b.ids.contains(id)) => Ok(()),
        Signature::Valid(b) if b.ids.iter().any(|id| ALSO_TRUSTED.contains(&id.as_str())) => Ok(()),
        Signature::Valid(b) if a.name == b.name => Err(format!(
            "The download is signed by {} with another identity than this Slate's, so it wasn't installed: download \
             the new version from github.com/jamesccupps/Slate",
            a.name
        )),
        _ => Err(format!("The download isn't signed by {} like this Slate is, so it wasn't installed", a.name)),
    }
}

/// What a file's Authenticode signature says on this PC (`Signature`). Revocation isn't looked up online (the
/// certificates last days; the signature's timestamp keeps it valid after).
pub fn signer_of(path: &Path) -> Signature {
    use windows::Win32::Foundation::{HWND, INVALID_HANDLE_VALUE};
    use windows::Win32::Security::Cryptography::{
        CERT_FIND_EXT_ONLY_ENHKEY_USAGE_FLAG, CERT_NAME_SIMPLE_DISPLAY_TYPE, CTL_USAGE, CertGetEnhancedKeyUsage,
        CertGetNameStringW,
    };
    use windows::Win32::Security::WinTrust::*;
    let wide = HSTRING::from(path.as_os_str());
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wide.as_ptr()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let no_ui = HWND(INVALID_HANDLE_VALUE.0);
    let mut found = None;
    // (TRUST_E_NOSIGNATURE: not signed at all)
    const NO_SIGNATURE: i32 = 0x800B_0100_u32 as i32;
    let answer;
    unsafe {
        answer = WinVerifyTrust(no_ui, &mut action, &mut data as *mut _ as *mut _);
        if answer == 0 {
            let prov = WTHelperProvDataFromStateData(data.hWVTStateData);
            let signer = if prov.is_null() { std::ptr::null_mut() } else { WTHelperGetProvSignerFromChain(prov, 0, false, 0) };
            if !signer.is_null() && !(*signer).pasCertChain.is_null() {
                let cert = (*(*signer).pasCertChain).pCert;
                let mut buf = [0u16; 256];
                let n = CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut buf)) as usize;
                if n > 1 {
                    let mut ids = Vec::new();
                    let mut len = 0u32;
                    let flags = CERT_FIND_EXT_ONLY_ENHKEY_USAGE_FLAG.0;
                    if CertGetEnhancedKeyUsage(cert, flags, None, &mut len).is_ok() && len > 0 {
                        let mut usage = vec![0u64; (len as usize).div_ceil(8)];
                        let u = usage.as_mut_ptr() as *mut CTL_USAGE;
                        if CertGetEnhancedKeyUsage(cert, flags, Some(u), &mut len).is_ok() {
                            for i in 0..(*u).cUsageIdentifier as usize {
                                if let Ok(oid) = (*(*u).rgpszUsageIdentifier.add(i)).to_string() {
                                    if oid.starts_with("1.3.6.1.4.1.311.97.") && !oid.starts_with("1.3.6.1.4.1.311.97.1.") {
                                        ids.push(oid);
                                    }
                                }
                            }
                        }
                    }
                    ids.sort();
                    found = Some(Signer { name: String::from_utf16_lossy(&buf[..n - 1]), ids });
                }
            }
        }
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(no_ui, &mut action, &mut data as *mut _ as *mut _);
    }
    match (answer, found) {
        (0, Some(s)) => Signature::Valid(s),
        (NO_SIGNATURE, _) => Signature::None,
        (code, _) => Signature::Unverified(code),
    }
}

/// Whether Slate can replace itself where it is (not, say, in Program Files without administrator rights).
pub fn can_replace() -> bool {
    let Some(dir) = super::settings::exe_dir() else { return false };
    let probe = dir.join(format!("Slate.update-{}.probe", std::process::id()));
    let ok = fs::File::create(&probe).is_ok();
    let _ = fs::remove_file(&probe);
    ok
}

/// Windows, or a virus scanner looking at a new file, can hold a file for a moment: tries again for a few seconds.
fn retry(mut f: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match f() {
            // access denied, sharing violation, lock violation
            Err(e) if tries < 20 && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            r => return r,
        }
    }
}

/// The running version's exe after `install` moved it aside, and the version installed in its place.
static REPLACED: std::sync::Mutex<Option<(PathBuf, Version)>> = std::sync::Mutex::new(None);

/// Set while `install` swaps the exe (for that moment there's no Slate.exe): closing waits for it (`wait_for_swap`).
static SWAPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called before Slate ends: lets an exe swap in progress finish.
pub fn wait_for_swap() {
    let start = std::time::Instant::now();
    while SWAPPING.load(std::sync::atomic::Ordering::SeqCst) && start.elapsed() < std::time::Duration::from_secs(10) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Puts the downloaded exe (`version`) in place of the running one, which is renamed aside.
pub fn install(new_exe: &Path, version: Version) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::atomic::Ordering;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let old = me.with_file_name(format!("Slate.old-{stamp}.exe"));
    // A virus scanner looks at a new exe for a moment: wait until nothing else has it open, so the two renames below
    // follow each other at once.
    if let Err(e) = retry(|| fs::OpenOptions::new().read(true).share_mode(0).open(new_exe).map(drop)) {
        let _ = fs::remove_file(new_exe);
        return Err(format!("Another program holds the downloaded version ({e})"));
    }
    SWAPPING.store(true, Ordering::SeqCst);
    let r = swap_in(&me, new_exe, &old);
    SWAPPING.store(false, Ordering::SeqCst);
    r?;
    *REPLACED.lock().unwrap_or_else(|e| e.into_inner()) = Some((old, version));
    Ok(())
}

fn swap_in(me: &Path, new_exe: &Path, old: &Path) -> Result<(), String> {
    if let Err(e) = retry(|| fs::rename(me, old)) {
        let _ = fs::remove_file(new_exe);
        return Err(format!("Couldn't move the running version aside ({e})"));
    }
    if let Err(e) = retry(|| fs::rename(new_exe, me)) {
        // This version back in place; if even that fails, a copy of it (a running exe can be read).
        if retry(|| fs::rename(old, me)).is_err() && fs::copy(old, me).is_err() {
            return Err(format!("Couldn't put the new version in place ({e}); the downloaded one is {}", new_exe.display()));
        }
        let _ = fs::remove_file(new_exe);
        return Err(format!("Couldn't put the new version in place ({e})"));
    }
    Ok(())
}

/// Starts the new Slate (after this one has closed its window and written the session). If it doesn't start (Windows
/// blocks it, or it ends with an error within a few seconds), this version goes back in place and starts instead.
pub fn restart() {
    let Ok(me) = std::env::current_exe() else { return };
    let replaced = REPLACED.lock().unwrap_or_else(|e| e.into_inner()).take();
    // The new one is the running Slate right away; this one only watches.
    super::release_instance_lock();
    let failed = match std::process::Command::new(&me).arg("--updated").spawn() {
        Ok(mut child) => {
            let start = std::time::Instant::now();
            loop {
                match child.try_wait() {
                    Ok(None) if start.elapsed() < std::time::Duration::from_secs(15) => {
                        std::thread::sleep(std::time::Duration::from_millis(100))
                    }
                    Ok(Some(status)) => break !status.success(),
                    // Still running after a while: it started.
                    _ => break false,
                }
            }
        }
        Err(_) => true,
    };
    if let (true, Some((old, version))) = (failed, replaced) {
        roll_back(&me, &old, version);
    }
}

/// Puts this version (moved aside to `old`) back in place of the new one (`version`) and starts it.
fn roll_back(me: &Path, old: &Path, version: Version) {
    if swap_back(me, old) {
        let _ = std::process::Command::new(me).arg("--update-failed").arg(version.to_string()).spawn();
    }
}

/// `old` back in place of `me` (which is kept as Slate.update-failed-*.exe until the next start cleans up). The new
/// one may be gone already: a virus scanner can remove an exe it doesn't trust.
fn swap_back(me: &Path, old: &Path) -> bool {
    if !old.exists() {
        return false;
    }
    let failed = me.with_file_name(format!("Slate.update-failed-{}.exe", std::process::id()));
    let moved = me.exists();
    if moved && retry(|| fs::rename(me, &failed)).is_err() {
        return false;
    }
    if retry(|| fs::rename(old, me)).is_err() {
        if moved {
            let _ = fs::rename(&failed, me);
        }
        return false;
    }
    true
}

/// Started by `restart`: waits (a few seconds at most) for the old Slate to exit.
pub fn wait_for(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(h, 15_000);
            let _ = CloseHandle(h);
        }
    }
}

/// Opens the release's page in the browser.
pub fn show_page(rel: &Release) {
    if rel.page.starts_with("https://github.com/") {
        unsafe {
            windows::Win32::UI::Shell::ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(rel.page.as_str()),
                None,
                None,
                windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(Version::parse("v1.2.3"), Some(Version(1, 2, 3)));
        assert_eq!(Version::parse("0.2"), Some(Version(0, 2, 0)));
        assert_eq!(Version::parse("2.0.0-beta.1"), None);
        assert_eq!(Version::parse("2.0.1+ci.7"), Some(Version(2, 0, 1)));
        assert_eq!(Version::parse("vx"), None);
        assert_eq!(Version::parse(""), None);
        assert!(Version(0, 10, 0) > Version(0, 9, 9));
        assert_eq!(Version::parse("1.2.3.4"), None);
        assert_eq!(Version::parse("v1.2"), Some(Version(1, 2, 0)));
        assert_eq!(Version::parse("1.2.x"), None);
        // betas: 0.23.91 is 0.24.0 beta 1, newer than 0.23.x and older than 0.24.0
        assert!(Version(0, 23, 91).is_beta() && !Version(0, 23, 1).is_beta());
        assert_eq!(Version(0, 23, 91).to_string(), "0.24.0 beta 1");
        assert!(Version(0, 23, 0) < Version(0, 23, 91) && Version(0, 23, 91) < Version(0, 23, 92));
        assert!(Version(0, 23, 92) < Version(0, 24, 0));
        assert_eq!((Version(0, 23, 92).leads_to(), Version(0, 23, 1).leads_to()), (Version(0, 24, 0), Version(0, 23, 1)));
        assert_eq!(Version(1, 2, 3).to_string(), "1.2.3");
    }

    /// A minimal exe: MZ, a PE header with one section, `.rsrc`, holding `body`, and `before` ahead of it.
    fn fake_exe(before: &[u8], body: &[u8]) -> Vec<u8> {
        let mut exe = vec![0u8; 0x200];
        exe[..2].copy_from_slice(b"MZ");
        exe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        exe[0x80..0x84].copy_from_slice(b"PE\0\0");
        exe[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        // (no optional header: the section table follows at once)
        let s = 0x98;
        exe[s..s + 8].copy_from_slice(b".rsrc\0\0\0");
        exe[s + 16..s + 20].copy_from_slice(&(body.len() as u32).to_le_bytes());
        exe[s + 20..s + 24].copy_from_slice(&((0x200 + before.len()) as u32).to_le_bytes());
        exe.extend_from_slice(before);
        exe.extend_from_slice(body);
        exe
    }

    #[test]
    fn an_exes_own_version_is_read() {
        // (as build.rs writes VS_FIXEDFILEINFO: signature, structure version, file version 0.minor.patch)
        let head = [0xFEEF_04BDu32.to_le_bytes(), 0x0001_0000u32.to_le_bytes()].concat();
        let info = |minor: u32, patch: u32| [head.clone(), minor.to_le_bytes().to_vec(), (patch << 16).to_le_bytes().to_vec()].concat();
        assert_eq!(file_version(&fake_exe(b"", &info(17, 1))), Some(Version(0, 17, 1)));
        // The same 8 bytes before the resources aren't its version: 0.16.1 and 0.17.0 held them as a constant there
        // and read "ginning" after them as theirs.
        let constant = [head.clone(), b"ginning!".to_vec()].concat();
        assert_eq!(file_version(&fake_exe(&constant, &info(17, 1))), Some(Version(0, 17, 1)));
        assert_eq!(file_version(&fake_exe(&info(16, 1), b"no version in the resources")), None);
        assert_eq!(file_version(b"MZ without one"), None);
    }

    #[test]
    fn release_answer() {
        let json = br#"{"tag_name": "v0.3.1", "html_url": "https://github.com/jamesccupps/Slate/releases/tag/v0.3.1",
            "assets": [{"name": "Slate.exe.sha256", "browser_download_url": "https://github.com/jamesccupps/Slate/releases/download/v0.3.1/Slate.exe.sha256"},
                       {"name": "Slate.exe", "browser_download_url": "https://github.com/jamesccupps/Slate/releases/download/v0.3.1/Slate.exe"}]}"#;
        let r = parse_release(json).unwrap();
        assert_eq!(r.version, Version(0, 3, 1));
        assert_eq!(r.exe_url, "https://github.com/jamesccupps/Slate/releases/download/v0.3.1/Slate.exe");
        assert_eq!(r.sha_url, "https://github.com/jamesccupps/Slate/releases/download/v0.3.1/Slate.exe.sha256");
        // a download from anywhere else isn't taken, whatever the answer says
        let elsewhere = br#"{"tag_name": "v0.3.1", "assets": [
            {"name": "Slate.exe.sha256", "browser_download_url": "https://github.com/jamesccupps/Slate/releases/download/v0.3.1/Slate.exe.sha256"},
            {"name": "Slate.exe", "browser_download_url": "https://github.com/someone/Slate/releases/download/v0.3.1/Slate.exe"}]}"#;
        assert!(parse_release(elsewhere).is_err());
        assert!(parse_release(br#"{"tag_name": "v1.0.0", "assets": []}"#).is_err());
        // the list (betas included): the newest that can be used, whatever its place; drafts and odd ones skipped
        let rel = |tag: &str, draft: bool| {
            format!(
                r#"{{"tag_name": "{tag}", "draft": {draft}, "prerelease": true, "assets": [
                {{"name": "Slate.exe", "browser_download_url": "https://github.com/jamesccupps/Slate/releases/download/{tag}/Slate.exe"}},
                {{"name": "Slate.exe.sha256", "browser_download_url": "https://github.com/jamesccupps/Slate/releases/download/{tag}/Slate.exe.sha256"}}]}}"#
            )
        };
        let list = format!("[{}, {}, {}, {}]", rel("v0.23.0", false), rel("v0.23.92", true), rel("v0.23.91", false), rel("v0.24.0-rc1", false));
        assert_eq!(parse_releases(list.as_bytes()).unwrap().version, Version(0, 23, 91));
        let list = format!("[{}, {}]", rel("v0.23.91", false), rel("v0.24.0", false));
        assert_eq!(parse_releases(list.as_bytes()).unwrap().version, Version(0, 24, 0));
        assert!(parse_releases(b"[]").is_err());
        assert!(parse_releases(br#"{"message": "Not Found"}"#).is_err());
        // no checksum: not offered
        assert!(parse_release(br#"{"tag_name": "v1.0.0", "assets": [{"name": "Slate.exe", "browser_download_url": "https://x/Slate.exe"}]}"#).is_err());
        assert!(parse_release(b"<html>").is_err());
    }

    #[test]
    fn going_back_to_the_old_version() {
        let dir = std::env::temp_dir().join(format!("slate-swap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (me, old) = (dir.join("Slate.exe"), dir.join("Slate.old-1.exe"));
        fs::write(&me, "new").unwrap();
        fs::write(&old, "old").unwrap();
        assert!(swap_back(&me, &old));
        assert_eq!(fs::read_to_string(&me).unwrap(), "old");
        assert!(!old.exists());
        // nothing to go back to: the new one stays
        assert!(!swap_back(&me, &old));
        assert_eq!(fs::read_to_string(&me).unwrap(), "old");
        // the new one is gone (a virus scanner took it): the old one still comes back
        fs::rename(&me, &old).unwrap();
        assert!(swap_back(&me, &old));
        assert_eq!(fs::read_to_string(&me).unwrap(), "old");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn checksums() {
        let digest = sha256(b"abc").unwrap();
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(parse_sha(format!("{hex}  Slate.exe\n").as_bytes()), Some(digest));
        assert_eq!(parse_sha(hex.to_uppercase().as_bytes()), Some(digest));
        assert_eq!(parse_sha(b"not a hash"), None);
    }

    #[test]
    fn updates_come_from_the_same_publisher() {
        use Signature::{None as Unsigned, Unverified, Valid};
        let signer = |name: &str, ids: &[&str]| Valid(Signer { name: name.into(), ids: ids.iter().map(|s| s.to_string()).collect() });
        let me = signer("James Cupps", &["1.3.6.1.4.1.311.97.5.6.7.8"]);
        assert!(same_publisher(&Unsigned, &Unsigned).is_ok());
        assert!(same_publisher(&Unsigned, &signer("Someone", &[])).is_ok());
        assert!(same_publisher(&me, &me).is_ok());
        // (a usage added later is fine; one missing isn't, and that's said)
        let more = signer("James Cupps", &["1.3.6.1.4.1.311.97.2.3.4.5", "1.3.6.1.4.1.311.97.5.6.7.8"]);
        assert!(same_publisher(&me, &more).is_ok());
        let other = same_publisher(&me, &signer("James Cupps", &["1.3.6.1.4.1.311.97.9.9.9.9"]));
        assert!(other.is_err_and(|e| e.contains("another identity")));
        assert!(same_publisher(&me, &signer("Someone else", &["1.3.6.1.4.1.311.97.5.6.7.8"])).is_err());
        assert!(same_publisher(&me, &Unsigned).is_err());
        assert!(same_publisher(&me, &Unverified(0x800B_0109_u32 as i32)).is_err());
        // a signer without such usages: the name alone, as before
        assert!(same_publisher(&signer("James Cupps", &[]), &me).is_ok());
        // signed, but not checked out here: no update by itself, whatever the download is
        let here = same_publisher(&Unverified(0x800B_0109_u32 as i32), &me);
        assert!(here.is_err_and(|e| e.contains("can't check its signature") && e.contains("0x800B0109")));
    }

    #[test]
    fn signers() {
        // The test program isn't signed. Signed Slate.exe files are tried when there are some: they must all be the
        // same publisher's (SLATE_SIGNED_EXE=<path>;<path>... cargo test --lib signers)
        assert_eq!(signer_of(&std::env::current_exe().unwrap()), Signature::None);
        if let Some(list) = std::env::var_os("SLATE_SIGNED_EXE") {
            let signers: Vec<Signature> = std::env::split_paths(&list).map(|p| signer_of(&p)).collect();
            for a in &signers {
                let Signature::Valid(s) = a else { panic!("not signed, or not checked out: {a:?}") };
                assert_eq!(s.name, "James Cupps");
                assert!(!s.ids.is_empty(), "{a:?}");
                for b in &signers {
                    assert!(same_publisher(a, b).is_ok(), "{a:?} {b:?}");
                }
            }
        }
    }
}
