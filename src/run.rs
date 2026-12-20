//! Every git process: started by its full path with `CREATE_NO_WINDOW`, stdin
//! the NUL device, in a job object of its own with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (git's own
//! children go with it), stdout and stderr read up to their caps (16 MiB, 64 KiB), killed after
//! its time. The child inherits exactly its three handles (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`):
//! with four readers starting git at once, no git keeps another's pipe open.
//!
//! The environment is the user's own minus everything that would point git somewhere else, plus
//! the switches that keep it read-only, quiet and in English (`git_env`), and the arguments put
//! the repo's own hooks and fsmonitor out of reach (`git_args`).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::HANDLE;

pub const OUT_CAP: usize = 16 * 1024 * 1024;
pub const ERR_CAP: usize = 64 * 1024;
pub const READ_TIMEOUT: Duration = Duration::from_secs(20);
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// How a process ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    Exited(u32),
    /// Killed after its time.
    TimedOut,
    /// Killed when stdout passed its cap.
    TooBig,
    /// It could not be started: why.
    NotStarted(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub ended: Ended,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.ended == Ended::Exited(0)
    }
}

/// What to start.
pub struct Spec<'a> {
    pub exe: &'a Path,
    pub args: &'a [OsString],
    pub env: &'a [(OsString, OsString)],
    /// The process's own current folder (git works in `-C <repo>`; this is a neutral place).
    pub cwd: &'a Path,
    pub timeout: Duration,
    pub out_cap: usize,
    pub err_cap: usize,
}

// ---------- the environment and the arguments (pure) ----------

/// Variables that would make git read or write another repo, index, object store or config
/// than the one asked for, or trace to a file.
const SCRUB: [&str; 12] = [
    "GIT_DIR",
    // `git config --list` would read only this file (VibeRepos lists the filters with it).
    "GIT_CONFIG",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];
const SCRUB_PREFIX: [&str; 3] = ["GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_", "GIT_TRACE"];

/// The environment git runs in: `base` (the user's own) without the redirecting variables
/// (names compared as Windows does, ignoring case), with `GIT_OPTIONAL_LOCKS=0` (status leaves
/// the index alone), no prompts (`GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`), English
/// messages (`LC_ALL=C`), `GIT_LFS_SKIP_SMUDGE=1` (git-lfs, should it ever run, downloads
/// nothing), and `GIT_CEILING_DIRECTORIES` at the repo's parent (`ceiling`), so git never looks
/// above the folder it is asked about. A fetch also turns every askpass program off (empty
/// `GIT_ASKPASS` and `SSH_ASKPASS`, `SSH_ASKPASS_REQUIRE=never`): no sign-in window opens.
pub fn git_env(base: impl IntoIterator<Item = (OsString, OsString)>, ceiling: Option<&Path>, fetch: bool) -> Vec<(OsString, OsString)> {
    // `NoDefaultCurrentDirectoryInExePath`: git runs in the repo (`-C`), and a program it or its
    // children start by a bare name is never looked for in that folder.
    let mut set: Vec<(&str, OsString)> = vec![
        ("GIT_OPTIONAL_LOCKS", "0".into()),
        ("GIT_TERMINAL_PROMPT", "0".into()),
        ("GCM_INTERACTIVE", "never".into()),
        ("LC_ALL", "C".into()),
        ("GIT_LFS_SKIP_SMUDGE", "1".into()),
        ("NoDefaultCurrentDirectoryInExePath", "1".into()),
    ];
    if let Some(c) = ceiling {
        set.push(("GIT_CEILING_DIRECTORIES", c.as_os_str().to_os_string()));
    }
    if fetch {
        set.extend([("GIT_ASKPASS", OsString::new()), ("SSH_ASKPASS", OsString::new()), ("SSH_ASKPASS_REQUIRE", "never".into())]);
    }
    let upper = |k: &OsStr| k.to_string_lossy().to_ascii_uppercase();
    let mut out: Vec<(OsString, OsString)> = base
        .into_iter()
        .filter(|(k, _)| {
            let u = upper(k);
            !SCRUB.contains(&u.as_str()) && !SCRUB_PREFIX.iter().any(|p| u.starts_with(p)) && !set.iter().any(|(s, _)| s.eq_ignore_ascii_case(&u))
        })
        .collect();
    out.extend(set.into_iter().map(|(k, v)| (OsString::from(k), v)));
    out
}

/// Why git is not started for a repo whose own git folder git does not take (`own_git_folder`)
/// while a folder above it that no ceiling can cover holds a repo of its own (`ceiling`).
pub const REPO_ABOVE: &str = "not started: git does not take this folder's own .git, and a ; in the path above it means git cannot be kept from reading a repo higher up instead";

fn has_semicolon(p: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().any(|c| c == b';' as u16)
}

/// The ceiling for a git call in `repo`, and the folders above the repo that the ceiling cannot
/// keep git out of. Git for Windows splits `GIT_CEILING_DIRECTORIES` at every `;` and has no way
/// to quote one, so a parent path holding `;` would be no ceiling at all: git, asked about a
/// folder whose `.git` it does not take, would walk up and run in whatever repo it finds above,
/// under a config nobody judged. The ceiling is therefore the nearest folder above the repo whose
/// path has no `;` (the parent itself for nearly every repo), and the folders passed on the way
/// there are handed back for `repo_above` to look at. A repo at a drive's root is its own ceiling.
pub fn ceiling(repo: &Path) -> (Option<&Path>, Vec<&Path>) {
    let mut open = Vec::new();
    for a in repo.ancestors().skip(1) {
        if !has_semicolon(a) {
            return (Some(a), open);
        }
        open.push(a);
    }
    (if open.is_empty() { Some(repo) } else { None }, open)
}

/// Whether one of `ceiling`'s open folders may be a repo to git: it has a `.git` (a folder or a
/// file) or a `HEAD` of its own, which are the two things git looks for in each folder it walks
/// up through. An entry that cannot be asked about counts as there.
pub fn repo_above(open: &[&Path]) -> bool {
    let there = |p: PathBuf| !matches!(std::fs::symlink_metadata(&p), Err(e) if matches!(e.raw_os_error(), Some(2 | 3)));
    open.iter().any(|a| there(a.join(".git")) || there(a.join("HEAD")))
}

/// Whether git takes `repo`'s own git folder, and so never walks up past it whatever is above: a
/// `.git` file naming a git folder (a submodule, a linked worktree, a separate git folder), a
/// `.git` folder that is one, or `repo` itself being one (a bare repo), looked at in git's order.
/// A git folder as git tells one: a HEAD that names a ref or a commit, and `objects` and `refs`
/// in its common folder. Under `Reach::Here` nothing off this PC is opened; anything that cannot
/// be read counts as not taken.
pub fn own_git_folder(repo: &Path, reach: crate::walk::Reach) -> bool {
    use crate::walk::Reach;
    let here = |p: &Path| reach == Reach::Ask || crate::walk::here_through_junctions(p);
    let read = |p: &Path| crate::gitconfig::read_capped_in(p, crate::discover::GIT_FILE_MAX, reach).map_err(|_| ());
    let git_folder = |d: &Path| -> bool {
        let Ok(Some(head)) = read(&d.join("HEAD")) else { return false };
        let named = match head.strip_prefix(b"ref:") {
            Some(rest) => rest.trim_ascii_start().starts_with(b"refs/"),
            None => head.len() >= 40 && head[..40].iter().all(u8::is_ascii_hexdigit),
        };
        let common = match read(&d.join("commondir")) {
            Ok(None) => Some(d.to_path_buf()),
            Ok(Some(b)) => match crate::discover::parse_commondir(&b, d) {
                Ok(c) => Some(c.unwrap_or_else(|| d.to_path_buf())),
                Err(_) => None,
            },
            Err(()) => None,
        };
        named && common.is_some_and(|c| ["objects", "refs"].iter().all(|n| here(&c.join(n)) && c.join(n).is_dir()))
    };
    let dot = repo.join(".git");
    if !here(&dot) {
        return false;
    }
    match std::fs::metadata(&dot) {
        Ok(m) if m.is_file() => match read(&dot) {
            Ok(Some(b)) => crate::discover::parse_git_file(&b, repo).is_ok_and(|g| here(&g) && git_folder(&g)),
            _ => false,
        },
        Ok(m) if m.is_dir() => git_folder(&dot) || git_folder(repo),
        _ => git_folder(repo),
    }
}

/// The home folder as Git for Windows works it out when it starts: `HOME` when set; else
/// `HOMEDRIVE` + `HOMEPATH` when both are set and name a folder that is there and is not
/// System32 (a domain account's home drive; a service's is System32); else `USERPROFILE`. It is
/// where git expands `~/` in a config's include, so VibeRepos must judge the same file git loads:
/// `read::Ctx` takes its home from here and hands git that very value as `HOME`.
pub fn git_home(var: &dyn Fn(&str) -> Option<OsString>, is_dir: &dyn Fn(&Path) -> bool, system32: &Path) -> Option<PathBuf> {
    let set = |n: &str| var(n).filter(|v| !v.is_empty());
    if let Some(h) = set("HOME") {
        return Some(PathBuf::from(h));
    }
    if let (Some(d), Some(p)) = (set("HOMEDRIVE"), set("HOMEPATH")) {
        let mut both = d;
        both.push(p);
        let both = PathBuf::from(both);
        if !both.as_os_str().eq_ignore_ascii_case(system32.as_os_str()) && is_dir(&both) {
            return Some(both);
        }
    }
    set("USERPROFILE").map(PathBuf::from)
}

/// `git_home` for this process, asked once (the home drive may be a server's: one question, as
/// each git asks it for itself when it starts).
pub fn git_home_here() -> Option<PathBuf> {
    static HOME: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| git_home(&|n| std::env::var_os(n), &|p| p.is_dir(), &neutral_cwd())).clone()
}

/// Git LFS's filter switched off on every call, wherever it is configured (Git for Windows puts
/// it in the system config with `required = true`): its clean filter, run by status on a file
/// whose time changed, writes into `.git` (`lfs\objects`, `lfs\tmp`, an `[lfs]` section in
/// `config`).
pub const LFS_OFF: [&str; 8] = ["-c", "filter.lfs.clean=", "-c", "filter.lfs.smudge=", "-c", "filter.lfs.process=", "-c", "filter.lfs.required=false"];

/// `git -C <repo> -c core.unsetenvvars=PERL5LIB -c core.fsmonitor=false -c core.hooksPath=<none>
/// -c core.untrackedCache=false -c status.submoduleSummary=false <LFS_OFF> <overrides> <command>`.
/// `status.submoduleSummary` set in a repo's config would make status start `git submodule
/// summary` inside a submodule. `core.unsetenvvars` (Git for Windows: the variables
/// it removes before it starts a child) pinned to Git for Windows' own default: a
/// repo's config naming `GIT_CONFIG_PARAMETERS` there would strip every `-c` here from git's
/// children (a `fetch --all` of two remotes, a status in a submodule), which then ran the repo's
/// hooks and fsmonitor. The window's calls and the command line's alike; the critical ones also
/// go through the environment (`override_env`).
pub fn git_args(repo: &Path, hooks: &Path, overrides: &[String], command: &[&str]) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec!["-C".into(), repo.as_os_str().to_os_string(), "-c".into(), UNSETENVVARS.into(), "-c".into(), "core.fsmonitor=false".into(), "-c".into()];
    let mut h = OsString::from("core.hooksPath=");
    h.push(hooks.as_os_str());
    a.push(h);
    a.extend(["-c", "core.untrackedCache=false", "-c", "status.submoduleSummary=false"].map(OsString::from));
    a.extend(LFS_OFF.iter().map(OsString::from));
    a.extend(overrides.iter().map(OsString::from));
    a.extend(command.iter().map(OsString::from));
    a
}

/// Git for Windows' own default for `core.unsetenvvars`, pinned on every call (`git_args`).
pub const UNSETENVVARS: &str = "core.unsetenvvars=PERL5LIB";

/// The overrides a child git must never lose, a second time through git's own environment config
/// (`GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`, `GIT_CONFIG_VALUE_<n>`: command scope, as `-c`, read
/// by git and every git it starts): hooks, fsmonitor and `core.unsetenvvars`. `-c` travels in
/// `GIT_CONFIG_PARAMETERS`, these in other variables, so stripping one leaves the other (and the
/// pinned `core.unsetenvvars` lets a repo strip neither). The user's own such variables are
/// scrubbed first (`git_env`).
pub fn override_env(hooks: &Path) -> Vec<(OsString, OsString)> {
    let pairs: [(&str, OsString); 3] = [("core.hooksPath", hooks.as_os_str().to_os_string()), ("core.fsmonitor", "false".into()), ("core.unsetenvvars", "PERL5LIB".into())];
    let mut e: Vec<(OsString, OsString)> = vec![("GIT_CONFIG_COUNT".into(), pairs.len().to_string().into())];
    for (i, (k, v)) in pairs.into_iter().enumerate() {
        e.push((format!("GIT_CONFIG_KEY_{i}").into(), k.into()));
        e.push((format!("GIT_CONFIG_VALUE_{i}").into(), v));
    }
    e
}

/// One argument quoted the way the C runtime (and git for Windows) splits a command line.
pub fn quote_arg(arg: &OsStr, out: &mut Vec<u16>) {
    use std::os::windows::ffi::OsStrExt;
    let units: Vec<u16> = arg.encode_wide().collect();
    let plain = !units.is_empty() && !units.iter().any(|&c| matches!(c, 0x20 | 0x09 | 0x0A | 0x0B | 0x22));
    if plain {
        out.extend_from_slice(&units);
        return;
    }
    out.push(b'"' as u16);
    let mut slashes = 0usize;
    for &c in &units {
        if c == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        if c == b'"' as u16 {
            // Backslashes before a quote are doubled, and the quote escaped.
            out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n(b'\\' as u16, slashes));
        }
        slashes = 0;
        out.push(c);
    }
    // Backslashes before the closing quote are doubled.
    out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    out.push(b'"' as u16);
}

pub fn command_line(exe: &Path, args: &[OsString]) -> Vec<u16> {
    let mut out = Vec::new();
    quote_arg(exe.as_os_str(), &mut out);
    for a in args {
        out.push(b' ' as u16);
        quote_arg(a, &mut out);
    }
    out
}

/// The block CreateProcessW takes: `name=value` pairs sorted by name (as Windows keeps them),
/// each NUL-ended, the block ended by another NUL.
pub fn env_block(env: &[(OsString, OsString)]) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut pairs: Vec<&(OsString, OsString)> = env.iter().collect();
    pairs.sort_by_key(|(k, _)| k.to_string_lossy().to_ascii_uppercase());
    let mut out = Vec::new();
    for (k, v) in pairs {
        out.extend(k.encode_wide());
        out.push(b'=' as u16);
        out.extend(v.encode_wide());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

// ---------- the process ----------

#[derive(Clone, Copy)]
struct Handle(HANDLE);
// SAFETY: a kernel handle is usable from any thread; each is closed once, by its owner.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

/// A handle closed when it goes out of scope.
struct Owned(HANDLE);
// SAFETY: a kernel handle owned by one value at a time, closed once by its Drop.
unsafe impl Send for Owned {}
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            // SAFETY: a handle this struct owns, closed once.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

fn last_error(what: &str) -> String {
    format!("{what}: {}", crate::walk::error_words(&std::io::Error::last_os_error()))
}

/// A job that kills everything in it when its last handle closes, and keeps a crash of git's
/// from opening Windows' error dialog.
fn new_job() -> Result<Owned, String> {
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    // SAFETY: no name, default security; the handle is owned below.
    let job = Owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) });
    if job.0.is_null() {
        return Err(last_error("no job object"));
    }
    // SAFETY: zeroed is valid for the struct; its size passed.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    // SAFETY: the job just made; the struct and its size.
    let ok = unsafe { SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(), size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32) };
    if ok == 0 {
        return Err(last_error("no job limits"));
    }
    Ok(job)
}

/// Read a pipe to its end, keeping at most `cap` bytes; past the cap `over` is set and the job
/// killed (stdout only: stderr past its cap is just cut).
fn drain(pipe: Owned, cap: usize, kill_over: Option<(Handle, Arc<AtomicBool>)>) -> Vec<u8> {
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::JobObjects::TerminateJobObject;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let mut got = 0u32;
        // SAFETY: a buffer of its length; the pipe is open until `pipe` drops.
        let ok = unsafe { ReadFile(pipe.0, buf.as_mut_ptr(), buf.len() as u32, &mut got, std::ptr::null_mut()) } != 0;
        if !ok || got == 0 {
            break;
        }
        let room = cap.saturating_sub(out.len());
        out.extend_from_slice(&buf[..(got as usize).min(room)]);
        if got as usize > room
            && let Some((job, over)) = &kill_over
            && !over.swap(true, Ordering::SeqCst)
        {
            // SAFETY: the job stays open until both readers are done (run waits for them).
            unsafe { TerminateJobObject(job.0, 1) };
        }
    }
    out
}

/// Start, wait, collect. Never panics; a failure to start is `Ended::NotStarted`.
pub fn run(spec: &Spec) -> Output {
    match start(spec) {
        Ok(o) => o,
        Err(e) => Output { ended: Ended::NotStarted(e), stdout: Vec::new(), stderr: Vec::new() },
    }
}

fn start(spec: &Spec) -> Result<Output, String> {
    use windows_sys::Win32::Foundation::{GetLastError, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_TIMEOUT};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, TerminateJobObject};
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    };
    if !spec.exe.is_absolute() {
        return Err("git's path is not absolute".into());
    }
    let job = new_job()?;
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: 1 };
    let pipe = |what: &str| -> Result<(Owned, Owned), String> {
        let (mut r, mut w): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: two out handles and inheritable attributes; owned right after.
        if unsafe { CreatePipe(&mut r, &mut w, &sa, 0) } == 0 {
            return Err(last_error(what));
        }
        let (r, w) = (Owned(r), Owned(w));
        // Our end stays ours: only the child's end is inherited.
        // SAFETY: the read end just made.
        unsafe { SetHandleInformation(r.0, HANDLE_FLAG_INHERIT, 0) };
        Ok((r, w))
    };
    let (out_r, out_w) = pipe("no stdout pipe")?;
    let (err_r, err_w) = pipe("no stderr pipe")?;
    let nul = crate::host::wide("NUL");
    // SAFETY: a NUL-terminated name; inheritable; owned below.
    let stdin = Owned(unsafe { CreateFileW(nul.as_ptr(), FILE_GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa, OPEN_EXISTING, 0, std::ptr::null_mut()) });
    if stdin.0 == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Err(last_error("no NUL device"));
    }
    // The attribute list: exactly these three handles are inherited.
    let handles: [HANDLE; 3] = [stdin.0, out_w.0, err_w.0];
    let mut size = 0usize;
    // SAFETY: the documented size query (fails with ERROR_INSUFFICIENT_BUFFER, sets `size`).
    unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size) };
    let mut list_buf = vec![0u64; size.div_ceil(8).max(1)];
    let list = list_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
    // SAFETY: a buffer of at least `size` bytes, 8-aligned.
    if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) } == 0 {
        return Err(last_error("no attribute list"));
    }
    struct ListGuard(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for ListGuard {
        fn drop(&mut self) {
            // SAFETY: initialised above, deleted once.
            unsafe { DeleteProcThreadAttributeList(self.0) };
        }
    }
    let _list_guard = ListGuard(list);
    // SAFETY: the list initialised above; `handles` outlives CreateProcessW below.
    if unsafe { UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, handles.as_ptr().cast(), size_of_val(&handles), std::ptr::null_mut(), std::ptr::null()) } == 0 {
        return Err(last_error("no handle list"));
    }
    // SAFETY: zeroed is valid for the struct.
    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = stdin.0;
    si.StartupInfo.hStdOutput = out_w.0;
    si.StartupInfo.hStdError = err_w.0;
    si.lpAttributeList = list;
    let app = crate::host::wide_path(spec.exe);
    let mut cmd = command_line(spec.exe, spec.args);
    cmd.push(0);
    let env = env_block(spec.env);
    let cwd = crate::host::wide_path(spec.cwd);
    // SAFETY: zeroed is valid for the struct.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: every buffer is NUL-terminated and alive for the call; the command line is
    // writable as CreateProcessW wants; the handles in the list are open and inheritable.
    let ok = unsafe {
        CreateProcessW(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        )
    };
    if ok == 0 {
        // SAFETY: right after the failing call.
        let code = unsafe { GetLastError() };
        return Err(format!("could not start {}: {}", crate::text::shown_path(spec.exe), crate::walk::error_text(code)));
    }
    let process = Owned(pi.hProcess);
    let thread = Owned(pi.hThread);
    // The child holds its own copies now.
    drop((stdin, out_w, err_w));
    // SAFETY: the job and the suspended process, both open.
    if unsafe { AssignProcessToJobObject(job.0, process.0) } == 0 {
        let e = last_error("could not put git in a job object");
        // SAFETY: the process we just started, never resumed.
        unsafe { TerminateProcess(process.0, 1) };
        return Err(e);
    }
    // SAFETY: the suspended main thread.
    unsafe { ResumeThread(thread.0) };
    drop(thread);
    let over = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel::<(bool, Vec<u8>)>();
    let (jh, ov, cap) = (Handle(job.0), over.clone(), spec.out_cap);
    let t1 = tx.clone();
    std::thread::spawn(move || {
        let r = out_r;
        let _ = t1.send((true, drain(r, cap, Some((jh, ov)))));
    });
    let ecap = spec.err_cap;
    std::thread::spawn(move || {
        let r = err_r;
        let _ = tx.send((false, drain(r, ecap, None)));
    });
    let ms = spec.timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
    // SAFETY: the process handle is open.
    let timed_out = unsafe { WaitForSingleObject(process.0, ms) } == WAIT_TIMEOUT;
    if timed_out {
        // SAFETY: the job is open; this ends git and everything it started.
        unsafe { TerminateJobObject(job.0, 1) };
        // SAFETY: as above.
        unsafe { WaitForSingleObject(process.0, 5000) };
    }
    // The pipes end when every process holding them has ended. One git left behind (a helper
    // still running) is ended after a moment, which ends the pipes too.
    let mut stdout = None;
    let mut stderr = None;
    let mut deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut killed = timed_out;
    while stdout.is_none() || stderr.is_none() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok((true, b)) => stdout = Some(b),
            Ok((false, b)) => stderr = Some(b),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !killed => {
                // SAFETY: the job is open.
                unsafe { TerminateJobObject(job.0, 1) };
                killed = true;
                deadline = std::time::Instant::now() + Duration::from_secs(5);
            }
            Err(_) => break, // a reader that never ends is left; its pipe ends with the job
        }
    }
    let mut code = 0u32;
    // SAFETY: the process handle is open; one u32 out.
    unsafe { GetExitCodeProcess(process.0, &mut code) };
    let ended = if timed_out {
        Ended::TimedOut
    } else if over.load(Ordering::SeqCst) {
        Ended::TooBig
    } else {
        Ended::Exited(code)
    };
    drop(job); // KILL_ON_JOB_CLOSE: nothing of git's outlives this call
    Ok(Output { ended, stdout: stdout.unwrap_or_default(), stderr: stderr.unwrap_or_default() })
}

/// A neutral current folder for git (it works in `-C <repo>`): Windows' System32, never a repo
/// and not writable by the user.
pub fn neutral_cwd() -> PathBuf {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 512];
    // SAFETY: a buffer and its length.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return PathBuf::from("C:\\Windows\\System32");
    }
    crate::host::path_from_wide(&buf[..n])
}

/// Start a program the user asked for (Explorer, a terminal) without handing it any of this
/// process's handles (a git pipe inherited by a terminal would stay open as long as it runs),
/// and without waiting for it.
pub fn spawn_detached(exe: &Path, args: &[OsString], cwd: Option<&Path>) -> Result<(), String> {
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW};
    let app = crate::host::wide_path(exe);
    let mut cmd = command_line(exe, args);
    cmd.push(0);
    let cwd_w = cwd.map(crate::host::wide_path);
    // SAFETY: zeroed is valid for both structs.
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: NUL-terminated buffers alive for the call; no handles inherited.
    let ok = unsafe {
        CreateProcessW(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT,
            std::ptr::null(),
            cwd_w.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(crate::walk::error_words(&std::io::Error::last_os_error()));
    }
    drop((Owned(pi.hProcess), Owned(pi.hThread)));
    Ok(())
}
