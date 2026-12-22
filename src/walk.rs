//! Finding the repos under the roots: VibeSpace's bulk listing
//! (`GetFileInformationByHandleEx` with `FileIdExtdDirectoryInfo`, `FileIdBothDirectoryInfo`
//! where a file system lacks it), walked from each root's verbatim `\\?\` form on a worker.
//!
//! A root that is itself a junction or symbolic link is followed (it is what the user picked);
//! inside, name-surrogate reparse points (junctions, symbolic links, mount points) are counted
//! and not followed, so no loop is possible; other reparse points (OneDrive's folders) are walked,
//! except an online-only one, whose listing OneDrive would fetch: counted, not opened.
//! The walk never enters a `.git` folder or a bare repo, goes on into working trees (nested repos
//! and submodules are rows of their own), skips the build and package folders the spec names,
//! goes at most 8 folders below a root and lists at most 200 000 folders per scan. Every path it
//! hands out is built from the raw UTF-16 names it listed, never from git's output.

use crate::discover::{self, Kind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const MAX_DEPTH: usize = 8;
pub const MAX_FOLDERS: u64 = 200_000;
const BUF: usize = 64 * 1024;

/// Folders never walked into: package stores and build output, by name (any case).
pub const SKIP: [&str; 6] = ["node_modules", ".venv", "__pycache__", ".next", ".svelte-kit", ".astro"];

/// Windows' words for an I/O error, without the "(os error 5)".
pub fn error_words(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => error_text(code as u32),
        None => e.to_string(),
    }
}

/// Windows' words for an error code, without the "(os error 5)" and the full stop.
pub fn error_text(code: u32) -> String {
    let s = std::io::Error::from_raw_os_error(code as i32).to_string();
    let s = match s.find(" (os error") {
        Some(p) => s[..p].to_string(),
        None => s,
    };
    s.trim_end_matches('.').to_string()
}

// ---------- paths ----------

/// UTF-16 path to its `\\?\` form (long paths, trailing dots and spaces, `aux.c` reach the file).
pub fn long(units: &[u16]) -> Vec<u16> {
    let bs = b'\\' as u16;
    let s: Vec<u16> = units.iter().map(|&c| if c == b'/' as u16 { bs } else { c }).collect();
    let pre = |p: &str| p.encode_utf16().collect::<Vec<u16>>();
    if s.starts_with(&pre("\\\\?\\")) {
        s
    } else if s.starts_with(&pre("\\\\")) {
        let mut v = pre("\\\\?\\UNC\\");
        v.extend_from_slice(&s[2..]);
        v
    } else {
        let mut v = pre("\\\\?\\");
        v.extend_from_slice(&s);
        v
    }
}

pub fn units(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().collect()
}

fn with_nul(v: &[u16]) -> Vec<u16> {
    let mut w = v.to_vec();
    w.push(0);
    w
}

/// A root as the walk keeps it: absolute, separators backslashes, no trailing one (a drive keeps
/// its own: `C:\`), the `\\?\` prefix dropped. Built from the exact units (a name with a lone
/// surrogate stays itself).
pub fn normalize_root(p: &Path) -> PathBuf {
    let mut u: Vec<u16> = units(p).iter().map(|&c| if c == b'/' as u16 { b'\\' as u16 } else { c }).collect();
    let pre = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    if u.starts_with(&pre("\\\\?\\UNC\\")) {
        u = pre("\\\\").into_iter().chain(u[8..].iter().copied()).collect();
    } else if u.starts_with(&pre("\\\\?\\")) {
        u = u[4..].to_vec();
    }
    while u.len() > 3 && u.last() == Some(&(b'\\' as u16)) {
        u.pop();
    }
    if u.len() == 2 && u[1] == b':' as u16 {
        u.push(b'\\' as u16);
    }
    crate::host::path_from_wide(&u)
}

/// What a path names right now, read through a handle (a link at the end followed, as git and
/// Explorer follow it): its volume serial and 128-bit file id (FILE_ID_INFO). None when either is
/// zero or it cannot be read: unknown, never "the same as" anything.
pub fn identity(path: &Path) -> Option<(u64, u128)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandleEx, OPEN_EXISTING};
    let p = with_nul(&long(&units(path)));
    // SAFETY: a NUL-terminated path; attributes only; closed below.
    let h = unsafe { CreateFileW(p.as_ptr(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: a zeroed out struct of the size given; the handle is open.
    let mut info: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandleEx(h, 18 /* FileIdInfo */, (&mut info as *mut FILE_ID_INFO).cast(), size_of::<FILE_ID_INFO>() as u32) } != 0;
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(h) };
    let id = u128::from_le_bytes(info.FileId.Identifier);
    (ok && info.VolumeSerialNumber != 0 && id != 0).then_some((info.VolumeSerialNumber, id))
}

/// A path's attributes: Ok(None) when it is not there (not found, its folder answering or not:
/// the caller decides), Err with the code for anything else.
pub fn attributes(path: &Path) -> Result<Option<u32>, u32> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
    let p = with_nul(&long(&units(path)));
    // SAFETY: a NUL-terminated path.
    let a = unsafe { GetFileAttributesW(p.as_ptr()) };
    if a != INVALID_FILE_ATTRIBUTES {
        return Ok(Some(a));
    }
    // SAFETY: right after the failing call.
    match unsafe { GetLastError() } {
        2 | 3 => Ok(None),
        e => Err(e),
    }
}

pub const ATTR_DIRECTORY: u32 = 0x10;
pub const ATTR_REPARSE: u32 = 0x400;
pub const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
pub const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// A reparse tag that names another place (junction, symbolic link, mount point, ...): the walk
/// does not follow these.
pub fn name_surrogate(tag: u32) -> bool {
    tag & 0x2000_0000 != 0
}

/// A listed name that is not one plain name: empty, `.` or `..`, ending in a dot or a
/// space, over 255 characters, or holding a control character or one of `\ / : * ? " < > |`.
/// Windows drops a trailing dot or space when it opens a plain path, and so does git (it works in
/// plain paths, even when handed a `\\?\` one), so a real folder `j.` would be checked while git
/// reads `j` beside it (a junction to anywhere on this PC). The command line's walk skips such a
/// folder and its looks refuse a repo that holds one (`discover::Off::OddName`).
pub fn odd_name(name: &[u16]) -> bool {
    let (dot, space) = (b'.' as u16, b' ' as u16);
    let bad = |c: u16| c < 32 || "\\/:*?\"<>|".encode_utf16().any(|b| b == c);
    name.is_empty() || name.len() > 255 || name == [dot] || name == [dot, dot] || matches!(name.last(), Some(&c) if c == dot || c == space) || name.iter().any(|&c| bad(c))
}

// ---------- the listing ----------

/// One folder entry.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: Vec<u16>,
    pub attrs: u32,
    pub tag: u32,
}

impl Item {
    pub fn dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }
    pub fn link(&self) -> bool {
        self.attrs & ATTR_REPARSE != 0 && name_surrogate(self.tag)
    }
    pub fn is(&self, name: &str) -> bool {
        String::from_utf16(&self.name).is_ok_and(|n| n.eq_ignore_ascii_case(name))
    }
    /// A cloud folder whose listing is not on this disk (OneDrive's online-only folders):
    /// listing it makes the provider fetch it over the network.
    pub fn online(&self) -> bool {
        self.attrs & (ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS) != 0
    }
}

/// What the walk does with a subfolder it listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sub {
    /// `.git`, a package or build folder (`SKIP`, a Cargo `target`).
    Skip,
    /// A name-surrogate reparse point: counted, not followed.
    Link,
    /// Online-only (`Item::online`): counted, not opened, as VibeSpace and VibeRescue do.
    Online,
    Walk,
}

/// `it`, a subfolder of a folder that holds a Cargo.toml when `cargo`.
fn sub_step(it: &Item, cargo: bool) -> Sub {
    if it.is(".git") || SKIP.iter().any(|s| it.is(s)) || (cargo && it.is("target")) {
        Sub::Skip
    } else if it.link() {
        Sub::Link
    } else if it.online() {
        Sub::Online
    } else {
        Sub::Walk
    }
}

/// One folder's entries, or the Windows error that stopped the listing (with what came before).
#[derive(Default, Debug)]
pub struct Listing {
    pub items: Vec<Item>,
    pub error: Option<u32>,
}

const CLASS_EXTD: i32 = 19; // FileIdExtdDirectoryInfo
const CLASS_BOTH: i32 = 10; // FileIdBothDirectoryInfo

/// Which class this scan lists with: 0 not decided, 1 Extd works, 2 the older one (FAT, some
/// shares). One per scan, never for the process.
pub type Mode = AtomicU32;

/// List a folder (its `\\?\` path, no NUL) in bulk.
pub fn list(path: &[u16], mode: &Mode) -> Listing {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandleEx, OPEN_EXISTING};
    let mut out = Listing::default();
    let p = with_nul(path);
    // SAFETY: a NUL-terminated path; list rights only; closed below.
    let h = unsafe { CreateFileW(p.as_ptr(), FILE_LIST_DIRECTORY, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        // SAFETY: right after the failing call.
        out.error = Some(unsafe { GetLastError() });
        return out;
    }
    let mut buf = vec![0u64; BUF / 8];
    let mut class = if mode.load(Ordering::Relaxed) == 2 { CLASS_BOTH } else { CLASS_EXTD };
    let mut first = true;
    loop {
        // SAFETY: a buffer of BUF bytes, 8-aligned; the handle is open.
        let ok = unsafe { GetFileInformationByHandleEx(h, class, buf.as_mut_ptr().cast(), BUF as u32) } != 0;
        if !ok {
            // SAFETY: right after the failing call.
            let e = unsafe { GetLastError() };
            if e == 18 {
                break; // ERROR_NO_MORE_FILES
            }
            if first && class == CLASS_EXTD && matches!(e, 87 | 50 | 124 | 1) {
                class = CLASS_BOTH;
                continue;
            }
            out.error = Some(e);
            break;
        }
        if first {
            mode.store(if class == CLASS_EXTD { 1 } else { 2 }, Ordering::Relaxed);
        }
        first = false;
        if !parse(&buf, class, &mut out) {
            break;
        }
        if out.items.len() > 1_000_000 {
            out.error = Some(8); // ERROR_NOT_ENOUGH_MEMORY: a folder of a million entries is told, not held
            break;
        }
    }
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(h) };
    out
}

/// One buffer of a listing into `out`. Every entry is checked against the buffer before it is
/// read: one that does not fit sets ERROR_INVALID_DATA and stops.
fn parse(buf: &[u64], class: i32, out: &mut Listing) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ID_BOTH_DIR_INFO, FILE_ID_EXTD_DIR_INFO};
    let size = buf.len() * 8;
    let (whole, header) = if class == CLASS_EXTD {
        (size_of::<FILE_ID_EXTD_DIR_INFO>(), std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileName))
    } else {
        (size_of::<FILE_ID_BOTH_DIR_INFO>(), std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName))
    };
    let base = buf.as_ptr() as *const u8;
    let mut off = 0usize;
    loop {
        if !off.is_multiple_of(8) || off + whole > size {
            out.error = Some(13); // ERROR_INVALID_DATA
            return false;
        }
        // SAFETY: the struct fits whole inside the buffer at an 8-aligned offset (checked above).
        let (next, attrs, tag, name_bytes) = unsafe {
            if class == CLASS_EXTD {
                let d = &*(base.add(off) as *const FILE_ID_EXTD_DIR_INFO);
                (d.NextEntryOffset, d.FileAttributes, d.ReparsePointTag, d.FileNameLength as usize)
            } else {
                let d = &*(base.add(off) as *const FILE_ID_BOTH_DIR_INFO);
                // For a reparse point this field holds its tag (as FindFirstFile reads it).
                (d.NextEntryOffset, d.FileAttributes, if d.FileAttributes & ATTR_REPARSE != 0 { d.EaSize } else { 0 }, d.FileNameLength as usize)
            }
        };
        if off + header + name_bytes > size || (next != 0 && (next as usize) < header) {
            out.error = Some(13);
            return false;
        }
        // SAFETY: the name lies inside the buffer (checked above); u16 alignment holds (8-aligned
        // entry, even header offset).
        let name = unsafe { std::slice::from_raw_parts(base.add(off + header) as *const u16, name_bytes / 2) };
        let dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
        if !dot && !name.is_empty() {
            out.items.push(Item { name: name.to_vec(), attrs, tag });
        }
        if next == 0 {
            return true;
        }
        off += next as usize;
    }
}

// ---------- the command line's hold on a place (cli_guard's walk) ----------

/// The path rule's places with no server at all: a share is never taken (the command line's
/// reads of a repo's files, the folder git runs in, a git.exe candidate). The shared
/// guard's own.
pub use crate::cli_guard::NoServers;

/// A walked verbatim path (`\\?\X:\...`, `cli_guard::Walked::as_path`) as the plain path a program
/// that cannot take verbatim paths is given (`X:\...`). None for any other form (a volume reached
/// by its GUID, a share): such a place is never handed to git.
pub fn plain_of(verbatim: &Path) -> Option<PathBuf> {
    let u = units(verbatim);
    let pre: Vec<u16> = "\\\\?\\".encode_utf16().collect();
    let rest = u.strip_prefix(pre.as_slice())?;
    let drive = rest.len() >= 3 && rest[0] < 128 && (rest[0] as u8).is_ascii_alphabetic() && rest[1] == b':' as u16 && rest[2] == b'\\' as u16;
    drive.then(|| crate::host::path_from_wide(rest))
}

/// Why the command line will not hold a place (`hold`): a code of `discover::Off`.
fn off_of(r: crate::cli_guard::WalkRefusal) -> crate::discover::Off {
    use crate::cli_guard::WalkRefusal as W;
    use crate::discover::Off;
    match r {
        W::Network => Off::OffMachine,
        W::Device => Off::Device,
        W::OddName => Off::OddName,
        W::Link | W::TooDeep => Off::Link,
        W::Placeholder | W::NotAFolder | W::Missing { .. } | W::Os(_) | W::Changed => Off::Unlisted,
    }
}

/// A place on this PC the command line holds by identity: walked from the
/// drive down by the guard, every step opened as itself (no link followed, no name with a trailing
/// dot or space, no cloud placeholder), and its plain path (`path`) proved to name exactly that
/// place, so a program that only takes plain paths (git) is handed the place that was checked.
/// Holds no handle: `holds` walks it again, from the drive down, right before each use.
pub struct Held {
    walked: crate::cli_guard::Walked,
    plain: PathBuf,
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held").field("plain", &self.plain).finish()
    }
}

impl Held {
    /// The plain path that names the place (`X:\...`, the names as the volume stores them).
    pub fn path(&self) -> &Path {
        &self.plain
    }

    /// Whether the place is a folder (else a plain file: the walk refuses links and placeholders).
    pub fn is_folder(&self) -> bool {
        self.walked.is_folder()
    }

    /// Whether the plain path still names the very place that was held: walked again from the
    /// drive down by the same strict rule, step for step the same folders and file by identity
    /// (`cli_guard::Walked::rewalk`). The new walk's handle is let go at once.
    pub fn holds(&self) -> bool {
        self.reprove().is_some()
    }

    /// `holds`, keeping the new walk: its last folder's handle (opened as itself, shared for
    /// reading, writing and deleting) stays open for as long as the caller keeps the `Walked`.
    /// NTFS then refuses to rename or move that folder or any folder above it, so the place cannot
    /// be swapped while a program runs there (`read::Ctx::output`). None: not the same.
    pub fn reprove(&self) -> Option<crate::cli_guard::Walked> {
        self.walked.rewalk().ok()
    }
}

/// `path` held as the command line holds a place git will run in, or a git.exe it will start
/// (`Held`). The path rule (no server), then the guard's walk with `junctions` (a junction onto a
/// folder of this PC judged by its target; `false` refuses every link on the way); the walked
/// verbatim path (the target's, past a junction) must be a drive path; its plain form is walked
/// again with NO link allowed at any step, and must come out as the very same verbatim path: then
/// the plain path has no part Windows would rewrite (a trailing dot or space, a short name) and no
/// reparse point at any step, so it names exactly what was walked. git takes no verbatim path (it
/// works in plain ones even when handed `\\?\`: measured with git 2.53), so this is how it gets
/// the checked place. Err: why, as `discover::Off` (`Unlisted` for Windows' own refusals, a
/// placeholder, a place that is not there), with the walk's own refusal when a walk made it (None:
pub fn hold(path: &Path, junctions: bool) -> Result<Held, (crate::discover::Off, Option<crate::cli_guard::WalkRefusal>)> {
    use crate::cli_guard::{self as guard, Refusal, WalkRules};
    use crate::discover::Off;
    let checked = |p: &Path| {
        guard::check_path(p, Path::new(""), &NoServers).map_err(|r| match r {
            Refusal::UnknownServer | Refusal::ServerForm | Refusal::VerbatimShare => (Off::OffMachine, None),
            Refusal::Device => (Off::Device, None),
            _ => (Off::Unlisted, None),
        })
    };
    let walk = |c: &guard::Checked, rules: WalkRules| guard::walk(c, rules).map_err(|r| (off_of(r), Some(r)));
    let first = walk(&checked(path)?, WalkRules { junctions, ..WalkRules::default() })?;
    let plain = plain_of(first.as_path()).ok_or((Off::Device, None))?;
    drop(first);
    let mut strict = walk(&checked(&plain)?, WalkRules::default())?;
    if units(strict.as_path()) != long(&units(&plain)) {
        return Err((Off::OddName, None));
    }
    strict.release();
    Ok(Held { walked: strict, plain })
}

// ---------- the walk ----------

/// A repo (or a broken `.git`) the walk found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Which root it was found under (the first, when two reach it).
    pub root: usize,
    /// Its working folder (a bare repo's own folder), from the walk's raw names.
    pub path: PathBuf,
    /// The path under its root ("" for the root itself).
    pub rel: PathBuf,
    pub kind: Kind,
    /// Its git folder (`<path>\.git`, a `.git` file's target, a bare repo itself).
    pub gitdir: Option<PathBuf>,
    /// The git folder its refs live in (a linked worktree shares its main repo's; FETCH_HEAD is
    /// each worktree's own, in `gitdir`).
    pub common: Option<PathBuf>,
    /// The working folder of another repo this one sits inside (not as a submodule).
    pub nested_in: Option<PathBuf>,
    /// FILE_ID_INFO of `path` (None: unknown).
    pub id: Option<(u64, u128)>,
}

impl Found {
    /// The folder's name, as shown.
    pub fn name(&self) -> String {
        crate::text::clean(&self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| self.path.to_string_lossy().into_owned()))
    }

    /// Its own git folder is the common one (a main repo, a bare one or a submodule; not a
    /// linked worktree): a fetch run here writes the FETCH_HEAD every worktree of it reads.
    pub fn owns_common(&self) -> bool {
        match (&self.gitdir, &self.common) {
            (Some(g), Some(c)) => g.as_os_str().eq_ignore_ascii_case(c.as_os_str()),
            _ => false,
        }
    }
}

/// What a walk saw.
#[derive(Clone, Debug, Default)]
pub struct Walked {
    pub found: Vec<Found>,
    pub folders: u64,
    /// Name-surrogate reparse points not followed.
    pub links: u64,
    /// Online-only cloud folders not opened.
    pub online: u64,
    /// Folders not looked in because their name is not one plain name (`odd_name`: a trailing dot
    /// or space, ...), by both walks.
    pub odd_names: u64,
    /// Folders that could not be read (below the roots).
    pub unreadable: u64,
    /// The first of them, in words.
    pub first_unreadable: Option<String>,
    /// Roots that could not be read at all: (root index, words).
    pub root_errors: Vec<(usize, String)>,
    /// The 200 000 folder cap was reached.
    pub capped: bool,
    pub cancelled: bool,
}

impl Walked {
    /// Partial: what it left out, in words ("12 folders could not be read"), or None.
    pub fn partial(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.capped {
            parts.push(format!("stopped at {} folders", crate::text::thousands(MAX_FOLDERS)));
        }
        if self.unreadable > 0 {
            parts.push(format!("{} could not be read", crate::text::count(self.unreadable as usize, "folder", "folders")));
        }
        if !self.root_errors.is_empty() {
            parts.push(format!("{} could not be read", crate::text::count(self.root_errors.len(), "root", "roots")));
        }
        if self.online > 0 {
            parts.push(format!("{} not opened", crate::text::count(self.online as usize, "online-only folder", "online-only folders")));
        }
        if self.cancelled {
            parts.push("stopped".into());
        }
        (!parts.is_empty()).then(|| format!("partial: {}", parts.join(", ")))
    }
}

/// Progress, at most every 100 ms.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub root: String,
    pub folders: u64,
    pub repos: usize,
}

struct Job {
    path: PathBuf,
    rel: PathBuf,
    depth: usize,
    /// The repo whose working tree this folder is in.
    inside: Option<PathBuf>,
}

/// How far a path a repo's own files name may be followed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reach {
    /// The window's: a path that may be on another machine is asked through the bounded probe
    /// (UNC_WAIT, one question per server at a time); the person picked the roots.
    #[default]
    Ask,
    /// The command line's (an agent may pick the roots, and a repo is anyone's): only this
    /// machine. A path that may be elsewhere (`place` is not `Here`) is never opened or asked,
    /// a `.git` that is a link is never followed, and config files are opened without following
    /// a link (`gitconfig::read_capped_in`); the repo is `Kind::NotOpened` with the reason.
    Here,
}

/// Walk `roots` in order. `cancel` stops it between folders.
pub fn walk(roots: &[PathBuf], cancel: &AtomicBool, progress: &dyn Fn(&Progress)) -> Walked {
    walk_with(roots, MAX_DEPTH, false, Reach::Ask, cancel, progress)
}

/// `walk` with a reach and a depth of its own (the command line: `Reach::Here`; depth 0 looks at
/// the roots themselves only, so a path is never handed to git unless it is a repo's own folder).
pub fn walk_in(roots: &[PathBuf], reach: Reach, max_depth: usize, cancel: &AtomicBool, progress: &dyn Fn(&Progress)) -> Walked {
    walk_with(roots, max_depth.min(MAX_DEPTH), false, reach, cancel, progress)
}

/// Whether `root` holds a repo within `depth` levels (the first start's look at the usual
/// folders): the walk stops at the first one.
pub fn holds_a_repo(root: &Path, depth: usize) -> bool {
    holds_a_repo_in(root, depth, Reach::Ask, &AtomicBool::new(false))
}

/// `holds_a_repo` with a reach, stopped by `cancel` (the command line's `roots --suggest`).
pub fn holds_a_repo_in(root: &Path, depth: usize, reach: Reach, cancel: &AtomicBool) -> bool {
    !walk_with(&[root.to_path_buf()], depth, true, reach, cancel, &|_| {}).found.is_empty()
}

fn walk_with(roots: &[PathBuf], max_depth: usize, first_only: bool, reach: Reach, cancel: &AtomicBool, progress: &dyn Fn(&Progress)) -> Walked {
    let mut w = Walked::default();
    let mut seen_ids: std::collections::HashSet<(u64, u128)> = Default::default();
    let mut seen_paths: std::collections::HashSet<String> = Default::default();
    let mut last = Instant::now();
    for (ri, root) in roots.iter().enumerate() {
        if w.capped || cancel.load(Ordering::Relaxed) {
            break;
        }
        let root = normalize_root(root);
        let shown_root = crate::text::shown_path(&root);
        // The window's root with such a name on its way: listed as itself, but git would work in
        // another folder. Not walked, and counted with the folders passed over
        // for the same reason (it was read fine, so it is no root that "could not be
        // read"). The command line's hold refuses each repo there as `odd_name`.
        if reach == Reach::Ask && root.components().any(|c| matches!(c, std::path::Component::Normal(n) if odd_name(&units(Path::new(n))))) {
            w.odd_names += 1;
            continue;
        }
        let mode = Mode::new(0);
        let mut stack = vec![Job { path: root.clone(), rel: PathBuf::new(), depth: 0, inside: None }];
        while let Some(job) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                w.cancelled = true;
                break;
            }
            if w.folders >= MAX_FOLDERS {
                w.capped = true;
                break;
            }
            let l = list(&long(&units(&job.path)), &mode);
            w.folders += 1;
            if let Some(e) = l.error
                && l.items.is_empty()
            {
                if job.depth == 0 {
                    w.root_errors.push((ri, format!("{}: {}", shown_root, error_text(e))));
                } else if !matches!(e, 2 | 3) {
                    // Not found: it went between the listing of its folder and now (gone, not
                    // unreadable).
                    w.unreadable += 1;
                    w.first_unreadable.get_or_insert_with(|| format!("{}: {}", crate::text::shown_path(&job.path), error_text(e)));
                }
                continue;
            } else if l.error.is_some_and(|e| e != 18) {
                w.unreadable += 1;
                w.first_unreadable.get_or_insert_with(|| format!("{}: {} (listed in part)", crate::text::shown_path(&job.path), error_text(l.error.unwrap_or(0))));
            }
            let found = examine_in(&job.path, &l.items, reach);
            let mut descend = true;
            let mut inside = job.inside.clone();
            if let Some((kind, gitdir, common)) = found {
                // A bare repo has no working tree to walk; every other kind is a folder of files.
                descend = !kind.bare();
                let id = identity(&job.path);
                let key = job.path.to_string_lossy().to_lowercase();
                let dup = id.is_some_and(|i| seen_ids.contains(&i)) || seen_paths.contains(&key);
                if dup {
                    // The same repo through another root (or a link at a root): listed once, and
                    // its tree was walked there already.
                    continue;
                }
                if let Some(i) = id {
                    seen_ids.insert(i);
                }
                seen_paths.insert(key);
                // Worktrees and submodules carry their own tag; any other repo inside another
                // repo's working tree is "nested in" it.
                let nested_in = if matches!(kind, Kind::Worktree { .. } | Kind::Submodule { .. }) { None } else { job.inside.clone() };
                if kind.readable() && !kind.bare() {
                    inside = Some(job.path.clone());
                }
                w.found.push(Found { root: ri, path: job.path.clone(), rel: job.rel.clone(), kind, gitdir, common, nested_in, id });
                if first_only {
                    return w;
                }
            } else if is_git_folder(&l.items) {
                // A git folder that is no bare repo (a separate git folder's target, a copy of
                // `.git\modules`): not a repo of its own, and nothing to walk.
                descend = false;
            }
            if descend && job.depth < max_depth {
                let cargo = l.items.iter().any(|i| !i.dir() && i.is("Cargo.toml"));
                let mut subs: Vec<&Item> = l.items.iter().filter(|i| i.dir()).collect();
                // Popped from the end: push in reverse order, so the walk goes A to Z.
                subs.sort_by(|a, b| crate::model::ordinal_cmp(&b.name, &a.name));
                for it in subs {
                    match sub_step(it, cargo) {
                        Sub::Skip => continue,
                        Sub::Link => {
                            w.links += 1;
                            continue;
                        }
                        Sub::Online => {
                            w.online += 1;
                            continue;
                        }
                        // A folder git would reach by another name (a trailing dot or space
                        // dropped: `j.` is listed here, git works in `j` beside it, whose config
                        // nobody checked) is not looked in, and counted. Both reaches (the window's
                        // too: git cannot read a repo in such a folder anyway).
                        Sub::Walk if odd_name(&it.name) => {
                            w.odd_names += 1;
                            continue;
                        }
                        Sub::Walk => {}
                    }
                    let name = crate::host::path_from_wide(&it.name);
                    stack.push(Job { path: job.path.join(&name), rel: job.rel.join(&name), depth: job.depth + 1, inside: inside.clone() });
                }
            }
            if last.elapsed() >= Duration::from_millis(100) {
                last = Instant::now();
                progress(&Progress { root: shown_root.clone(), folders: w.folders, repos: w.found.len() });
            }
        }
        if w.cancelled {
            break;
        }
    }
    // The command line's walk asked nothing off this machine, so nothing waits to be asked again.
    if !w.cancelled && reach == Reach::Ask {
        reprobe(&mut w.found);
    }
    w
}

/// HEAD, objects and refs side by side: a git folder.
fn is_git_folder(items: &[Item]) -> bool {
    items.iter().any(|i| !i.dir() && i.is("HEAD")) && items.iter().any(|i| i.dir() && i.is("objects")) && items.iter().any(|i| i.dir() && i.is("refs"))
}

/// What a folder is, from its listing: a repo (by its `.git`), a bare repo, or nothing. Reads a
/// `.git` file (at most 4 KiB), `.git\HEAD`'s presence, a linked worktree's `commondir` and a
/// bare candidate's `config`.
pub fn examine(folder: &Path, items: &[Item]) -> Option<(Kind, Option<PathBuf>, Option<PathBuf>)> {
    examine_in(folder, items, Reach::Ask)
}

/// `examine` with a reach: `Here` follows a `.git` that is a link only when it is a junction onto a
/// folder of this PC (as the window does; the read then holds the folder it leads
/// to), and never opens a path its `.git` file names off this machine.
pub fn examine_in(folder: &Path, items: &[Item], reach: Reach) -> Option<(Kind, Option<PathBuf>, Option<PathBuf>)> {
    if let Some(dot) = items.iter().find(|i| i.is(".git")) {
        let gitdir = folder.join(".git");
        if reach == Reach::Here && dot.link() && !(dot.dir() && dot.tag == TAG_JUNCTION && here_through_junctions(&gitdir)) {
            return Some((Kind::NotOpened(crate::discover::Off::Link), None, None));
        }
        if dot.dir() {
            // Its common folder as git takes it (a `commondir` in a plain `.git` folder too).
            let common = match common_of(&gitdir, reach) {
                Ok(c) => c.unwrap_or_else(|| gitdir.clone()),
                Err(row) => return Some(row),
            };
            return Some(match attributes(&gitdir.join("HEAD")) {
                Ok(None) => (Kind::BrokenDir, Some(gitdir.clone()), Some(common)),
                Ok(Some(a)) if a & ATTR_DIRECTORY != 0 => (Kind::BrokenDir, Some(gitdir.clone()), Some(common)),
                // Present, or unknown (refused): git will say what it is.
                _ => (Kind::Repo, Some(gitdir.clone()), Some(common)),
            });
        }
        return Some(git_file_in(folder, &gitdir, reach));
    }
    let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if (discover::bare_name(&name) && items.iter().any(|i| !i.dir() && i.is("HEAD"))) || is_git_folder(items) {
        // Its common folder as git takes it: a `commondir` here sends git's config there.
        let common = match common_of(folder, reach) {
            Ok(c) => c.unwrap_or_else(|| folder.to_path_buf()),
            Err(row) if items.iter().any(|i| !i.dir() && i.is("commondir")) => return Some(row),
            Err(_) => return None,
        };
        let config = crate::gitconfig::load_in(&[common.join("config")], None, reach);
        // A git folder whose config (or an include) leads elsewhere: a row that says so, never
        // a folder that silently is not there (the command line's reach only).
        if let Some(off) = config.off {
            return Some((Kind::NotOpened(off), None, None));
        }
        if config.problem.is_none() && config.boolean("core", "bare") == Some(true) {
            return Some((Kind::Bare, Some(folder.to_path_buf()), Some(common)));
        }
    }
    None
}

/// How long the walk waits for a `.git` file's gitdir on another machine (and once more at the
/// end of the walk, for the servers still not answered).
pub const UNC_WAIT: Duration = Duration::from_secs(5);

/// What asks a gitdir on another machine: `attributes`, and UNC_WAIT.
type Probe = fn(&Path) -> Result<Option<u32>, u32>;

fn unc_probe() -> (Probe, Duration) {
    (attributes, UNC_WAIT)
}

/// The servers an earlier probe is still waiting on, each with when that probe's wait is over: not
/// asked again until it ends.
static WAITING: std::sync::Mutex<Vec<(String, Instant)>> = std::sync::Mutex::new(Vec::new());

/// Where a path the repo's own files name (a gitdir, an include, a common folder) leads, told
/// before anything opens it, from what the path resolves to rather than how it is spelled.
/// Reads no file: the full path by name (GetFullPathNameW), the drive's
/// DOS device (QueryDosDeviceW) and type (GetDriveTypeW), and the attributes of each part on the
/// way, from the drive down, never through a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// This machine: a local drive, no link on the way.
    Here,
    /// Maybe another machine's (a share, a mapped, substituted or unknown drive, a link on the
    /// way): asked through the bounded probe first. The key is what one question at a time is
    /// kept per (a server, a drive, a link).
    Ask(String),
    /// A device path (`\\.\...`, `\\?\GLOBALROOT\...`, a volume name, a device name such as
    /// `NUL`): never opened.
    Device,
}

pub fn place(p: &Path) -> Place {
    place_in(p, 0)
}

fn place_in(p: &Path, depth: usize) -> Place {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    // `\??\` (or `/??/`) is the NT namespace: CreateFileW and File::open hand it on as it is
    // (`\??\UNC\host\...` goes to the redirector), while GetFullPathNameW reads it as a folder on
    // the current drive. So it is a device path, whatever follows.
    let head: Vec<u16> = p.as_os_str().encode_wide().take(4).collect();
    let slash = |c: u16| c == u16::from(b'\\') || c == u16::from(b'/');
    if head.len() == 4 && slash(head[0]) && head[1] == u16::from(b'?') && head[2] == u16::from(b'?') && slash(head[3]) {
        return Place::Device;
    }
    // By name only (`C:\x\nul` comes back as `\\.\nul`, a device); a verbatim path stays as it is.
    let full = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let Some(Component::Prefix(px)) = full.components().next() else { return Place::Ask("?".into()) };
    let letter = match px.kind() {
        Prefix::UNC(server, _) | Prefix::VerbatimUNC(server, _) => return Place::Ask(server.to_string_lossy().to_ascii_lowercase()),
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d.to_ascii_uppercase(),
        // `\\.\UNC\`, `\\?\GLOBALROOT\Device\Mup\`, `\\.\pipe\`, `\\?\Volume{...}\`, `\\.\C:\`
        Prefix::DeviceNS(_) | Prefix::Verbatim(_) => return Place::Device,
    };
    match drive_place(letter, depth) {
        Place::Here => {}
        other => return other,
    }
    match link_on_the_way(&full) {
        Some(link) => Place::Ask(format!("link {}", link.to_string_lossy().to_lowercase())),
        None => Place::Here,
    }
}

/// What a drive letter's DOS device names (QueryDosDeviceW's first string).
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// `subst`: the folder it stands for (`\??\C:\x`; `\??\UNC\s\x` as `\\s\x`).
    Subst(PathBuf),
    /// A volume of this machine (its drive type then says which kind).
    Volume,
    /// A network redirector (a mapped drive), or a device not known to be local: asked first.
    Other,
}

fn dos_target(t: &str) -> Target {
    if let Some(rest) = t.strip_prefix(r"\??\") {
        // `subst` makes only `X:\...` or `UNC\...`; anything else after `\??\` (a DefineDosDevice
        // target such as `GLOBALROOT\...` or a volume name) is not known to be local.
        if rest.get(..4).is_some_and(|u| u.eq_ignore_ascii_case(r"UNC\")) {
            return Target::Subst(PathBuf::from(format!(r"\\{}", &rest[4..])));
        }
        let b = rest.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
            return Target::Subst(PathBuf::from(rest));
        }
        return Target::Other;
    }
    let l = t.to_ascii_lowercase();
    if [r"\device\harddiskvolume", r"\device\cdrom", r"\device\floppy"].iter().any(|v| l.starts_with(v)) { Target::Volume } else { Target::Other }
}

/// A drive letter's DOS device (QueryDosDeviceW's first string). None: no such drive, or it
/// cannot be told.
fn query_dos_device(letter: u8) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
    let name = crate::host::wide(&format!("{}:", letter as char));
    let mut buf = vec![0u16; 4096];
    // SAFETY: a NUL-terminated device name, a buffer and its length.
    let n = (unsafe { QueryDosDeviceW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize).min(buf.len());
    if n == 0 {
        return None;
    }
    let end = buf[..n].iter().position(|&c| c == 0).unwrap_or(n);
    Some(String::from_utf16_lossy(&buf[..end]))
}

fn dos_device(letter: u8) -> Option<String> {
    query_dos_device(letter)
}

fn drive_place(letter: u8, depth: usize) -> Place {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let ask = || Place::Ask(format!("{}:", letter.to_ascii_lowercase() as char));
    // No such drive (asking it answers at once), or it cannot be told.
    let Some(device) = dos_device(letter) else { return ask() };
    match dos_target(&device) {
        Target::Subst(p) if depth < 4 => place_in(&p, depth + 1),
        Target::Volume => {
            let root = crate::host::wide(&format!("{}:\\", letter as char));
            // SAFETY: a NUL-terminated root path. 2 removable, 3 fixed, 5 CD, 6 RAM disk.
            match unsafe { GetDriveTypeW(root.as_ptr()) } {
                2 | 3 | 5 | 6 => Place::Here,
                _ => ask(),
            }
        }
        _ => ask(),
    }
}

/// The first part of `full` (an absolute path on a local drive) that is a reparse point (a
/// junction, symbolic link or mount point: it may lead to another machine), each part read
/// without following it, from the drive down. A part that cannot be read is in doubt too; one
/// that is not there ends the walk (nothing past it can be opened).
fn link_on_the_way(full: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let mut at = PathBuf::new();
    for c in full.components() {
        at.push(c.as_os_str());
        if matches!(c, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        match attributes(&at) {
            Ok(None) => return None,
            Ok(Some(a)) if a & ATTR_REPARSE == 0 => {}
            _ => return Some(at),
        }
    }
    None
}

/// The reparse tag of a junction (a mount point): it names a folder on a volume of this machine,
/// never a share (a symbolic link may name one).
pub const TAG_JUNCTION: u32 = 0xA000_0003;

/// The reparse tag of the reparse point at `p`, read from the point itself (never followed).
fn reparse_tag(p: &Path) -> Option<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandleEx, OPEN_EXISTING};
    let w = with_nul(&long(&units(p)));
    // SAFETY: a NUL-terminated path; attributes only, the point itself; closed below.
    let h = unsafe { CreateFileW(w.as_ptr(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, std::ptr::null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: zeroed is valid for the struct; the open handle and its size (9: FileAttributeTagInfo).
    let mut t: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandleEx(h, 9, (&mut t as *mut FILE_ATTRIBUTE_TAG_INFO).cast(), size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32) } != 0;
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(h) };
    ok.then_some(t.ReparseTag)
}

/// The window's rule for a local path remote (as before the command line): on this
/// machine, a junction on the way allowed (`place` is `Here`, or its only doubt is links on the way
/// and every one of them is a junction). A symbolic link, a share, a mapped or unknown drive or a
/// device path is not.
pub fn here_through_junctions(p: &Path) -> bool {
    use std::path::Component;
    match place(p) {
        Place::Here => return true,
        Place::Ask(k) if k.starts_with("link ") => {}
        _ => return false,
    }
    let full = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut at = PathBuf::new();
    for c in full.components() {
        at.push(c.as_os_str());
        if matches!(c, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        match attributes(&at) {
            Ok(None) => return true,
            Ok(Some(a)) if a & ATTR_REPARSE == 0 => {}
            // A junction, or a reparse point that names no other place (a cloud file's folder).
            Ok(Some(_)) if reparse_tag(&at).is_some_and(|t| t == TAG_JUNCTION || !name_surrogate(t)) => {}
            _ => return false,
        }
    }
    true
}

/// Why a path the repo names is not opened now.
#[derive(Debug, PartialEq, Eq)]
pub enum NotNow {
    /// A device path: never.
    Device(String),
    /// Maybe another machine's, and it did not answer in time: Refresh asks again.
    Slow(String),
    /// Not on this machine, under `Reach::Here`: never asked.
    Off(crate::discover::Off),
}

impl std::fmt::Display for NotNow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotNow::Device(w) | NotNow::Slow(w) => f.write_str(w),
            NotNow::Off(o) => f.write_str(o.words()),
        }
    }
}

fn device_words(path: &Path) -> String {
    format!("{} is a device path, which VibeRepos does not open", crate::text::shown_path(path))
}

fn slow_words(path: &Path) -> String {
    format!("{} is on a server that did not answer in {} s; Refresh asks it again", crate::text::shown_path(path), UNC_WAIT.as_secs())
}

/// `probe(path)` on a thread of its own, waited for at most `wait`, the wait for an earlier probe
/// of the same server included (repos on one drive are read at the same time). None: no answer in
/// time, or that earlier probe is past its own wait (its thread ends with the network's own
/// timeout; at most one per server).
fn bounded(server: &str, path: &Path, wait: Duration, probe: Probe) -> Option<Result<Option<u32>, u32>> {
    let waiting = || WAITING.lock().unwrap_or_else(|e| e.into_inner());
    let until = Instant::now() + wait;
    loop {
        let mut w = waiting();
        let Some(over) = w.iter().find(|(s, _)| s == server).map(|x| x.1) else {
            w.push((server.to_string(), until));
            break;
        };
        drop(w);
        if Instant::now() >= over.min(until) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let (s, p) = (server.to_string(), path.to_path_buf());
    let started = std::thread::Builder::new().name("unc-probe".into()).spawn(move || {
        let r = probe(&p);
        WAITING.lock().unwrap_or_else(|e| e.into_inner()).retain(|x| x.0 != s);
        let _ = tx.send(r);
    });
    if started.is_err() {
        waiting().retain(|x| x.0 != server);
        return None;
    }
    rx.recv_timeout(until.saturating_duration_since(Instant::now())).ok()
}

/// A path the repo's own files name (an include, a linked worktree's common folder) is asked
/// the way a gitdir is before anything opens it: on this machine (by
/// `place`) not at all; maybe another machine's UNC_WAIT, one question per key at a time; a
/// device path is never opened.
pub fn unc_answers(path: &Path) -> Result<(), NotNow> {
    answers(path, Reach::Ask)
}

/// `unc_answers` with a reach. `Here`: only a path on this machine passes (`Place::Here`, or links
/// on the way that are all junctions onto this PC: `here_through_junctions`, as the window takes a
/// local remote); any other is refused at once, nothing asked (`NotNow::Off`).
pub fn answers(path: &Path, reach: Reach) -> Result<(), NotNow> {
    match place(path) {
        Place::Here => Ok(()),
        Place::Device if reach == Reach::Here => Err(NotNow::Off(crate::discover::Off::Device)),
        Place::Device => Err(NotNow::Device(device_words(path))),
        Place::Ask(_) if reach == Reach::Here && here_through_junctions(path) => Ok(()),
        Place::Ask(_) if reach == Reach::Here => Err(NotNow::Off(crate::discover::Off::OffMachine)),
        Place::Ask(key) => {
            let (probe, wait) = unc_probe();
            match bounded(&key, path, wait, probe) {
                Some(_) => Ok(()),
                None => Err(NotNow::Slow(slow_words(path))),
            }
        }
    }
}

/// A `.git` file: where it points, and what that makes the folder.
fn git_file(folder: &Path, file: &Path) -> (Kind, Option<PathBuf>, Option<PathBuf>) {
    git_file_in(folder, file, Reach::Ask)
}

/// `git_file` with a reach: `Here` opens the `.git` file without following a link and never asks
/// a gitdir or common folder that may be on another machine.
fn git_file_in(folder: &Path, file: &Path, reach: Reach) -> (Kind, Option<PathBuf>, Option<PathBuf>) {
    let bytes = match crate::gitconfig::read_capped_in(file, discover::GIT_FILE_MAX, reach) {
        Ok(Some(b)) => b,
        Ok(None) => return (Kind::BrokenFile("it went while it was read".into()), None, None),
        Err(crate::gitconfig::Unread::Off(off, _)) => return (Kind::NotOpened(off), None, None),
        Err(crate::gitconfig::Unread::Failed(e)) => return (Kind::BrokenFile(e), None, None),
    };
    let gitdir = match discover::parse_git_file(&bytes, folder) {
        Ok(g) => g,
        Err(e) => return (Kind::BrokenFile(e), None, None),
    };
    if reach == Reach::Here {
        match place(&gitdir) {
            Place::Here => {}
            Place::Device => return (Kind::NotOpened(crate::discover::Off::Device), None, None),
            // Past junctions onto this PC: followed, as the window does; the
            // command line's read holds the place they lead to (`read::hold_found`).
            Place::Ask(_) if here_through_junctions(&gitdir) => {}
            Place::Ask(_) => return (Kind::NotOpened(crate::discover::Off::OffMachine), None, None),
        }
    }
    // A gitdir on another machine: a host that does not answer would hold the walk for the
    // network's own timeout (about 21 s), so it gets UNC_WAIT. No answer yet is not "broken": a
    // NAS waking its disks is slow, not gone (`reprobe` asks again at the end of the walk).
    // Told by where the path leads (`place`), so a mapped drive or a link on the way is asked
    // too, and a device path (`\\.\UNC\...`) is never opened. The command line's reach
    // got here only for a place on this PC (above): asked directly.
    let attrs = match place(&gitdir) {
        Place::Here => attributes(&gitdir),
        _ if reach == Reach::Here => attributes(&gitdir),
        Place::Device => return (Kind::BrokenFile(format!("it points to {}", device_words(&gitdir))), None, None),
        Place::Ask(key) => {
            let (probe, wait) = unc_probe();
            match bounded(&key, &gitdir, wait, probe) {
                Some(r) => r,
                None => return (Kind::Unchecked(format!("it points to {}, whose server did not answer in {} s; Refresh asks it again", crate::text::shown_path(&gitdir), UNC_WAIT.as_secs())), Some(gitdir), None),
            }
        }
    };
    match attrs {
        Ok(Some(a)) if a & ATTR_DIRECTORY != 0 => {}
        Ok(_) => return (Kind::BrokenFile(format!("it points to {}, which is not there", crate::text::shown_path(&gitdir))), Some(gitdir), None),
        Err(e) => return (Kind::BrokenFile(format!("{}: {}", crate::text::shown_path(&gitdir), error_text(e))), Some(gitdir), None),
    }
    match common_of(&gitdir, reach) {
        Err(row) => return row,
        Ok(Some(common)) => {
            let main = discover::owner_of(&common);
            return (Kind::Worktree { main }, Some(gitdir), Some(common));
        }
        Ok(None) => {}
    }
    if let Some(parent) = discover::submodule_parent(&gitdir) {
        return (Kind::Submodule { parent }, Some(gitdir.clone()), Some(gitdir));
    }
    (Kind::Separate, Some(gitdir.clone()), Some(gitdir))
}

/// The common git folder git uses for the git folder `gitdir`: its `commondir` file read as git
/// reads it, in EVERY git folder (a `.git` folder, a bare repo, a worktree's or a separate git
/// folder: git loaded `<commondir>\config` while the window judged the
/// `.git` folder's own). Ok(None): no `commondir` (git keeps the git folder itself). Err: the row
/// to show instead (not there, refused, read otherwise than VibeRepos can be sure of, not asked).
fn common_of(gitdir: &Path, reach: Reach) -> Result<Option<PathBuf>, (Kind, Option<PathBuf>, Option<PathBuf>)> {
    let commondir = crate::gitconfig::read_capped_in(&gitdir.join("commondir"), 4096, reach);
    let bytes = match commondir {
        Ok(Some(b)) => b,
        Ok(None) => return Ok(None),
        Err(crate::gitconfig::Unread::Off(off, _)) => return Err((Kind::NotOpened(off), None, None)),
        // As before: one this account cannot read now (refused, a share's hiccup) git, run as the
        // same account, cannot read either (it stops: "failed to read"); a slow server's row is
        // asked again at the end of the walk.
        Err(crate::gitconfig::Unread::Failed(_)) => return Ok(None),
    };
    let common = match discover::parse_commondir(&bytes, gitdir) {
        Ok(Some(c)) => c,
        Ok(None) => return Ok(None),
        Err(e) => return Err((Kind::BrokenFile(e), Some(gitdir.to_path_buf()), None)),
    };
    match answers(&common, reach) {
        Ok(()) => Ok(Some(common)),
        Err(e @ NotNow::Slow(_)) => Err((Kind::Unchecked(format!("its common git folder {e}")), Some(gitdir.to_path_buf()), None)),
        Err(e @ NotNow::Device(_)) => Err((Kind::BrokenFile(format!("its common git folder {e}")), Some(gitdir.to_path_buf()), None)),
        Err(NotNow::Off(off)) => Err((Kind::NotOpened(off), None, None)),
    }
}

/// The `.git` files left unchecked because their server was slow, asked once more now that the
/// local work is done: each such server's first probe gets one more wait to end, then each
/// folder is examined again. One still not answered stays unchecked.
fn reprobe(found: &mut [Found]) {
    let pending: Vec<usize> = (0..found.len()).filter(|&i| matches!(found[i].kind, Kind::Unchecked(_))).collect();
    if pending.is_empty() {
        return;
    }
    let servers: Vec<String> = pending
        .iter()
        .filter_map(|&i| match found[i].gitdir.as_deref().map(place) {
            Some(Place::Ask(key)) => Some(key),
            _ => None,
        })
        .collect();
    let (_, wait) = unc_probe();
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline && WAITING.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|s| servers.contains(&s.0)) {
        std::thread::sleep(Duration::from_millis(50));
    }
    for i in pending {
        let f = &mut found[i];
        let (kind, gitdir, common) = git_file(&f.path, &f.path.join(".git"));
        (f.kind, f.gitdir, f.common) = (kind, gitdir, common);
    }
}
