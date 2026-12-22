//! Reading one repo, strictly read-only: its own config checked first (filters
//! switched off, or nothing read when the config cannot be checked), then git's reads, each on
//! its own (one failing leaves the others standing), then the in-progress markers and
//! FETCH_HEAD straight from the files. Nothing is cached across scans, nothing is written to a
//! repo: `GIT_OPTIONAL_LOCKS=0` keeps status from refreshing the index, `core.fsmonitor=false`
//! and a hooks folder that does not exist keep the repo's programs out.

use crate::discover::Kind;
use crate::gitconfig;
use crate::gitexe::Git;
use crate::ops::{Fetched, Op};
use crate::refs::{Branch, Commit, OnRemote, Remote, Worktree};
use crate::run::{self, Ended};
use crate::status::Status;
use crate::walk::Found;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// A read that failed: its short words (the row) and all of it (the detail panel, at most 2 KiB).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub short: String,
    pub full: String,
}

impl Failure {
    pub fn new(short: impl Into<String>) -> Failure {
        let s = short.into();
        Failure { full: s.clone(), short: s }
    }
}

pub type Res<T> = Result<T, Failure>;

/// A bare repo's status: not read (there is no working tree), not a failure.
pub const BARE: &str = "bare (no working tree)";

/// Git refused the repo: who owns its folder, and the command that would let it read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dubious {
    pub owner: String,
    /// Empty when no command can be offered (`safe_directory_command`).
    pub command: String,
}

/// A submodule `.gitmodules` names, and whether its folder holds a checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submodule {
    pub path: String,
    pub initialised: bool,
}

/// What the repo's own config says (before any git call).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigCheck {
    /// Filter drivers switched off for the reads.
    pub filters: Vec<String>,
    /// Settings that run a program on fetch: the repo is never fetched.
    pub fetch_commands: Vec<String>,
    /// Settings that change where or how a fetch reaches the network, or what it writes
    /// (`gitconfig::Loaded::fetch_settings`, and a local path remote that leads off this
    /// machine): the repo is never fetched.
    pub fetch_settings: Vec<String>,
    /// The config could not be checked: why (then git is not run at all).
    pub problem: Option<String>,
    /// The command line's reach (`walk::Reach::Here`) left the repo unopened: a file or a path
    /// it names leads elsewhere (why, in words beside it). Then git is not run at all.
    pub off: Option<(crate::discover::Off, String)>,
    /// A partial clone (`gitconfig::Loaded::promisor`): a read could fetch from its remote.
    pub promisor: bool,
    /// Why `read` did not run git after all, as a code word: `needs_newer_git` (a
    /// partial clone, and git older than 2.44 would fetch while reading), `promisor_program` (the
    /// command line's: a partial clone whose config names a program for fetching).
    pub refused: Option<&'static str>,
    /// The command line's look met more of the working tree than its caps (`SWEEP_FOLDERS`,
    /// `SWEEP_MS`): the repo is read without untracked files (`--untracked-files=no`) and only the
    /// submodules its index names are looked at first.
    pub capped: bool,
    /// For a refusal found in another git folder than the repo's own (a submodule's in
    /// `.git\modules`, a nested repo): that folder, as a path under the repo.
    /// The parent is not opened either.
    pub inside: Option<String>,
    /// The command line's local path remotes it took as written (`gitconfig::here_local`, each a
    /// repo that passed the same look). Empty for the window. A fetch judges and holds the ones
    /// git will really open (`fetch::opened`, after the person's own rewrites).
    pub local_remotes: Vec<PathBuf>,
    /// The command line's: each remote's `url` and `pushurl` values as its config writes them (by
    /// remote name). Empty for the window.
    pub fetch_urls: Vec<(String, String)>,
    pub push_urls: Vec<(String, String)>,
    /// The command line's: the transports the written URLs were judged to need (`gitconfig::
    /// here_protocol`: `file`, `https`, `ssh`, `http`, `git`). Empty for the window. A fetch's
    /// net is built from the URLs git will really open (`fetch::opened`).
    pub protocols: Vec<&'static str>,
    /// The include files the look read (the command line holds them while git runs).
    pub included: Vec<PathBuf>,
    /// The command line's: what git would open for a fetch is something it never fetches
    /// (`fetch::opened` answered `Unfetched`: the person's own rewrites send a remote elsewhere, or
    /// a remote's name starts with `-`): `fetch` skips it, `scan` says so.
    pub rewritten: Option<crate::fetch::Unfetched>,
    /// The remotes the repo's own config sets to `skipFetchAll` (`remote.<name>.skipFetchAll`,
    /// the last value as git takes it): the command line's per-remote fetch leaves them out, as
    /// `fetch --all` does.
    pub skip_fetch_all: Vec<String>,
}

impl ConfigCheck {
    /// The row's line about it, if any.
    pub fn warning(&self) -> Option<String> {
        if let Some(p) = &self.problem {
            return Some(format!("Repo config could not be checked ({}): not read", crate::text::clean(p)));
        }
        (!self.filters.is_empty()).then(|| {
            let names: Vec<String> = self.filters.iter().map(|f| crate::text::clean(f)).collect();
            format!("Repo config runs programs (filter {}): read with them switched off; counts can differ from your own git status", names.join(", "))
        })
    }
}

/// Everything read about one repo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub config: ConfigCheck,
    pub status: Res<Status>,
    pub branches: Res<Vec<Branch>>,
    pub last: Res<Option<Commit>>,
    pub remotes: Res<Vec<Remote>>,
    pub worktrees: Res<Vec<Worktree>>,
    pub op: Res<Option<Op>>,
    pub fetched: Fetched,
    pub dubious: Option<Dubious>,
    pub submodules: Vec<Submodule>,
    /// Its folder went between the scan and this read.
    pub gone: bool,
    /// It uses Git LFS: its LFS files are left out of status (`LFS_NOTE`).
    pub lfs: bool,
    /// Some of its tracked files have a git filter other than LFS: they are left out of status
    /// (`FILTER_NOTE`).
    pub filtered: bool,
    /// For a submodule on a detached HEAD, whether that commit is on a remote.
    pub head_on_remote: OnRemote,
}

/// The detail panel's words for a repo that uses Git LFS.
pub const LFS_NOTE: &str = "Uses Git LFS: LFS files are not checked (checking them would let git-lfs write)";

/// The detail panel's words for a repo with files that have a git filter (LFS has its own line).
pub const FILTER_NOTE: &str = "Files with a git filter are not checked (git would run the filter's program)";

/// Status's own arguments; its pathspec (`KEEP_UNFILTERED`) follows `--`.
pub const STATUS: [&str; 7] = ["status", "--porcelain=v2", "--branch", "--show-stash", "-z", "--untracked-files=normal", "--ignore-submodules=dirty"];

/// Status keeps only the paths whose `filter` attribute names no driver (unspecified, set without
/// a value, or unset): a path with `filter=<driver>` is never hashed, so its clean filter never
/// runs, whatever the driver and wherever it is configured. It names what to
/// keep because git's `attr:filter` magic matches only a filter set without a value, never
/// `filter=nb`. With git-lfs off (`run::LFS_OFF`) a checked-out LFS file would never equal its
/// pointer anyway.
pub const KEEP_UNFILTERED: [&str; 3] = [":(attr:!filter)", ":(attr:filter)", ":(attr:-filter)"];

/// `ls-files`' pathspec for the tracked files `KEEP_UNFILTERED` leaves out, LFS's own excepted.
pub const FILTERED: [&str; 5] = [".", ":(exclude,attr:!filter)", ":(exclude,attr:filter)", ":(exclude,attr:-filter)", ":(exclude,attr:filter=lfs)"];

/// On every read: no credential helper (a read never needs one). A fetch keeps the user's own.
pub const NO_CREDENTIALS: [&str; 2] = ["-c", "credential.helper="];

impl Info {
    /// Nothing could be read: every read is this failure.
    pub fn failed(f: Failure) -> Info {
        Info {
            config: ConfigCheck::default(),
            status: Err(f.clone()),
            branches: Err(f.clone()),
            last: Err(f.clone()),
            remotes: Err(f.clone()),
            worktrees: Err(f.clone()),
            op: Err(f),
            fetched: Fetched::Never,
            dubious: None,
            submodules: Vec::new(),
            gone: false,
            lfs: false,
            filtered: false,
            head_on_remote: OnRemote::NotChecked,
        }
    }

    /// The first failure among the reads, for the row's error line (a bare repo's status, which
    /// is not read, is no failure).
    pub fn first_error(&self) -> Option<&Failure> {
        [self.status.as_ref().err(), self.branches.as_ref().err(), self.last.as_ref().err(), self.remotes.as_ref().err(), self.worktrees.as_ref().err(), self.op.as_ref().err()].into_iter().flatten().find(|f| f.short != BARE)
    }
}

/// What every git call of a scan shares.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub git: Git,
    /// A folder that does not exist (`core.hooksPath`).
    pub hooks: PathBuf,
    /// git's own current folder (it works in `-C <repo>`).
    pub cwd: PathBuf,
    /// For `~/` in a repo config's include, and git's own `HOME` on every call (`run::git_home`).
    pub home: Option<PathBuf>,
    /// Added to the environment, each replacing any variable of its name (tests only:
    /// GIT_TEST_ASSUME_DIFFERENT_OWNER, the fixture's config).
    pub extra_env: Vec<(OsString, OsString)>,
    pub timeout: Duration,
    /// How far paths the repo's files name are followed (`walk::Reach`): the window's `Ask`, or
    /// the command line's `Here` (checked before any git call: `here_only`).
    pub reach: crate::walk::Reach,
    /// The command line's hold on the repo (`hold_found`): git starts only
    /// with exactly the held folder's plain path, and only once every held place is walked again
    /// from the drive down and proved the same; those walks stay open until git exits. None for
    /// the window.
    pub held: Option<std::sync::Arc<Holds>>,
    /// Added to a fetch's environment only, each replacing any variable of its name: the command
    /// line's net (`fetch::net`). Empty for the window.
    pub fetch_env: Vec<(OsString, OsString)>,
}

/// What the command line holds for one repo's git calls.
#[derive(Debug)]
pub struct Holds {
    /// The folder git runs in (`-C`, exactly its plain path).
    pub repo: crate::walk::Held,
    /// Its git folders (a separate one, a worktree's common folder) and, for a fetch, its local
    /// path remotes: proved again with it before every call.
    pub also: Vec<crate::walk::Held>,
    /// A local path remote git reaches through a junction (as git takes it from the URL, and the
    /// plain path of the folder it led to when held): the junction must still lead there before
    /// every call (git follows it itself).
    pub via: Vec<(PathBuf, PathBuf)>,
    /// The include files the look read (`hold_files`): opened and kept while git runs.
    pub files: std::sync::Mutex<Vec<PathBuf>>,
}

impl Holds {
    /// The include files the repo's config look read: from now on each git call holds them open
    /// (no delete sharing: neither they nor a folder above them can be renamed or swapped) for as
    /// long as git runs, and a call is not started when one is no longer a plain file on
    /// this PC.
    pub fn hold_files(&self, files: &[PathBuf]) {
        *self.files.lock().unwrap_or_else(|e| e.into_inner()) = files.to_vec();
    }

    /// Every held place walked again from the drive down for a git call in `repo`:
    /// the new walks, each holding its last folder open (shared for reading, writing and deleting)
    /// for as long as the caller keeps them; None when `repo` is not the held folder or any place
    /// is no longer the one held. Each junction git passes (`via`) is opened as itself first and
    /// kept, shared for reading only, so nobody can re-point or remove it while git runs, and only
    /// then proved to lead where it led; each include file is opened and kept.
    pub fn prove(&self, repo: &Path) -> Option<Kept> {
        if crate::walk::units(repo) != crate::walk::units(self.repo.path()) {
            return None;
        }
        let links: Vec<std::fs::File> = self.via.iter().map(|(spelled, _)| hold_link(spelled)).collect::<Option<_>>()?;
        if !self.via.iter().all(|(spelled, plain)| crate::walk::hold(spelled, true).is_ok_and(|h| h.path() == plain)) {
            return None;
        }
        let files: Vec<std::fs::File> = self
            .files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|f| crate::cli_guard::check_path(f, Path::new(""), &crate::walk::NoServers).ok().and_then(|c| crate::cli_guard::open_input(&c).ok()).map(no_delete_share))
            .collect::<Option<_>>()?;
        let walks: Vec<crate::cli_guard::Walked> = std::iter::once(&self.repo).chain(&self.also).map(crate::walk::Held::reprove).collect::<Option<_>>()?;
        // A folder's own handle (shared for deleting) does not stop that folder being renamed,
        // only the folders above it (measured); a handle on a file INSIDE it does. So each held
        // folder also gets one file inside it opened as itself through the held handle and kept:
        // a `.git` file, else `config` (a git folder's, or a bare repo's), else `commondir` (a
        // worktree's git folder): files no read or fetch rewrites. A working tree's own git folder
        // is held itself (`also`), so the working tree cannot be renamed either.
        // Each anchor is opened again from its own handle shared for reading and writing only
        // (`no_delete_share`), so it cannot be renamed or moved out of its folder while kept.
        let anchors = walks.iter().filter_map(|w| w.folder()).filter_map(|f| [".git", "config", "commondir"].iter().find_map(|n| crate::cli_guard::open_at(f, std::ffi::OsStr::new(n)).ok())).map(no_delete_share).collect();
        Some(Kept { _walks: walks, _anchors: anchors, _links: links, _files: files })
    }
}

/// A junction opened as itself (never followed), shared for reading only: while kept, no other
/// program can open it to write (re-point it) or delete it. None: it cannot be opened so.
fn hold_link(p: &Path) -> Option<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, OPEN_EXISTING};
    let mut w = crate::walk::long(&crate::walk::units(p));
    w.push(0);
    // SAFETY: a NUL-terminated path; attributes only, the reparse point itself; the handle is
    // owned by the File made from it.
    let h = unsafe { CreateFileW(w.as_ptr(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, std::ptr::null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: a handle just opened, owned by nothing else.
    Some(unsafe { std::fs::File::from_raw_handle(h as _) })
}

/// `file` opened again from its own handle (never by name), to read, shared for reading and
/// writing but NOT for deleting: while it is open nobody can delete, rename or move
/// it, so it stays inside the folder it anchors. Measured: a fetch from a local path remote still
/// succeeds with the git folder's `config` held so (a fetch does not rewrite `config`). When
/// another process holds it for deleting right now, the shared handle is kept instead.
fn no_delete_share(file: std::fs::File) -> std::fs::File {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE, ReOpenFile};
    // SAFETY: an open handle owned by `file`; the new handle is owned by the File made from it.
    let h = unsafe { ReOpenFile(file.as_raw_handle() as _, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, 0) };
    if h == INVALID_HANDLE_VALUE {
        return file;
    }
    // SAFETY: a handle just opened, owned by nothing else.
    unsafe { std::fs::File::from_raw_handle(h as _) }
}

/// What a git call keeps open while git runs (`Holds::prove`): the new walk of each
/// held place (its last folder's handle) and a file inside each where there is one. Dropped when
/// the call returns.
pub struct Kept {
    _walks: Vec<crate::cli_guard::Walked>,
    _anchors: Vec<std::fs::File>,
    /// The junctions git passes, each opened as itself (`hold_link`).
    _links: Vec<std::fs::File>,
    /// The include files the look read.
    _files: Vec<std::fs::File>,
}

/// Why a git call of the command line was not started: the repo's folder (or one of its git
/// folders, or a local remote) is no longer the one held and looked at, or git was asked about
/// another folder.
pub const NOT_HELD: &str = "not started: the repo's folder is no longer the one looked at";

impl Ctx {
    pub fn new(git: Git, local_data: &Path) -> Ctx {
        let mut r = [0u8; 8];
        crate::host::random_bytes(&mut r);
        let hooks = local_data.join(format!("no-hooks-{}", r.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        Ctx { git, hooks, cwd: run::neutral_cwd(), home: run::git_home_here(), extra_env: Vec::new(), timeout: run::READ_TIMEOUT, reach: crate::walk::Reach::Ask, held: None, fetch_env: Vec::new() }
    }

    fn env(&self, repo: &Path, fetch: bool) -> Vec<(OsString, OsString)> {
        let mut e = run::git_env(std::env::vars_os(), run::ceiling(repo).0, fetch);
        // The overrides no child git may lose, through the environment too.
        e.extend(run::override_env(&self.hooks));
        // Git expands `~/` in a config's include with HOME: it gets the home the includes were
        // judged under (`run::git_home`), so git loads the file that was looked at and no other.
        if let Some(h) = &self.home {
            e.retain(|(n, _)| !n.eq_ignore_ascii_case("HOME"));
            e.push(("HOME".into(), h.clone().into_os_string()));
        }
        // No read ever fetches a partial clone's missing objects from its remote (git 2.44 and
        // newer honour it; `read` does not read a partial clone with an older git): a read reaches
        // no host and runs no program a repo names for fetching (both reaches).
        if !fetch {
            e.retain(|(n, _)| !n.eq_ignore_ascii_case("GIT_NO_LAZY_FETCH"));
            e.push(("GIT_NO_LAZY_FETCH".into(), "1".into()));
        }
        for (k, v) in self.extra_env.iter().chain(if fetch { self.fetch_env.iter() } else { [].iter() }) {
            // Each name once (Windows looks names up ignoring case): the last one given wins.
            e.retain(|(n, _)| !n.eq_ignore_ascii_case(k));
            e.push((k.clone(), v.clone()));
        }
        e
    }

    /// A git call's arguments: `run::git_args`, with `NO_CREDENTIALS` first on every read.
    /// A fetch keeps the user's own credential helper: it is the user's own network
    /// action.
    pub fn args(&self, repo: &Path, overrides: &[String], command: &[&str], fetch: bool) -> Vec<OsString> {
        let mut o: Vec<String> = if fetch { Vec::new() } else { NO_CREDENTIALS.iter().map(|s| s.to_string()).collect() };
        o.extend(overrides.iter().cloned());
        run::git_args(repo, &self.hooks, &o, command)
    }

    /// One git call in `repo`, as it ended, its stdout kept up to `out_cap`.
    pub fn output(&self, repo: &Path, overrides: &[String], command: &[&str], timeout: Duration, fetch: bool, out_cap: usize) -> run::Output {
        // The command line: only in the folder held for this repo, every held place
        // walked again right before git starts (git takes plain paths only, and this one was
        // proved to name it). The new
        // walks' folder handles, and a file inside each held folder where there is one, stay open
        // until git has exited (`_kept` drops at the end of this call), so no folder above a held
        // place (nor the place itself, past its kept file) can be renamed or swapped for a link
        // between the proof and git's own opens. The one place in the family where a reader
        // holds a handle on the person's folders across an operation; shared every way, and git's
        // own current folder in the repo blocks the same renames anyway.
        let _kept = match &self.held {
            Some(h) => match h.prove(repo) {
                Some(walks) => Some(walks),
                None => return run::Output { ended: Ended::NotStarted(NOT_HELD.into()), stdout: Vec::new(), stderr: Vec::new() },
            },
            None => None,
        };
        // A `;` in the path above the repo: no ceiling can be given for those folders, so git is
        // started only when none of them could be a repo it would read instead of this one, or
        // when git takes the repo's own git folder and so never walks up to them.
        if run::repo_above(&run::ceiling(repo).1) && !run::own_git_folder(repo, self.reach) {
            return run::Output { ended: Ended::NotStarted(run::REPO_ABOVE.into()), stdout: Vec::new(), stderr: Vec::new() };
        }
        let args = self.args(repo, overrides, command, fetch);
        let env = self.env(repo, fetch);
        run::run(&run::Spec { exe: &self.git.exe, args: &args, env: &env, cwd: &self.cwd, timeout, out_cap, err_cap: run::ERR_CAP })
    }

    /// One git call in `repo`: stdout, or the failure in words.
    pub fn call(&self, repo: &Path, overrides: &[String], command: &[&str], timeout: Duration, fetch: bool) -> Res<Vec<u8>> {
        let o = self.output(repo, overrides, command, timeout, fetch, run::OUT_CAP);
        match o.ended {
            Ended::Exited(0) => Ok(o.stdout),
            Ended::Exited(code) => Err(failure_of(&o.stderr, code)),
            Ended::TimedOut => Err(Failure { short: format!("timed out after {} s", timeout.as_secs()), full: format!("git did not finish in {} s and was stopped. {}", timeout.as_secs(), crate::text::clean_bytes(&o.stderr, 2048)).trim().to_string() }),
            Ended::TooBig => Err(Failure::new("too many changes to count (git's answer passed 16 MiB)")),
            Ended::NotStarted(e) => Err(Failure::new(e)),
        }
    }
}

/// git's stderr in words: the first line (cleaned) for the row, all of it (2 KiB) for the panel.
pub fn failure_of(stderr: &[u8], code: u32) -> Failure {
    let text = String::from_utf8_lossy(stderr);
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let short = if code >= 0xC000_0000 {
        format!("git crashed (exit code {code:#X})")
    } else if first.contains("not a git repository") {
        "not a repository after all (git does not read its .git)".into()
    } else if first.is_empty() {
        format!("git failed (exit code {code})")
    } else {
        crate::text::clean_max(first, 200)
    };
    let full = crate::text::clean_max(&text, 2048);
    Failure { full: if full.is_empty() { short.clone() } else { full }, short }
}

pub fn is_dubious(stderr_or_full: &str) -> bool {
    stderr_or_full.contains("detected dubious ownership")
}

/// The command that lets git read a repo owned by another account (VibeRepos never runs it),
/// pasted as it is into PowerShell (the terminal the app opens) or cmd: the path must stay
/// literal text in both. Letters, digits and `/ : . _ -` go bare; anything else
/// is double-quoted, inside which both shells keep the text as it is except PowerShell's `$` and
/// backtick, cmd's `%` and `!` and the quotes themselves (PowerShell also takes U+201C..U+201E
/// for `"`). A path holding one of those, an invisible character (a line separator would end the
/// command; the rest do not show in the tooltip) or a unit that is not text (U+FFFD: git would
/// get another path) gets no command: empty, and the window then offers none.
pub fn safe_directory_command(path: &Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    if p.contains(['$', '`', '%', '!', '"', '\u{201C}', '\u{201D}', '\u{201E}', '\u{FFFD}']) || p.chars().any(crate::text::invisible) {
        return String::new();
    }
    let bare = p.chars().all(|c| c.is_alphanumeric() || matches!(c, '/' | ':' | '.' | '_' | '-'));
    let q = if bare { p } else { format!("\"{p}\"") };
    format!("git config --global --add safe.directory {q}")
}

/// The config files of a repo, in the order git reads them: the common folder's `config`, then
/// the worktree's own `config.worktree`.
pub fn config_files(found: &Found) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(c) = &found.common {
        v.push(c.join("config"));
    }
    if let Some(g) = &found.gitdir {
        v.push(g.join("config.worktree"));
    }
    v
}

pub fn check_config(found: &Found, home: Option<&Path>) -> ConfigCheck {
    check_config_in(found, home, crate::walk::Reach::Ask)
}

/// The most folders the command line's look goes through for one repo, and how long it may take.
/// Past either in the working tree the repo is read all the same, without untracked files
/// (`ConfigCheck::capped`: status is told `--untracked-files=no` and only the submodules the index
/// names are looked at); past either in a git folder it is not opened (`Off::TooBig`).
pub const SWEEP_FOLDERS: usize = 100_000;
pub const SWEEP_MS: u64 = 20_000;

thread_local! {
    /// A test's own folder cap (this thread's looks only; never set outside the tests). Not
    /// behind `cfg(test)`: the source checks read this file up to its first test marker.
    pub(crate) static TEST_SWEEP_CAP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

fn sweep_cap() -> usize {
    TEST_SWEEP_CAP.with(|c| c.get()).unwrap_or(SWEEP_FOLDERS)
}

/// A refusal of the command line's look: why (`Off`) and, as data, what was not allowed (a key's
/// name, a path under the repo: cleaned, at most 200 characters).
pub type Refused = (crate::discover::Off, String);

fn refuse(off: crate::discover::Off, what: &str) -> Option<Refused> {
    Some((off, crate::text::clean_max(what, 200)))
}

/// `check_config` with a reach. Both reaches: the fetch rule (`fetch_settings`); a local path
/// remote counts only where it leads to this machine (through junctions too,
/// `walk::here_through_junctions`; the command line's also in a spelling git opens as written, and
/// the repo it names must pass the same look, since a fetch from it runs git in that repo); a
/// legacy remote file (`remotes\`, `branches\`) is never fetched through. `Here` reads the repo's
/// config as the window does (every key) and keeps what is about PLACES: config files
/// opened without following a link, an include followed only on this PC (`walk::answers`), the
/// paths git opens on a read on this PC (`place_rules`: `core.worktree` only the repo's own folder,
/// `core.excludesFile` and `core.attributesFile` never elsewhere), and the look at everything git
/// could open (`here_only`).
pub fn check_config_in(found: &Found, home: Option<&Path>, reach: crate::walk::Reach) -> ConfigCheck {
    let here = reach == crate::walk::Reach::Here;
    let l = gitconfig::load_in(&config_files(found), home, reach);
    let mut fetch_settings = l.fetch_settings();
    let mut add = |name: &str| {
        if !fetch_settings.iter().any(|s| s == name) {
            fetch_settings.push(name.to_string());
        }
    };
    let mut local_remotes: Vec<PathBuf> = Vec::new();
    for url in l.remote_urls() {
        if here {
            // The command line: only a spelling git opens exactly as written, and a
            // repo there that passes the same look; anything else is never fetched.
            match gitconfig::here_local(&url) {
                gitconfig::HereLocal::NotLocal => {}
                gitconfig::HereLocal::Path(p) if local_remote_ok(&p, home) => {
                    if !local_remotes.contains(&p) {
                        local_remotes.push(p);
                    }
                }
                gitconfig::HereLocal::Path(_) | gitconfig::HereLocal::Refused => add("remote.<name>.url"),
            }
        } else if let gitconfig::UrlForm::Local(p) = gitconfig::url_form(&url) {
            // Every place git's upload-pack may open for it (`<p>\.git`, `<p>`, `<p>.git\.git`,
            // `<p>.git`, measured for `here_local`), not only `<p>`.
            let target = crate::discover::lexical(&found.path.join(&p));
            let mut dotgit = target.clone().into_os_string();
            dotgit.push(".git");
            let dotgit = PathBuf::from(dotgit);
            if ![target.join(".git"), target.clone(), dotgit.join(".git"), dotgit].iter().all(|t| crate::walk::here_through_junctions(t)) {
                add("remote.<name>.url");
            }
        }
    }
    // The transport each written fetch URL was judged to need (a fetch builds its net from what
    // git will really open: `fetch::opened`).
    let mut protocols: Vec<&'static str> = Vec::new();
    let (fetch_urls, push_urls) = if here { (l.fetch_urls(), l.push_urls()) } else { (Vec::new(), Vec::new()) };
    for (_, url) in &fetch_urls {
        match gitconfig::here_protocol(url) {
            Some(p) if !protocols.contains(&p) => protocols.push(p),
            Some(_) => {}
            None => add("remote.<name>.url"),
        }
    }
    if legacy_remote_files(found) {
        add("remotes/ or branches/ files");
    }
    // What was not allowed, as data: the include's key, else the config file (never a full path).
    let mut off = l.off.map(|o| (o, l.off_key.unwrap_or("config").to_string()));
    let mut capped = false;
    let mut inside = None;
    if here && off.is_none() && l.problem.is_none() {
        off = not_allowed(found, &l, home);
        if off.is_none() {
            let look = here_only(found, home);
            off = look.off;
            capped = look.capped;
            inside = look.inside;
        }
    }
    ConfigCheck { filters: l.filters(), fetch_commands: l.fetch_commands(), fetch_settings, problem: l.problem.clone(), off, promisor: l.promisor(), refused: None, capped, inside, local_remotes, fetch_urls, push_urls, protocols, included: l.included.clone(), rewritten: None, skip_fetch_all: l.skip_fetch_all() }
}

/// The repo's own config judged for places (`place_rules`): `core.worktree` must be the repo's
/// own folder.
fn not_allowed(found: &Found, l: &gitconfig::Loaded, home: Option<&Path>) -> Option<Refused> {
    let config = found.common.as_ref().map(|c| c.join("config")).unwrap_or_else(|| found.path.join("config"));
    place_rules(l, &config, home, &|p| under(p, &found.path) && under(&found.path, p))
}

/// The paths a config names that git opens on a read (`gitconfig::Loaded::read_paths`), judged by
/// where they lead: `core.worktree` must lead to a folder `worktree_ok` takes (else `elsewhere`);
/// `core.excludesFile` and `core.attributesFile` only to this PC (else `off_machine` or `device`,
/// never asked: a file on a share would make git sign in to that server). The key is named as data.
fn place_rules(l: &gitconfig::Loaded, config: &Path, home: Option<&Path>, worktree_ok: &dyn Fn(&Path) -> bool) -> Option<Refused> {
    use crate::discover::Off;
    for (key, value) in l.read_paths() {
        let p = gitconfig::include_path(&value, config, home);
        if key == "core.worktree" {
            if !p.as_deref().and_then(here_place).is_some_and(|p| worktree_ok(&p)) {
                return refuse(Off::Elsewhere, key);
            }
            continue;
        }
        let Some(p) = p else { continue };
        match crate::walk::place(&p) {
            crate::walk::Place::Here => {}
            crate::walk::Place::Device => return refuse(Off::Device, key),
            crate::walk::Place::Ask(_) if crate::walk::here_through_junctions(&p) => {}
            crate::walk::Place::Ask(_) => return refuse(Off::OffMachine, key),
        }
    }
    None
}

/// A path a repo's own files name, as the place it leads to on this PC: as it is
/// when nothing on the way is a link; past junctions onto this PC only, the plain path of the
/// folder or file they lead to (`walk::hold`, every step walked as itself); None when it may lead
/// elsewhere (a share, a mapped or substituted drive, a symbolic link, a device) or a junction's
/// target cannot be held.
pub(crate) fn here_place(p: &Path) -> Option<PathBuf> {
    match crate::walk::place(p) {
        crate::walk::Place::Here => Some(p.to_path_buf()),
        crate::walk::Place::Ask(_) if crate::walk::here_through_junctions(p) => crate::walk::hold(p, true).ok().map(|h| h.path().to_path_buf()),
        _ => None,
    }
}

/// A non-empty `remotes` or `branches` folder in the repo's git folders: git's legacy remote
/// files, which name a URL and refspecs outside the config. Listed, never opened.
fn legacy_remote_files(found: &Found) -> bool {
    let dirs = [found.gitdir.as_deref(), found.common.as_deref()];
    dirs.into_iter().flatten().any(|g| ["remotes", "branches"].iter().any(|n| !crate::walk::list(&crate::walk::long(&crate::walk::units(&g.join(n))), &crate::walk::Mode::new(0)).items.is_empty()))
}

/// A local path remote the command line may fetch from: on this machine (a junction on the way
/// judged by where it leads, as the window takes one), a repo its walk finds right
/// there, whose own files pass the same look.
pub(crate) fn local_remote_ok(target: &Path, home: Option<&Path>) -> bool {
    if !crate::walk::here_through_junctions(target) {
        return false;
    }
    // git runs its upload-pack in the folder the URL leads to: the look is at exactly that folder
    // (held by the guard's walk: no part ending in a dot or a space, no link but a junction onto
    // this PC). A bundle (a file) or anything else that is not a folder is refused.
    let Some(target) = crate::walk::hold(target, true).ok().filter(crate::walk::Held::is_folder).map(|h| h.path().to_path_buf()) else { return false };
    let w = crate::walk::walk_in(std::slice::from_ref(&target), crate::walk::Reach::Here, 0, &std::sync::atomic::AtomicBool::new(false), &|_| {});
    let Some(f) = w.found.first().filter(|f| f.kind.readable()) else { return false };
    let l = gitconfig::load_in(&config_files(f), home, crate::walk::Reach::Here);
    l.problem.is_none() && not_allowed(f, &l, home).is_none() && here_only(f, home).off.is_none()
}

/// What the look has used so far, against its caps.
struct Sweep {
    folders: usize,
    until: std::time::Instant,
}

impl Sweep {
    fn new() -> Sweep {
        Sweep { folders: 0, until: std::time::Instant::now() + std::time::Duration::from_millis(SWEEP_MS) }
    }
    /// One more folder to list: false once past the caps.
    fn one(&mut self) -> bool {
        self.folders += 1;
        self.folders <= sweep_cap() && std::time::Instant::now() <= self.until
    }
}

/// `inner` is `outer` or below it, by text (`.` and `..` resolved), case-blind as Windows compares.
fn under(inner: &Path, outer: &Path) -> bool {
    let key = |p: &Path| crate::discover::lexical(p).to_string_lossy().replace('/', "\\").to_lowercase().trim_end_matches('\\').to_string();
    let (i, o) = (key(inner), key(outer));
    i == o || i.strip_prefix(&o).is_some_and(|r| r.starts_with('\\'))
}

/// One path as git takes it from a `.git` file's `gitdir: ` line or a `commondir`/`gitdir` file,
/// read STRICTLY: valid UTF-8, the one line and at most a line end after it, no control character,
/// none of `? * < > | "`, no share or device form (`\\`, `//`), a colon only after a drive letter;
/// relative to `base` unless it is a drive path. None: not read strictly (refused by the caller).
fn strict_path(text: &str, base: &Path) -> Option<PathBuf> {
    let t = text.strip_suffix('\n').unwrap_or(text);
    let t = t.strip_suffix('\r').unwrap_or(t);
    let t = t.trim_end_matches([' ', '\t']);
    if t.is_empty() || t.chars().any(|c| c.is_control() || matches!(c, '?' | '*' | '<' | '>' | '|' | '"')) {
        return None;
    }
    let p = t.replace('/', "\\");
    if p.starts_with('\\') {
        return None;
    }
    let b = p.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    if p[if drive { 2 } else { 0 }..].contains(':') || (b.len() >= 2 && b[1] == b':' && !drive) {
        return None;
    }
    Some(crate::discover::lexical(&if drive { PathBuf::from(&p) } else { base.join(&p) }))
}

/// A small file (a `.git` file, `commondir`, `gitdir`) read without following a link, as text.
fn small_text(file: &Path) -> Result<Option<String>, Refused> {
    use crate::discover::Off;
    match gitconfig::read_capped_in(file, crate::discover::GIT_FILE_MAX, crate::walk::Reach::Here) {
        Ok(Some(b)) => String::from_utf8(b).map(Some).or(Err((Off::GitFile, crate::text::shown_path(file)))),
        Ok(None) => Ok(None),
        Err(gitconfig::Unread::Off(o, _)) => Err((o, crate::text::shown_path(file))),
        Err(gitconfig::Unread::Failed(_)) => Err((Off::GitFile, crate::text::shown_path(file))),
    }
}

/// The repo's own places a path git follows may lead to: its git folders and its working tree.
struct Scope<'a> {
    found: &'a Found,
    home: Option<&'a Path>,
    /// Folders inside the working tree a `.git` file or `commondir` names: swept as git folders.
    named: Vec<PathBuf>,
    /// Other git folders whose config was judged already.
    judged: Vec<PathBuf>,
    /// Folders listed to find the git folders under `modules` (capped as the sweep is).
    listed: usize,
    /// The git folder a refusal was found in, when not the repo's own (`ConfigCheck::inside`).
    inside: Option<String>,
}

impl<'a> Scope<'a> {
    fn new(found: &'a Found, home: Option<&'a Path>) -> Scope<'a> {
        Scope { found, home, named: Vec::new(), judged: Vec::new(), listed: 0, inside: None }
    }
    /// One of the repo's own git folders (its config is judged by `not_allowed`).
    fn own(&self, d: &Path) -> bool {
        [self.found.gitdir.as_deref(), self.found.common.as_deref()].into_iter().flatten().any(|g| under(d, g) && under(g, d))
    }
    /// Another git folder git may load the config of (a submodule's, a nested repo's): its
    /// `config` and `config.worktree` read as the repo's own are (`load_in(Here)`:
    /// no link followed, an include only on this PC) and judged by the same place rules.
    /// A refusal here refuses the parent, the folder named in `inside`.
    fn judge(&mut self, dir: &Path) -> Option<Refused> {
        use crate::discover::Off;
        if self.own(dir) || self.judged.iter().any(|j| under(j, dir) && under(dir, j)) {
            return None;
        }
        self.judged.push(dir.to_path_buf());
        let l = gitconfig::load_in(&[dir.join("config"), dir.join("config.worktree")], self.home, crate::walk::Reach::Here);
        let r = if let Some(o) = l.off {
            refuse(o, l.off_key.unwrap_or("config"))
        } else if l.problem.is_some() {
            refuse(Off::GitFile, "config")
        } else {
            // A nested repo's working tree: inside this repo's.
            let root = self.found.path.clone();
            place_rules(&l, &dir.join("config"), self.home, &|p| under(p, &root))
        };
        if r.is_some() {
            self.inside = Some(crate::text::clean_max(&self.rel(dir), 200));
        }
        r
    }
    /// The git folders inside git folder `git` whose config git may load for this repo: each git
    /// folder under `modules` (a folder holding a `HEAD` file, as git tells one; its own `modules`
    /// in turn), whose config a submodule's own git reads. Each judged (`judge`). A linked
    /// worktree's record (`worktrees\<id>`) is not: git loads its `config.worktree` only when it
    /// runs in that worktree, which is a row of its own (its record is its own git folder there,
    /// `Scope::own`); its files are swept with the rest of the git folder all the same.
    fn judge_inside(&mut self, git: &Path) -> Option<Refused> {
        let mut queue = std::collections::VecDeque::from([git.join("modules")]);
        while let Some(d) = queue.pop_front() {
            let items = match self.list(&d) {
                Ok(i) => i,
                Err(x) => return Some(x),
            };
            if items.iter().any(|i| i.is("HEAD") && !i.dir()) {
                if let Some(x) = self.judge(&d).or_else(|| self.judge_inside(&d)) {
                    return Some(x);
                }
                continue;
            }
            queue.extend(items.iter().filter(|i| i.dir() && !i.link() && !i.online()).map(|i| d.join(crate::host::path_from_wide(&i.name))));
        }
        None
    }
    /// One folder's items for `judge_inside`, counted against the sweep's cap.
    fn list(&mut self, d: &Path) -> Result<Vec<crate::walk::Item>, Refused> {
        self.listed += 1;
        if self.listed > sweep_cap() {
            return Err((crate::discover::Off::TooBig, self.rel(d)));
        }
        self.listed_items(d)
    }
    /// One folder of the look, listed by its verbatim path: its entries, or a refusal. A listing
    /// error other than not found is `Unlisted` (a folder git can pass through but the
    /// look cannot list holds what nobody looked at, never "nothing found"), and an entry whose
    /// name is not one plain name is `OddName` (git would open another one by its
    /// plain name, a trailing dot or space dropped). Not found (never there, or gone): nothing.
    fn listed_items(&self, d: &Path) -> Result<Vec<crate::walk::Item>, Refused> {
        use crate::discover::Off;
        let l = crate::walk::list(&crate::walk::long(&crate::walk::units(d)), &crate::walk::Mode::new(0));
        if let Some(e) = l.error
            && !(matches!(e, 2 | 3) && l.items.is_empty())
        {
            let at = self.rel(d);
            return Err((Off::Unlisted, crate::text::clean_max(&format!("{}: {}", if at.is_empty() { "." } else { &at }, crate::walk::error_text(e)), 200)));
        }
        if let Some(odd) = l.items.iter().find(|i| crate::walk::odd_name(&i.name)) {
            return Err((Off::OddName, crate::text::clean_max(&self.rel(&d.join(crate::host::path_from_wide(&odd.name))), 200)));
        }
        Ok(l.items)
    }
    fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.found.path).map(|r| r.to_string_lossy().into_owned()).unwrap_or_else(|_| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
    }
    fn in_git(&self, p: &Path) -> bool {
        self.found.common.as_deref().is_some_and(|c| under(p, c)) || self.found.gitdir.as_deref().is_some_and(|g| under(p, g))
    }
    /// A target a strict path named: on this machine (past junctions onto this PC only, taken as
    /// the place they lead to: `here_place`), and inside the repo's git folders or its working tree
    /// (one there, outside the git folders, to sweep).
    fn target(&mut self, p: &Path, from: &Path) -> Option<Refused> {
        use crate::discover::Off;
        let Some(p) = here_place(p) else { return refuse(Off::Elsewhere, &self.rel(from)) };
        let p = p.as_path();
        if self.in_git(p) {
            // Swept with the repo's git folders already; another git folder there has its config
            // judged (a submodule's gitdir in `.git\modules`) whatever it holds: a folder reached
            // through a `.git` file, a `gitdir` or a `commondir` is judged even without a HEAD,
            // since a common folder needs none (`modules\y` with HEAD and `commondir` = `../x`:
            // git running for `y` loads `x\config`, includes followed; measured with git 2.53).
            return self.judge(p).or_else(|| self.judge_inside(p));
        }
        if under(p, &self.found.path) {
            if !self.named.iter().any(|n| under(n, p) && under(p, n)) {
                self.named.push(p.to_path_buf());
            }
            return None;
        }
        refuse(Off::Elsewhere, &self.rel(from))
    }
}

/// A git folder, every folder at any depth, never through a link and never into an online-only
/// cloud folder: a link anywhere in it refuses the repo; `objects\info\alternates` or
/// `http-alternates` anywhere refuses it (another object store: no chain is followed); every
/// `commondir` and `gitdir` file must be read strictly and name a place inside the repo (a linked
/// worktree's `gitdir` may name that worktree's `.git` file elsewhere on this PC when that file
/// names this very folder back).
fn sweep_git_folder(dir: &Path, s: &mut Sweep, scope: &mut Scope) -> Option<Refused> {
    use crate::discover::Off;
    // Another git folder than the repo's own: its config judged first.
    if let Some(x) = scope.judge(dir) {
        return Some(x);
    }
    let mut queue = std::collections::VecDeque::from([dir.to_path_buf()]);
    while let Some(d) = queue.pop_front() {
        if !s.one() {
            return refuse(Off::TooBig, &scope.rel(dir));
        }
        let items = match scope.listed_items(&d) {
            Ok(i) => i,
            Err(x) => return Some(x),
        };
        for i in items {
            let at = d.join(crate::host::path_from_wide(&i.name));
            if i.link() {
                return refuse(Off::Link, &scope.rel(&at));
            }
            if i.online() {
                continue;
            }
            if i.dir() {
                queue.push_back(at);
            } else if i.is("alternates") || i.is("http-alternates") {
                return refuse(Off::Alternates, &scope.rel(&at));
            } else if i.is("commondir") || i.is("gitdir") {
                let text = match small_text(&at) {
                    Ok(Some(t)) => t,
                    Ok(None) => continue,
                    Err(x) => return Some(x),
                };
                let Some(p) = strict_path(text.lines().next().unwrap_or(""), &d) else { return refuse(Off::GitFile, &scope.rel(&at)) };
                if i.is("gitdir") && worktree_pair(&p, &d) {
                    continue;
                }
                if let Some(x) = scope.target(&p, &at) {
                    return Some(x);
                }
            }
        }
    }
    // The git folders inside it (submodules' in `modules`): configs judged.
    scope.judge_inside(dir)
}

/// A linked worktree's record (`<git folder>\worktrees\<id>\gitdir` naming `p`): `p` is that
/// worktree's `.git` file, on this PC with no link on the way, and it names `folder` back.
fn worktree_pair(p: &Path, folder: &Path) -> bool {
    // Past junctions onto this PC only, as the file they lead to.
    let Some(p) = here_place(p) else { return false };
    if !p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(".git")) {
        return false;
    }
    let Ok(Some(text)) = small_text(&p) else { return false };
    let Some(rest) = text.strip_prefix("gitdir: ") else { return false };
    let Some(back) = strict_path(rest, p.parent().unwrap_or(&p)).and_then(|b| here_place(&b)) else { return false };
    under(&back, folder) && under(folder, &back)
}

/// One nested `.git` entry at `at` (in folder `d` of the working tree): a folder is swept as a git
/// folder; a file must be read strictly (`gitdir: <path>`) and name a place inside the repo;
/// anything else refuses the repo.
fn nested_dot(at: &Path, d: &Path, is_dir: bool, s: &mut Sweep, scope: &mut Scope) -> Option<Refused> {
    use crate::discover::Off;
    if is_dir {
        return sweep_git_folder(at, s, scope);
    }
    let text = match small_text(at) {
        Ok(Some(t)) => t,
        Ok(None) => return None,
        Err(x) => return Some(x),
    };
    let Some(path) = text.strip_prefix("gitdir: ").and_then(|r| strict_path(r, d)) else { return refuse(Off::GitFile, &scope.rel(at)) };
    scope.target(&path, at)
}

/// The working tree, every folder at any depth (the walk's skipped folders and its depth limit do
/// not apply: `git status` goes everywhere), never through a link, never into an online-only cloud
/// folder: each nested `.git` (`nested_dot`), and a `.gitattributes`, `.gitignore`, `.gitmodules`
/// or `.mailmap` that is a link. Ok(true): past the caps (the repo is read without untracked
/// files, `capped`).
fn sweep_tree(s: &mut Sweep, scope: &mut Scope) -> Result<bool, Refused> {
    use crate::discover::Off;
    let root = scope.found.path.clone();
    let mut queue = std::collections::VecDeque::from([root.clone()]);
    // The junction targets outside the tree already queued, by identity (the tree itself first):
    // loops and repeated targets are swept once.
    let mut targets: std::collections::HashSet<(u64, u128)> = crate::walk::identity(&root).into_iter().collect();
    while let Some(d) = queue.pop_front() {
        if !s.one() {
            return Ok(true);
        }
        let top = d == root;
        for i in scope.listed_items(&d)? {
            let at = d.join(crate::host::path_from_wide(&i.name));
            let dot = i.is(".git");
            // The repo's own `.git`: its git folders are swept first.
            if top && dot {
                continue;
            }
            let special = dot || [".gitattributes", ".gitignore", ".gitmodules", ".mailmap"].iter().any(|n| i.is(n));
            if i.link() {
                if special {
                    return Err((Off::Link, scope.rel(&at)));
                }
                // Git for Windows' status goes into a junction (measured: an untracked
                // file listed from inside one, and a `.git` file there parsed), so its target is
                // judged by the guard (this PC only, every step as itself) and swept with the same
                // checks and caps as the tree. A target inside the tree is swept in place already
                // (no link on its way: `walk::hold` proved it); one that cannot be held refuses the
                // repo (`link`). Symbolic links (file or folder) stay passed over: git takes them
                // as links and does not go through them (its documented behaviour; this account
                // cannot make one to measure).
                if i.tag == crate::walk::TAG_JUNCTION {
                    if !s.one() {
                        return Ok(true);
                    }
                    let target = match crate::walk::hold(&at, true) {
                        Ok(h) if h.is_folder() => h.path().to_path_buf(),
                        _ => return Err((Off::Link, scope.rel(&at))),
                    };
                    if under(&target, &root) {
                        continue;
                    }
                    match crate::walk::identity(&target) {
                        Some(id) if !targets.insert(id) => {}
                        Some(_) => queue.push_back(target),
                        None => return Err((Off::Link, scope.rel(&at))),
                    }
                }
                continue;
            }
            if i.online() {
                continue;
            }
            if dot {
                if let Some(x) = nested_dot(&at, &d, i.dir(), s, scope) {
                    return Err(x);
                }
            } else if i.dir() {
                queue.push_back(at);
            }
        }
    }
    Ok(false)
}

/// The folders a `.git` file or `commondir` named inside the working tree, swept as git folders
///; new ones found meanwhile too.
fn sweep_named(s: &mut Sweep, scope: &mut Scope) -> Option<Refused> {
    let mut done = 0;
    while done < scope.named.len() {
        let n = scope.named[done].clone();
        done += 1;
        if let Some(x) = sweep_git_folder(&n, s, scope) {
            return Some(x);
        }
    }
    None
}

/// The command line's look before any git call (`walk::Reach::Here`, default deny with
/// `not_allowed`): every folder of the repo's git folders (`sweep_git_folder`), then its whole
/// working tree for nested `.git` entries (`sweep_tree`), then every folder those name inside the
/// working tree. (refusal, capped): capped when the working tree was past the caps (the repo is
/// then read without untracked files, its submodules looked at from the index: `here_gitlinks`).
/// Nothing is asked of another machine: `walk::place` reads only this PC.
pub fn here_only(found: &Found, home: Option<&Path>) -> Look {
    let (off, capped, inside) = look(found, home);
    Look { off, capped, inside }
}

/// What the command line's look found: a refusal (and in which other git folder, `inside`), or
/// whether the working tree was past the caps.
#[derive(Debug, Default)]
pub struct Look {
    pub off: Option<Refused>,
    pub capped: bool,
    pub inside: Option<String>,
}

fn look(found: &Found, home: Option<&Path>) -> (Option<Refused>, bool, Option<String>) {
    let mut s = Sweep::new();
    let mut scope = Scope::new(found, home);
    let mut git_dirs: Vec<&Path> = Vec::new();
    for g in [found.gitdir.as_deref(), found.common.as_deref()].into_iter().flatten() {
        if !git_dirs.iter().any(|x| under(x, g) && under(g, x)) {
            git_dirs.push(g);
        }
    }
    for g in git_dirs {
        if let Some(x) = sweep_git_folder(g, &mut s, &mut scope) {
            return (Some(x), false, scope.inside);
        }
    }
    let mut capped = false;
    if !found.kind.bare() {
        match sweep_tree(&mut s, &mut scope) {
            Err(x) => return (Some(x), false, scope.inside),
            Ok(c) => capped = c,
        }
    }
    // The folders named inside the tree get a cap of their own (the tree's may be spent).
    let mut s2 = Sweep::new();
    let off = sweep_named(&mut s2, &mut scope);
    (off, capped, scope.inside)
}

/// For a repo whose working tree was past the caps: each gitlink the index names (`ls-files
/// --stage`, mode 160000) has its `.git` entry judged as the sweep judges one, and what it names
/// swept, the config of each git folder met judged. None: all fine; else the
/// refusal and, when found in another git folder, that folder (`ConfigCheck::inside`).
pub fn here_gitlinks(found: &Found, paths: &[String], home: Option<&Path>) -> Option<(Refused, Option<String>)> {
    let mut scope = Scope::new(found, home);
    let off = gitlinks_in(&mut scope, paths);
    off.map(|o| (o, scope.inside))
}

fn gitlinks_in(scope: &mut Scope, paths: &[String]) -> Option<Refused> {
    let found = scope.found;
    let mut s = Sweep::new();
    for p in paths.iter().take(10_000) {
        let rel = p.replace('/', "\\");
        let parts = Path::new(&rel).components();
        if !parts.clone().all(|c| matches!(c, Component::Normal(_))) {
            return refuse(crate::discover::Off::GitFile, p);
        }
        let d = found.path.join(&rel);
        let at = d.join(".git");
        // Where it leads first (a link on the way is never traversed by the look itself).
        if crate::walk::place(&at) != crate::walk::Place::Here {
            return refuse(crate::discover::Off::Elsewhere, p);
        }
        let item = crate::walk::attributes(&at);
        let is_dir = match item {
            Ok(None) => continue,
            Ok(Some(a)) if a & crate::walk::ATTR_REPARSE != 0 => return refuse(crate::discover::Off::Link, p),
            Ok(Some(a)) => a & crate::walk::ATTR_DIRECTORY != 0,
            Err(_) => return refuse(crate::discover::Off::GitFile, p),
        };
        if let Some(x) = nested_dot(&at, &d, is_dir, &mut s, scope) {
            return Some(x);
        }
    }
    sweep_named(&mut s, scope)
}

/// The gitlink paths in `ls-files --stage -z` output: entries of mode 160000.
pub fn gitlinks(listed: &[u8]) -> Vec<String> {
    listed
        .split(|&b| b == 0)
        .filter_map(|e| {
            let s = std::str::from_utf8(e).ok()?;
            let (meta, path) = s.split_once('\t')?;
            meta.starts_with("160000 ").then(|| path.to_string())
        })
        .collect()
}

/// `.gitmodules` in a working tree: each submodule's path and whether it is checked out.
pub fn submodules(work: &Path) -> Vec<Submodule> {
    submodules_in(work, crate::walk::Reach::Ask)
}

/// `submodules` with a reach: `Here` reads `.gitmodules` without following a link and never asks
/// a submodule folder that may lead to another machine (not shown as initialised).
pub fn submodules_in(work: &Path, reach: crate::walk::Reach) -> Vec<Submodule> {
    let Ok(Some(bytes)) = gitconfig::read_capped_in(&work.join(".gitmodules"), gitconfig::MAX_FILE, reach) else { return Vec::new() };
    let Ok(entries) = gitconfig::parse(&bytes) else { return Vec::new() };
    let mut out: Vec<Submodule> = Vec::new();
    for e in entries {
        if e.section == "submodule"
            && e.key == "path"
            && let Some(p) = e.value
        {
            let rel = p.replace('/', "\\");
            // Only a path inside the working tree is followed: no `..`, no root (`\x`) and no
            // drive (`Q:x` would replace the working tree by that drive's current
            // folder).
            let parts = Path::new(&rel).components();
            let inside = parts.clone().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) && parts.into_iter().any(|c| matches!(c, Component::Normal(_)));
            if !inside || out.iter().any(|s| s.path == p) {
                continue;
            }
            // `.gitmodules` is cloned content: its path is asked the way a gitdir, include or
            // common folder is before it is looked at, so a link in the working tree that may
            // lead to another machine gets the bounded probe. Not answered: not shown
            // as initialised.
            let dot = work.join(&rel).join(".git");
            let initialised = crate::walk::answers(&dot, reach).is_ok() && matches!(crate::walk::attributes(&dot), Ok(Some(_)));
            out.push(Submodule { path: p, initialised });
            if out.len() >= 200 {
                break;
            }
        }
    }
    out
}

/// A working tree that uses Git LFS: its top `.gitattributes` or the git folder's
/// `info\attributes` names `filter=lfs`, or git-lfs has made its folder in the common git folder
/// (it does on any clone or checkout with LFS files).
pub fn uses_lfs(found: &Found) -> bool {
    uses_lfs_in(found, crate::walk::Reach::Ask)
}

/// `uses_lfs` with a reach (`Here`: the files read without following a link).
pub fn uses_lfs_in(found: &Found, reach: crate::walk::Reach) -> bool {
    let names = |p: &Path| matches!(gitconfig::read_capped_in(p, gitconfig::MAX_FILE, reach), Ok(Some(b)) if b.windows(10).any(|w| w == b"filter=lfs"));
    names(&found.path.join(".gitattributes"))
        || found.common.as_deref().is_some_and(|c| names(&c.join("info").join("attributes")) || matches!(crate::walk::attributes(&c.join("lfs")), Ok(Some(a)) if a & crate::walk::ATTR_DIRECTORY != 0))
}

/// The filter drivers in `git config --list --name-only -z`'s answer: every
/// `filter.<driver>.clean`, `.smudge` or `.process` (section and key in any case, the driver as
/// written), each once. None when such a name is not text (it could not be switched off).
pub fn drivers(listed: &[u8]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for name in listed.split(|&b| b == 0) {
        if !name.get(..7).is_some_and(|s| s.eq_ignore_ascii_case(b"filter.")) {
            continue;
        }
        let name = std::str::from_utf8(name).ok()?;
        let Some((driver, key)) = name[7..].rsplit_once('.') else { continue };
        if !driver.is_empty() && ["clean", "smudge", "process"].iter().any(|k| key.eq_ignore_ascii_case(k)) && !out.iter().any(|d| d == driver) {
            out.push(driver.to_string());
        }
    }
    Some(out)
}

/// The `-c` switches that turn off every filter driver git would see in this repo:
/// the ones its own config names (read by VibeRepos first, every include followed)
/// and the ones any config level names as git reads them for it (`git config --list` in the
/// repo: system, global, the repo's own, includes with their real conditions). Err: they could
/// not be listed, or one cannot be switched off; the repo is then not read.
pub fn filter_switches(ctx: &Ctx, repo: &Path, config: &ConfigCheck) -> Res<Vec<String>> {
    let listed = ctx.call(repo, &[], &["config", "--list", "--name-only", "-z"], ctx.timeout, false).map_err(|f| Failure {
        short: "git's config could not be listed: not read".into(),
        full: format!("VibeRepos lists the filters every git config names before it reads a repo, to switch them off. Listing them failed: {}", f.full),
    })?;
    let mut names = config.filters.clone();
    for d in drivers(&listed).ok_or_else(|| Failure::new("a git config names a filter whose name is not text: not read"))? {
        if !names.contains(&d) {
            names.push(d);
        }
    }
    gitconfig::filter_overrides(&names).ok_or_else(|| Failure::new("a git config names a filter that cannot be switched off (its name holds =): not read"))
}

/// The command line's hold on a repo before any look or git call: its folder and its
/// git folders each held by the guard's walk (`walk::hold`: a junction onto this PC judged by its
/// target, nothing else followed, no name ending in a dot or a space, the plain path proved to name
/// the walked place). The repo comes back named by those walked paths, so every look, every config
/// file read (`gitconfig::read_capped_in`, through the guard's walk too) and every git call is on
/// the same place, and the context carries the hold (`Ctx::held`): git starts only there, walked
/// again first, with its git folders and the `remotes` given (a fetch's local path remotes, each
/// held as a place on this PC, a junction on the way judged by where it leads and proved again:
/// `fetch::opened`), all proved again before every
/// call and kept held while git runs (`Holds::prove`). Err: why, and the place it was
/// about (a git folder as a path under the repo; empty for the repo's own folder; `remote` for a
/// local remote).
pub fn hold_found(ctx: &Ctx, found: &Found, remotes: &[PathBuf]) -> Result<(Ctx, Found), Refused> {
    let under = |p: &Path| p.strip_prefix(&found.path).map(|r| r.to_string_lossy().into_owned()).unwrap_or_else(|_| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let repo = crate::walk::hold(&found.path, true).map_err(|(off, _)| (off, String::new()))?;
    let mut also: Vec<crate::walk::Held> = Vec::new();
    // A place git reaches by a name that passes a junction onto this PC (a `.git` junction, a
    // gitdir or common folder named through one, a local remote): the folder
    // it leads to is held, and the junction proved to lead there again before each call, since git
    // follows it itself.
    let mut via: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut git = |g: &Option<PathBuf>| -> Result<Option<PathBuf>, Refused> {
        let Some(g) = g.as_deref() else { return Ok(None) };
        let h = crate::walk::hold(g, true).map_err(|(off, _)| (off, crate::text::clean_max(&under(g), 200)))?;
        let p = h.path().to_path_buf();
        if crate::walk::units(&p) != crate::walk::units(g) && !via.iter().any(|(s, _)| s == g) {
            via.push((g.to_path_buf(), p.clone()));
        }
        if !also.iter().any(|a| a.path() == p) {
            also.push(h);
        }
        Ok(Some(p))
    };
    let mut f = found.clone();
    f.gitdir = git(&found.gitdir)?;
    f.common = git(&found.common)?;
    for r in remotes {
        let h = crate::walk::hold(r, true).map_err(|(off, _)| (off, "remote".to_string()))?;
        if crate::walk::units(h.path()) != crate::walk::units(r) {
            via.push((r.clone(), h.path().to_path_buf()));
        }
        also.push(h);
    }
    f.path = repo.path().to_path_buf();
    Ok((Ctx { held: Some(std::sync::Arc::new(Holds { repo, also, via, files: Default::default() })), ..ctx.clone() }, f))
}

/// A repo read again right after VibeRepos's own fetch of it worked: an empty FETCH_HEAD is then
/// that fetch's time (a remote with nothing in it yet leaves the file empty), not the unknown a
/// read on its own has to say (`ops::Fetched`). The window's fetch calls it (the command line's
/// fetch gives no fetch time). When it took that time, it gives the file's modified time for the
/// window to keep (`fetched_as_kept`).
pub fn fetched_just_now(info: &mut Info, found: &Found) -> Option<std::time::SystemTime> {
    if !matches!(&info.fetched, Fetched::Unknown(w) if w == crate::ops::EMPTY_FETCH_HEAD) {
        return None;
    }
    let Some(common) = found.common.as_deref() else {
        info.fetched = Fetched::Never;
        return None;
    };
    info.fetched = crate::ops::fetched_in(common, found.gitdir.as_deref(), true);
    if matches!(info.fetched, Fetched::At(_)) { crate::ops::fetch_head_modified(common, found.gitdir.as_deref()) } else { None }
}

/// A later read in the same session of a repo whose empty FETCH_HEAD `fetched_just_now` took as a
/// fetch's time (`kept`, the file's modified time then): the time holds while the file is still
/// that one. Any fetch since, one that failed too, rewrote it, so it reads unknown again. After a
/// restart nothing is kept: the file alone cannot tell an empty remote from a fetch that failed.
pub fn fetched_as_kept(info: &mut Info, found: &Found, kept: std::time::SystemTime) {
    if matches!(&info.fetched, Fetched::Unknown(w) if w == crate::ops::EMPTY_FETCH_HEAD)
        && let Some(common) = found.common.as_deref()
        && crate::ops::fetch_head_modified(common, found.gitdir.as_deref()) == Some(kept)
        && let Ok(d) = kept.duration_since(std::time::UNIX_EPOCH)
    {
        info.fetched = Fetched::At(d.as_secs() as i64);
    }
}

/// Whether each commit in `tips` is on a remote: git lists the commits of `revs` that no
/// remote-tracking ref holds, and a tip among them is on none.
fn on_remote(ctx: &Ctx, repo: &Path, overrides: &[String], revs: &[&str], tips: &[&str]) -> Vec<OnRemote> {
    let command: Vec<&str> = ["rev-list"].iter().chain(revs).copied().collect();
    let left = ctx.call(repo, overrides, &command, ctx.timeout, false);
    let one = |tip: &str| match &left {
        Ok(o) if o.split(|&b| b == b'\n').any(|l| l.trim_ascii() == tip.as_bytes()) => OnRemote::No,
        Ok(_) => OnRemote::Yes,
        Err(_) => OnRemote::NotChecked,
    };
    tips.iter().map(|t| one(t)).collect()
}

/// Read one repo, as found by the walk.
pub fn read(ctx: &Ctx, found: &Found) -> Info {
    if !found.kind.readable() {
        let why = match &found.kind {
            Kind::BrokenFile(w) => format!("broken .git file: {}", crate::text::clean(w)),
            Kind::Unchecked(w) => format!("{}: {}", crate::discover::UNCHECKED, crate::text::clean(w)),
            Kind::NotOpened(off) => off.words().into(),
            _ => "broken .git: it has no HEAD".into(),
        };
        return Info::failed(Failure::new(why));
    }
    // Gone since the scan: not found, its folder still answering. Anything else is git's to say.
    if let Ok(None) = crate::walk::attributes(&found.path)
        && found.path.parent().is_some_and(|p| matches!(crate::walk::attributes(p), Ok(Some(_))))
    {
        let mut i = Info::failed(Failure::new("gone since the scan"));
        i.gone = true;
        return i;
    }
    // The command line: the repo held where git will run, and named by the walked paths from here
    // on; a repo that cannot be held is not opened.
    let held;
    let (ctx, found) = if ctx.reach == crate::walk::Reach::Here {
        match hold_found(ctx, found, &[]) {
            Ok(h) => {
                held = h;
                (&held.0, &held.1)
            }
            Err(off) => {
                let words = off.0.words();
                return Info { config: ConfigCheck { off: Some(off), ..ConfigCheck::default() }, ..Info::failed(Failure::new(words)) };
            }
        }
    } else {
        (ctx, found)
    };
    let config = check_config_in(found, ctx.home.as_deref(), ctx.reach);
    // The command line's reach: a repo whose files lead elsewhere is not looked at any further,
    // by VibeRepos or by git (nothing in its git folder is read).
    if let Some((off, _)) = &config.off {
        return Info { config: config.clone(), ..Info::failed(Failure::new(off.words())) };
    }
    // The include files the look read stay held while git runs.
    if let Some(h) = &ctx.held {
        h.hold_files(&config.included);
    }
    // A partial clone: an older git would fetch what a read lacks (through the programs its config
    // names); the command line also leaves one alone whose config names such a program at all.
    if config.promisor && ctx.git.parsed < (2, 44, 0) {
        let f = Failure::new("a partial clone: only git 2.44 or newer reads it without fetching from its remote; not read");
        return Info { config: ConfigCheck { refused: Some("needs_newer_git"), ..config }, ..Info::failed(f) };
    }
    if ctx.reach == crate::walk::Reach::Here && config.promisor && config.fetch_commands.iter().any(|c| matches!(c.as_str(), "remote.<name>.uploadpack" | "remote.<name>.vcs" | "core.sshCommand" | "core.gitProxy")) {
        return Info { config: ConfigCheck { refused: Some("promisor_program"), ..config }, ..Info::failed(Failure::new("not opened: a partial clone whose config names a program for fetching")) };
    }
    let bare = found.kind.bare();
    let mut info = Info::failed(Failure::new("not read"));
    info.config = config.clone();
    info.op = if bare {
        Ok(None)
    } else {
        found.gitdir.as_deref().map(crate::ops::in_progress).unwrap_or(Ok(None)).map_err(|e| Failure::new(format!("unknown: {}", crate::text::clean(&e))))
    };
    info.fetched = found.common.as_deref().map(|c| crate::ops::fetched_in(c, found.gitdir.as_deref(), false)).unwrap_or(Fetched::Never);
    if !bare {
        info.submodules = submodules_in(&found.path, ctx.reach);
        info.lfs = uses_lfs_in(found, ctx.reach);
    }
    if let Some(p) = &config.problem {
        let f = Failure { short: "repo config could not be checked: not read".into(), full: format!("VibeRepos reads a repo's own config before it runs git, to switch off programs it names. This one could not be read: {}. Git was not run.", crate::text::clean(p)) };
        let op = info.op.clone();
        info = Info { config, op, fetched: info.fetched, submodules: info.submodules, ..Info::failed(f) };
        return info;
    }
    let overrides = match filter_switches(ctx, &found.path, &config) {
        Ok(o) => o,
        Err(f) => {
            let op = info.op.clone();
            return Info { config, op, fetched: info.fetched, submodules: info.submodules, ..Info::failed(f) };
        }
    };
    let t = ctx.timeout;
    let path = &found.path;
    let mut unborn = false;
    // The command line's look ran past its caps in the working tree: the submodules
    // the index names are judged first (`ls-files --stage` reads the index only), then status is
    // told to leave untracked files alone, so it walks no folder the look did not see.
    let capped = ctx.reach == crate::walk::Reach::Here && config.capped && !bare;
    if capped {
        let listed = match ctx.call(path, &overrides, &["ls-files", "--stage", "-z"], t, false) {
            Ok(o) => o,
            Err(f) => return Info { config, ..Info::failed(f) },
        };
        if let Some((off, inside)) = here_gitlinks(found, &gitlinks(&listed), ctx.home.as_deref()) {
            let words = off.0.words();
            return Info { config: ConfigCheck { off: Some(off), inside, ..config }, ..Info::failed(Failure::new(words)) };
        }
    }
    if !bare {
        // Submodules' own work trees are their own rows: `dirty` keeps git from running status
        // inside them (their config is not this repo's), while a new commit there still shows.
        let status: Vec<&str> = STATUS.iter().map(|a| if capped && *a == "--untracked-files=normal" { "--untracked-files=no" } else { a }).collect();
        let command: Vec<&str> = status.into_iter().chain(["--"]).chain(KEEP_UNFILTERED).collect();
        let st = ctx.call(path, &overrides, &command, t, false);
        if let Err(f) = &st
            && is_dubious(&f.full)
        {
            let owner = crate::host::owner_of(path).unwrap_or_else(|| "another account".into());
            let d = Dubious { owner: owner.clone(), command: safe_directory_command(path) };
            let f = Failure { short: format!("Git refuses to read this repo: the folder is owned by {} (safe.directory)", crate::text::clean(&owner)), full: f.full.clone() };
            let op = info.op.clone();
            return Info { config, op, fetched: info.fetched, submodules: info.submodules, dubious: Some(d), ..Info::failed(f) };
        }
        info.status = st.and_then(|o| crate::status::parse(&o).map_err(Failure::new));
        unborn = info.status.as_ref().is_ok_and(|s| s.unborn());
        // Whether status left any tracked file out for its filter (one is enough to say so).
        let command: Vec<&str> = ["ls-files", "-z", "--"].into_iter().chain(FILTERED).collect();
        let o = ctx.output(path, &overrides, &command, t, false, 4096);
        info.filtered = o.ended == Ended::TooBig || (o.ok() && !o.stdout.is_empty());
    } else {
        info.status = Err(Failure::new(BARE));
    }
    info.branches = ctx.call(path, &overrides, &["for-each-ref", crate::refs::BRANCH_FORMAT, "refs/heads"], t, false).and_then(|o| crate::refs::parse_branches(&o).map_err(Failure::new));
    if let Err(f) = &info.branches
        && is_dubious(&f.full)
    {
        let owner = crate::host::owner_of(path).unwrap_or_else(|| "another account".into());
        let d = Dubious { owner: owner.clone(), command: safe_directory_command(path) };
        let f = Failure { short: format!("Git refuses to read this repo: the folder is owned by {} (safe.directory)", crate::text::clean(&owner)), full: f.full.clone() };
        return Info { config, dubious: Some(d), fetched: info.fetched, ..Info::failed(f) };
    }
    info.last = if unborn {
        Ok(None)
    } else {
        match ctx.call(path, &overrides, &["log", "-1", "-z", "--no-show-signature", "--no-mailmap", "--format=%H%x00%ct%x00%s"], t, false) {
            Ok(o) => crate::refs::parse_log(&o).map_err(Failure::new),
            // A bare repo or a branch with no commits says so on stderr.
            Err(f) if f.full.contains("does not have any commits yet") => Ok(None),
            Err(f) => Err(f),
        }
    };
    let listed = ctx.call(path, &overrides, &crate::fetch::REMOTES, t, false);
    info.remotes = listed.as_ref().map_err(Clone::clone).and_then(|o| crate::refs::parse_remotes(o).map_err(Failure::new));
    // Where neither an ahead count nor a missing upstream tells of commits not pushed: a branch
    // whose upstream was deleted, and a submodule on a detached HEAD, as git leaves it.
    if info.remotes.as_ref().is_ok_and(|r| !r.is_empty()) {
        if let Ok(bs) = &mut info.branches
            && bs.iter().any(|b| b.gone)
        {
            let tips: Vec<String> = bs.iter().map(|b| b.tip.clone()).collect();
            let on = on_remote(ctx, path, &overrides, &["--branches", "--not", "--remotes"], &tips.iter().map(String::as_str).collect::<Vec<_>>());
            for (b, on) in bs.iter_mut().zip(on).filter(|(b, _)| b.gone) {
                b.on_remote = on;
            }
        }
        if let Ok(crate::status::Status { head: crate::status::Head::Detached, oid: Some(oid), .. }) = &info.status
            && matches!(found.kind, Kind::Submodule { .. })
        {
            // A tag counts too (a submodule often sits on a release's), and so does a commit a
            // shallow clone was cut at: git got that one from the remote.
            info.head_on_remote = on_remote(ctx, path, &overrides, &["--max-count=1", "HEAD", "--not", "--remotes", "--tags"], &[oid])[0];
            let cut_at = |c: &Path| matches!(gitconfig::read_capped_in(&c.join("shallow"), gitconfig::MAX_FILE, ctx.reach), Ok(Some(s)) if s.split(|&b| b == b'\n').any(|l| l == oid.as_bytes()));
            if info.head_on_remote == OnRemote::No && found.common.as_deref().is_some_and(cut_at) {
                info.head_on_remote = OnRemote::Yes;
            }
        }
    }
    info.worktrees = if bare { Ok(Vec::new()) } else { ctx.call(path, &overrides, &["worktree", "list", "--porcelain", "-z"], t, false).and_then(|o| crate::refs::parse_worktrees(&o).map_err(Failure::new)) };
    // The command line: what `fetch` would make of the person's own rewrites, by the same
    // judgement (`fetch::opened_from`, on the same `git remote -v` listing: no second git start),
    // so `scan` says what `fetch` will do. Only for a repo with remotes the fetch
    // rule does not skip already.
    if ctx.reach == crate::walk::Reach::Here && info.remotes.as_ref().is_ok_and(|r| !r.is_empty()) && info.config.fetch_commands.is_empty() && info.config.fetch_settings.is_empty() {
        info.config.rewritten = listed.as_ref().ok().map_or(Err(crate::fetch::Unfetched::Rewritten), |o| crate::fetch::opened_from(ctx, o)).err();
    }
    info
}
