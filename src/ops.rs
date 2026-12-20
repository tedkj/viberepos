//! What git leaves in a repo's git folder while an operation is half done, and when the repo was
//! last fetched, read straight from the files (no git call). A file
//! that cannot be looked at is unknown, never "not there".

use std::path::Path;

/// An operation left half done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Rebasing,
    Am,
    Merging,
    CherryPicking,
    Reverting,
    Bisecting,
}

impl Op {
    /// The chip before the branch.
    pub fn chip(self) -> &'static str {
        match self {
            Op::Rebasing => "REBASING",
            Op::Am => "AM",
            Op::Merging => "MERGING",
            Op::CherryPicking => "CHERRY-PICKING",
            Op::Reverting => "REVERTING",
            Op::Bisecting => "BISECTING",
        }
    }
    /// In a sentence and the CSV.
    pub fn word(self) -> &'static str {
        match self {
            Op::Rebasing => "rebasing",
            Op::Am => "applying patches (am)",
            Op::Merging => "merging",
            Op::CherryPicking => "cherry-picking",
            Op::Reverting => "reverting",
            Op::Bisecting => "bisecting",
        }
    }
}

/// Which of git's marker files are there (the per-worktree git folder), as read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Markers {
    pub merge_head: bool,
    pub rebase_merge: bool,
    pub rebase_apply: bool,
    pub applying: bool,
    pub cherry_pick_head: bool,
    pub revert_head: bool,
    pub bisect_log: bool,
}

/// The operation the markers say, the one git's own prompt would name first: a rebase or am
/// over a merge or pick (they run inside one), bisect last (it can sit under any of them).
pub fn op_of(m: Markers) -> Option<Op> {
    if m.rebase_merge || (m.rebase_apply && !m.applying) {
        Some(Op::Rebasing)
    } else if m.rebase_apply && m.applying {
        Some(Op::Am)
    } else if m.merge_head {
        Some(Op::Merging)
    } else if m.cherry_pick_head {
        Some(Op::CherryPicking)
    } else if m.revert_head {
        Some(Op::Reverting)
    } else if m.bisect_log {
        Some(Op::Bisecting)
    } else {
        None
    }
}

/// Whether `name` is in `dir`: Err with the words when it cannot be told.
fn present(dir: &Path, name: &str) -> Result<bool, String> {
    match crate::walk::attributes(&dir.join(name)) {
        Ok(a) => Ok(a.is_some()),
        Err(e) => Err(format!("{}: {}", name, crate::walk::error_text(e))),
    }
}

/// The operation in progress in `gitdir` (a worktree's own git folder), or why it is unknown.
pub fn in_progress(gitdir: &Path) -> Result<Option<Op>, String> {
    let m = Markers {
        merge_head: present(gitdir, "MERGE_HEAD")?,
        rebase_merge: present(gitdir, "rebase-merge")?,
        rebase_apply: present(gitdir, "rebase-apply")?,
        applying: present(&gitdir.join("rebase-apply"), "applying").unwrap_or(false),
        cherry_pick_head: present(gitdir, "CHERRY_PICK_HEAD")?,
        revert_head: present(gitdir, "REVERT_HEAD")?,
        bisect_log: present(gitdir, "BISECT_LOG")?,
    };
    Ok(op_of(m))
}

/// When the repo was last fetched: FETCH_HEAD's modified time (`fetched_in`). An empty
/// FETCH_HEAD is no fetch time on its own: git empties the file before it contacts a remote
/// (measured, git 2.53: also with one remote), so after a fetch that reached nobody (offline) the
/// file is new and empty, and its time would say every such repo was fetched just now. A fetch
/// that worked from a remote with nothing in it yet leaves it empty too: right after the window's
/// own fetch worked, its time is taken (`read::fetched_just_now`, `empty_is_time`) and kept for the
/// session while the file stays that one (`read::fetched_as_kept`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fetched {
    Never,
    /// Unix seconds.
    At(i64),
    Unknown(String),
}

/// Why an empty FETCH_HEAD gives no fetch time (`Fetched::Unknown`).
pub const EMPTY_FETCH_HEAD: &str = "FETCH_HEAD is empty: the last fetch brought nothing, or did not finish";

/// When a repo was last fetched, from its common git folder and its own (git keeps FETCH_HEAD in
/// the git folder of the worktree the fetch ran in, so a linked worktree's fetch lands in its
/// own): the newer time; with no time in either, unknown before never.
pub fn fetched_in(common: &Path, own: Option<&Path>, empty_is_time: bool) -> Fetched {
    let a = fetched_with(common, empty_is_time);
    let Some(own) = own.filter(|o| !o.as_os_str().eq_ignore_ascii_case(common.as_os_str())) else { return a };
    match (a, fetched_with(own, empty_is_time)) {
        (Fetched::At(x), Fetched::At(y)) => Fetched::At(x.max(y)),
        (Fetched::At(t), _) | (_, Fetched::At(t)) => Fetched::At(t),
        (Fetched::Unknown(w), _) | (_, Fetched::Unknown(w)) => Fetched::Unknown(w),
        _ => Fetched::Never,
    }
}

pub fn fetched(common: &Path) -> Fetched {
    fetched_with(common, false)
}

fn fetch_head(dir: &Path) -> std::io::Result<std::fs::Metadata> {
    std::fs::metadata(crate::host::path_from_wide(&crate::walk::long(&crate::walk::units(&dir.join("FETCH_HEAD")))))
}

/// The modified time of the newer of the FETCH_HEAD files `fetched_in` looks at, as finely as the
/// file system keeps it: a fetch that ran since, worked or not, rewrites the file and changes it.
pub fn fetch_head_modified(common: &Path, own: Option<&Path>) -> Option<std::time::SystemTime> {
    let t = |d: &Path| fetch_head(d).ok().and_then(|m| m.modified().ok());
    match (t(common), own.and_then(t)) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

fn fetched_with(common: &Path, empty_is_time: bool) -> Fetched {
    match fetch_head(common) {
        Ok(m) if m.len() == 0 && !empty_is_time => Fetched::Unknown(EMPTY_FETCH_HEAD.into()),
        Ok(m) => match m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()) {
            Some(d) => Fetched::At(d.as_secs() as i64),
            None => Fetched::Unknown("FETCH_HEAD's time could not be read".into()),
        },
        Err(e) if matches!(e.raw_os_error(), Some(2 | 3)) => Fetched::Never,
        Err(e) => Fetched::Unknown(format!("FETCH_HEAD: {}", crate::walk::error_words(&e))),
    }
}

/// The most lock files `locks` names, and the most folders under `refs` it lists.
pub const LOCKS_MAX: usize = 64;
pub const LOCK_FOLDERS_MAX: usize = 200;

/// The lock files git leaves while it works, or behind it when it is killed (`index.lock`,
/// `packed-refs.lock`, `shallow.lock`, `refs/remotes/origin/main.lock` ...): every file named
/// `*.lock` at the top of the repo's git folder and its common git folder, and under `refs` (at
/// most `LOCK_FOLDERS_MAX` folders, no link followed), as git names them (`/`), each once, at most
/// `LOCKS_MAX`; and whether there were more. Read only, by listings: nothing is opened, let alone
/// removed (a lock can belong to a git that still runs).
pub fn locks(gitdir: Option<&Path>, common: Option<&Path>) -> (Vec<String>, bool) {
    let mut out: Vec<String> = Vec::new();
    let mut more = false;
    let mut add = |name: String, out: &mut Vec<String>| {
        if out.contains(&name) {
            return;
        }
        if out.len() >= LOCKS_MAX {
            more = true;
        } else {
            out.push(name);
        }
    };
    let list = |dir: &Path| crate::walk::list(&crate::walk::long(&crate::walk::units(dir)), &crate::walk::Mode::new(0)).items;
    let is_lock = |i: &crate::walk::Item| !i.dir() && !i.link() && String::from_utf16_lossy(&i.name).to_ascii_lowercase().ends_with(".lock");
    for dir in [gitdir, common].into_iter().flatten() {
        for i in list(dir).iter().filter(|i| is_lock(i)) {
            add(crate::text::clean_max(&String::from_utf16_lossy(&i.name), 200), &mut out);
        }
    }
    if let Some(c) = common {
        let mut queue = std::collections::VecDeque::from([(c.join("refs"), "refs".to_string())]);
        let mut seen = 0;
        while let Some((d, rel)) = queue.pop_front() {
            seen += 1;
            if seen > LOCK_FOLDERS_MAX {
                more = true;
                break;
            }
            for i in list(&d) {
                let name = String::from_utf16_lossy(&i.name);
                if i.dir() && !i.link() {
                    queue.push_back((d.join(crate::host::path_from_wide(&i.name)), format!("{rel}/{name}")));
                } else if is_lock(&i) {
                    add(crate::text::clean_max(&format!("{rel}/{name}"), 200), &mut out);
                }
            }
        }
    }
    (out, more)
}
