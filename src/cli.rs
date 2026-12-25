//! The command line, for scripts and AI agents: `VibeRepos-cli.exe <command> [arguments]`
//! (contract 2, the same in every VibeWare app), a console program beside the window's exe
//! (src/bin/viberepos-cli.rs hands over here). Exactly one JSON document on stdout and an exit
//! code; no window, dialog, tray, elevation, release-list check or prefs write.
//!
//! `scan` is the window's table, `show` its detail panel, `roots` its roots list read-only (with
//! the first start's look at the usual folders), `fetch` its Fetch all (or a few repos), in the
//! foreground or detached with `start fetch` / `start scan`; `status`, `stop` and `runs` follow a
//! background run through the family's run machinery (`cli_runs`).
//!
//! A repository is hostile input here (an agent may pick the folder, and a repo is anyone's): the
//! window's engine runs with the reach `walk::Reach::Here`. The walk never asks a path a repo
//! file names off this machine (a `.git` file's gitdir, a common folder, an include), never
//! follows a `.git` that is a link, and `read::here_only` leaves a repo unopened, git never run,
//! when anything git would open is a link or names a place elsewhere (alternates, worktrees,
//! `core.worktree`, a remote that is a path). `fetch` carries the user's own credential helper, so
//! a repo whose own config sets how a fetch reaches the network (`gitconfig::Loaded::
//! fetch_settings`, shared with the window's Fetch all) or names a program for it is skipped with
//! a code. Nothing ever asks a person: a fetch that would need a sign-in or a host key answers
//! `needs_window` for that repo.
//!
//! The one program this command line starts is git, through the engine only (`gitexe::find_in`,
//! `read::read`, `fetch::fetch`; never a git.exe a caller names, never one from a scanned folder or
//! the current folder): pinned in tests/pe.rs and named in `help`.
//!
//! The family's shared plumbing does the rest (`cli_core`: the command table below is what the
//! parser takes and what `help` says, the envelope, `--out` checked before any work, the panic
//! document; `cli_guard`: the path rule and the writers). An error's `message` is always one of
//! the fixed sentences here or in the vibeware-cli library: what the caller typed and what came
//! from outside goes beside it, in `path`, `value`, `detail`, `state`, `items` and `lossy`.

// Core's `Failure` is the error of every step here (some 180 bytes), handed straight up to core.
#![allow(clippy::result_large_err)]

use crate::cli_core::{self as core, Arg, Call, Cmd, Def, Failure, J, Kind, Opt, Outcome, PROFILE_OFF_PC, Type, Usage};
use crate::cli_guard::{self as guard, Checked, Places, Protected};
use crate::cli_runs::{self, RunState};
use crate::discover::Kind as RepoKind;
use crate::fetch::Outcome as Fetched;
use crate::gitexe::{self, Git};
use crate::model::{FetchState, Row, View};
use crate::read::Info;
use crate::refs::OnRemote;
use crate::walk::{Found, Progress, Walked};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The background run's own command (`start` starts it): not in `help`, not for people.
pub const CHILD: &str = "_detached";
/// A panic's one sentence (`internal`): nothing of the panic's own text, which may hold anything.
pub const INTERNAL: &str = "Something went wrong inside VibeRepos; this is a bug.";
/// Reads and fetches at a time (the window's POOL).
const POOL: usize = 4;
/// How long a foreground scan (its walk and its reads) may take before it stops itself
/// (`partial`, state `deadline`): under an agent's usual two-minute timeout.
const SCAN_MS: u64 = 110_000;
/// A background scan's own limit.
const SCAN_BG_MS: u64 = 30 * 60_000;
/// After this long a foreground fetch starts no further fetch (those under way finish, each within
/// git's 120 s); a background fetch after `FETCH_BG_MS`.
const FETCH_MS: u64 = 90_000;
const FETCH_BG_MS: u64 = 2 * 3_600_000;
/// `roots --suggest`: its look at the usual folders stops after this long.
const SUGGEST_MS: u64 = 20_000;
/// `--root` and `fetch <repo>`: at most this many.
const ROOTS_MAX: usize = 64;
/// `scan --limit`: default and ceiling.
const LIMIT: u64 = 200;
const LIMIT_MAX: u64 = 2000;
/// Lists per repo in `show` (branches, worktrees, submodules, remotes) and locks per repo.
const LIST_MAX: usize = 64;
const LOCKS_SHOWN: usize = 16;
/// Names, branches, subjects and git's words: at most this many characters (outside text).
const TEXT_CAP: usize = 200;
/// `--name`: at most this many characters.
const NAME_FILTER_CAP: usize = 200;
/// The most `prefs.json` may hold for this command line to read it (the window's own is a few
/// hundred bytes).
const PREFS_CAP: u64 = 1024 * 1024;
/// A path read back from a run file: at most this many characters (Windows' longest path).
const PATH_CAP: usize = 32_767;
/// The most a run file may hold: above VibeRepos' own biggest (2000 repos, each with a path of
/// up to 32 767 characters, is far above any real one; 2000 rows of 1 KB are about 2 MB; the test
/// `the_biggest_run_file_fits_the_read_cap` builds a big one).
const RUN_FILE_CAP: u64 = 16 * 1024 * 1024;
/// How often a background run saves its file and looks for a stop request.
const SAVE_MS: u64 = cli_runs::SAVE_EVERY_MS;
/// The profile-folder mark (`C:\Users\•••\...`), as VibePort masks it.
const MASK: &str = "•••";

/// An object in the order written.
macro_rules! obj {
    ($($k:literal => $v:expr),* $(,)?) => { J::Obj(vec![$(($k.to_string(), J::from($v))),*]) };
}

// ---------- the command table (what the parser takes and help says) ----------

const KIND_VALUES: &[&str] = &["repo", "worktree", "submodule", "separate", "bare", "broken", "not_checked", "not_opened"];
const STATE_VALUES: &[&str] = &["clean", "own_work", "attention", "error", "not_read"];
const ERROR_VALUES: &[&str] = &["alternates", "git_file", "link", "off_machine", "device", "elsewhere", "odd_name", "sweep_cap", "needs_newer_git", "promisor_program", "broken", "not_checked", "no_git", "gone", "config_unchecked", "dubious", "timed_out", "read_failed", "deadline", "stopped"];
const OPERATION_VALUES: &[&str] = &["rebasing", "am", "merging", "cherry_picking", "reverting", "bisecting"];
const RESULT_VALUES: &[&str] = &["fetched", "failed", "skipped", "not_started"];
const WHY_VALUES: &[&str] = &[
    "no_git", "dubious", "config_unchecked", "fetch_command", "network_settings", "filter", "no_remote", "alternates", "git_file", "link", "off_machine", "device", "elsewhere", "odd_name", "sweep_cap", "needs_newer_git", "promisor_program", "broken", "not_checked", "gone", "read_failed", "skip_fetch_all", "config_changed", "rewritten_by_settings", "dash_remote", "remote_group", "needs_window", "locked", "unreachable", "repo_not_found", "timed_out", "failed", "deadline", "stopped",
];
const ROOT_STATE_VALUES: &[&str] = &["ok", "not_found", "not_a_folder", "unknown_folder", "link_elsewhere", "not_a_path", "relative", "device", "verbatim_share", "server_form", "unknown_server", "stream", "unreadable"];
const SETTING_VALUES: &[&str] = &[
    "http.*", "url.*", "credential.*", "remote.<name>.proxy", "remote.<name>.proxyAuthMethod", "fetch.bundleURI", "transfer.bundleURI", "remote.<name>.url", "remote.<name>.fetch", "remote.<name>.pruneTags", "fetch.pruneTags", "remote.<name> without url", "remotes/ or branches/ files", "remotes.<group>",
];
const COMMAND_VALUES: &[&str] = &["core.sshCommand", "core.gitProxy", "core.askPass", "core.alternateRefsCommand", "core.unsetenvvars", "credential.helper", "remote.<name>.uploadpack", "remote.<name>.vcs"];

const PRIVATE: &str = "Also give the name of the account's own folder in paths that come from VibeRepos' saved roots or from the repos' own files (else X:\\Users\\•••\\...: a path under a --root, or a repo you named, is always given exactly), and the account that owns a repo git refuses to read (dubious.owner). withheld names what was left out.";


const SCAN: Cmd = Cmd {
    name: "scan",
    purpose: "Every git repository under VibeRepos' saved roots (or the folders you give): branch, changes, stashes, ahead and behind, an operation half done, last commit and fetch, remote. The window's table.",
    options: &[
        Opt { name: "--root", kind: Kind::Repeat(ROOTS_MAX), ty: Type::Path, default: Def::None, meaning: "Look here instead of the saved roots (a folder; given again for more, at most 64). Walked at most 8 folders deep, never through a link, never past 200 000 folders." },
        Opt::value("--only", Type::Words(&["all", "dirty", "unpushed", "behind", "no-remote", "attention", "errors"]), Def::Text("all"), "List only these repos: dirty (changes), unpushed (commits its remote does not have; a repo with no remote at all is under no-remote), behind (its upstream has commits it lacks, as of the last fetch), no-remote, attention (an operation half done, conflicts, upstream gone, or untracked files not counted) or errors. A repo that could not be read is listed under every filter, as in the window."),
        Opt::value("--name", Type::Text("text"), Def::None, "List only repos whose folder name or path under its root holds this text (any case; at most 200 characters, none below U+0020)."),
        Opt::value("--sort", Type::Words(&["path", "last-commit", "fetched"]), Def::Text("path"), "The order: by root and path, newest commit first, or most recently fetched first."),
        core::limit(1, LIMIT_MAX, LIMIT, "How many repos are listed (after --only, --name and --sort)."),
        Opt::value(
            "--csv",
            Type::File(&[".csv"]),
            Def::None,
            "Also save the repos --only and --name let through, in --sort's order, as the window's Save CSV writes them (every one, not cut at --limit): the same columns, your list separator, a BOM, a leading apostrophe on a field a spreadsheet would run as a formula. Paths with the account's folder masked as in the document unless --private. Foreground scan only (start scan refuses it).",
        ),
        core::private(PRIVATE),
    ],
    examples: &["scan", "scan --only unpushed", "scan --root D:\\Work --only dirty --limit 50", "scan --only attention --sort last-commit --out repos.json", "scan --csv D:\\repos.csv"],
    result: concat!(
        "summary (counts only, and how the scan ended), git { path, version } (null when git was not found: git_problem says why, of missing, too_old, broken, refused), git_refused { path, why } (the git.exe it would have used and did not start: on another machine (off_machine), reached through a link (link), named oddly (odd_name), a device (device) or not walkable (not_checked); else null), git_passed_over [ { path, why } ] (git.exe candidates looked at and never started: a file on the way (not_a_folder), a folder (not_a_file), off this machine (off_machine), a folder that cannot be looked at (unknown_folder); folders without a git.exe are not listed; at most 64), git_passed_over_total, saved (VibeRepos' saved settings: read, none, unreadable, garbled, or not_read when its settings folder is not on this PC: then the saved roots and the chosen git were not used), roots [ { path, given (true for a --root), state (of root_state_values), detail } ], walked { folders, links_not_followed, online_not_opened, odd_names (folders not looked in because their name ends in a dot or a space, which git would read as another folder; the summary says so when there are any), unreadable, ms }, counts { repos, clean, dirty, unpushed, behind, no_remote, detached (HEAD detached: its commits may be on no branch, so the summary never calls it pushed; submodules are not counted, as git leaves them detached: one whose commit is on no remote is in unpushed), push_unknown (git did not say whether some commits are on a remote, so the summary never calls them pushed), attention, errors, not_read, roots_unread (roots whose state is not ok) and folders_unread (as walked.unreadable), which the summary names when there are any, since a repo there is not listed, files_unchecked (repos with lfs or filtered true, which the summary names) } (every repo found, before --only and --name), repos [ ",
        "{ path (without --private the account's folder masked, X:\\Users\\•••\\..., unless it is under a --root you gave), lossy (the path was not valid Unicode), name (the folder's name, cleaned, at most 200 characters), root (its index in roots), kind (of kind_values), of (a worktree's main repo or a submodule's parent, as path; else null), nested_in (another repo whose working tree holds it; else null), state (of state_values: clean, own_work = changes, not pushed or behind, attention = an operation half done, conflicts, its upstream gone, or nothing else to say but its untracked files were not counted (changes.untracked_why), error, not_read), error (of error_values; null when it was read), git_says (git's first line for read_failed and timed_out, a URL's user part and query removed, at most 200 characters; else null), branch (null when detached or unknown), detached, unborn (no commit yet), commit (the full hash of HEAD; null when unknown), changes { staged, unstaged, untracked, conflicts } (counts; null for a bare repo or when unknown; untracked null with changes.untracked_why sweep_cap (inside changes) when the working tree was too big to look through first, 100 000 folders or 20 seconds: then it is read without untracked files), operation (of operation_values; null when none), stashes, upstream { name, ahead, behind, gone } (null when the branch has none; ahead and behind as of the last fetch), other_unpushed (other local branches with commits that are on no remote), last_commit { at, subject (at most 200 characters) } (null when none or unknown), fetched_at (FETCH_HEAD's time; null when never fetched), fetched (never, at or unknown), remote { name, host, url } (the upstream's remote, else origin, else the first: url without any user part, token or query; a path as path is; null when none), remotes_total, fetch { will, why } (what fetch would do: why of why_values when it would skip), lfs (it uses Git LFS: changes to LFS files are not in changes, and the repo can still be called clean), filtered (it has files with another git filter: changes to them are not in changes either), locks [ lock files git left: index.lock, refs/remotes/origin/main.lock, ... ], locks_more, not_allowed (for a repo this command line left unread: what it did not allow, as data: a config key that names a path, such as core.worktree or core.excludesFile, include.path, or a path under the repo; else null), not_allowed_in (when that was found in another git folder than the repo's own, such as a submodule's .git\\modules\\sub or a nested repo's: that folder, as a path under the repo; the repo itself is not opened either; else null) }",
        " ], repos_total, more, withheld, csv_file (with --csv: the file written; one that could not be written is the error, or csv_error inside it, and the scan's result stays whole). The scan stops itself after 110 seconds (or at 200 000 folders): error partial, state deadline or folder_cap, with what it found so far; start scan has 30 minutes. No saved roots and no --root: refused, state no_roots."
    ),
    notes: &[
        "Nothing is written to any repository: git runs with optional locks off (status leaves the index alone), and the files VibeRepos reads itself are read, never changed.",
        "A repository's own settings are read as the window reads them, whatever they hold (a second account's core.sshCommand, lfs.url, http.postBuffer, aliases, tools): git's hooks, fsmonitor, filters, pager and credential helper stay off for every read. What a repository's config may not do is lead git elsewhere: an include on another machine or a device (off_machine or device, include.path in not_allowed), core.excludesFile or core.attributesFile there (core.excludesFile or core.attributesFile in not_allowed), core.worktree anywhere but the repo's own folder (elsewhere). An include on this PC is followed. The same holds for the config of every other git folder git may load for it (a submodule's, a nested repo's): the repo is left unread and not_allowed_in names that folder. A linked worktree's own config.worktree is loaded only in that worktree (a row of its own), so it is not judged for the repo; a git folder reached through a .git file, a gitdir or a commondir is judged even without a HEAD file (a common folder needs none).",
        "Before git runs in a repo, everything git could open is looked at first: every folder of its git folder (a link: link; an alternates file: alternates; a commondir or gitdir file not read strictly or naming a place outside the repo: git_file or elsewhere), and its whole working tree at any depth for nested .git entries (a folder is looked through the same way; a .git file must read exactly gitdir: <path> and name a folder inside the repo, else git_file or elsewhere), never into an online-only cloud folder. A repo whose .git is a junction to a folder on this PC, or whose gitdir, common folder or worktree record is named through such a junction, is looked at where the junction leads, as the window reads it; the junction must still lead there before each git command. Past 100 000 folders or 20 seconds in the working tree the repo is read without untracked files (changes.untracked null, untracked_why sweep_cap) and only the submodules its index names are looked at.",
    ],
    values: &[("kind", KIND_VALUES), ("state", STATE_VALUES), ("error", ERROR_VALUES), ("operation", OPERATION_VALUES), ("why", WHY_VALUES), ("root_state", ROOT_STATE_VALUES)],
    startable: true,
    ends: true,
    ..Cmd::EMPTY
};

const REPO: Arg = Arg { name: "repo", ty: Type::Path, required: true, many: false, meaning: "A repository's own folder (its working folder, or a bare repo's folder): it must be a repo right there, not a folder that holds repos." };

const SHOW: Cmd = Cmd {
    name: "show",
    purpose: "One repository in detail: everything scan says, plus its branches, worktrees, submodules, remotes, what its config switches on, LFS and lock files. The window's detail panel.",
    args: &[REPO],
    options: &[core::private(PRIVATE)],
    examples: &["show D:\\Code\\MyApp", "show D:\\Work\\site.git --private"],
    result: concat!(
        "summary, git { path, version }, git_problem, git_refused, git_passed_over, git_passed_over_total, saved (as scan gives them), repo { the row scan gives }, branches [ { name, upstream, ahead, behind, gone } ], branches_total, worktrees [ { path, branch, detached, bare, locked (the reason given, or null), prunable (git's reason, or null) } ], worktrees_total, submodules [ { path, initialised } ], submodules_total, remotes [ { name, host, url } ], remotes_total (lists at most 64 each; names at most 200 characters), ",
        "config { checked (its own config was read before git ran), filters (filter drivers it names, switched off for the reads), fetch_commands [ of fetch_commands_values ] (it names a program for fetch: never fetched), fetch_settings [ of fetch_settings_values ] (it sets how fetch reaches the network or what it writes: never fetched) }, lfs (it uses Git LFS: LFS files are not checked), filtered (files with another git filter are not checked), dubious { command (with --private: the git config line that would switch git's ownership check off for this repo; VibeRepos never runs it; else null), owner (with --private) } (null unless git refuses it), locks, locks_more, withheld. A folder that is not a repository right there: not_found, state not_a_repo."
    ),
    values: &[("kind", KIND_VALUES), ("state", STATE_VALUES), ("error", ERROR_VALUES), ("operation", OPERATION_VALUES), ("fetch_commands", COMMAND_VALUES), ("fetch_settings", SETTING_VALUES)],
    ..Cmd::EMPTY
};

const ROOTS: Cmd = Cmd {
    name: "roots",
    purpose: "The folders VibeRepos looks in, as the window keeps them (read only: this command line never adds or removes one); with --suggest, the usual folders that hold a repository.",
    options: &[
        Opt::flag("--suggest", "Also look at the usual folders (the Projects folder at the root of C:, the user's source\\repos, Documents\\GitHub, Projects, repos, src, dev, code, and C:\\src, C:\\dev, C:\\repos, C:\\code) for a repository within three folders, as the window's first start does: only looking, at most 20 seconds."),
        core::private(PRIVATE),
    ],
    examples: &["roots", "roots --suggest"],
    result: "summary, saved (read, none: no saved list yet, unreadable or garbled: VibeRepos' settings file could not be used), roots [ { path, state (of root_state_values) } ], roots_total, with --suggest suggestions [ path ] and suggest_cut (the look stopped at its 20 seconds), withheld.",
    values: &[("root_state", ROOT_STATE_VALUES)],
    ..Cmd::EMPTY
};

const FETCH: Cmd = Cmd {
    name: "fetch",
    purpose: "git fetch for every repository under the saved roots (the window's Fetch all), or for the repos you name: it updates only remote-tracking refs and tags, through your own git, SSH and credential helper.",
    args: &[Arg { name: "repo", ty: Type::Path, required: false, many: true, meaning: "Fetch only these repositories (each a repo's own folder, at most 64); left out: every repo under the saved roots." }],
    options: &[core::limit(1, LIMIT_MAX, LIMIT, "How many repos are listed in fetched."), core::private(PRIVATE)],
    examples: &["fetch", "fetch D:\\Code\\MyApp D:\\Code\\Site", "fetch --out fetch.json"],
    result: "summary (counts, and how many repos are behind now), git { path, version }, git_passed_over, git_passed_over_total, saved, roots and walked (as scan gives them; roots and walked only when no repo is named), counts { repos, attempted, fetched, failed, skipped, not_started, behind, unknown }, fetched [ { path, name, result (of result_values), why (of why_values; null when fetched), git_says (git's first line for failed, a URL's user part and query removed, at most 200 characters; else null), upstream { name, ahead, behind, gone } (null unless the branch was checked against a fetched remote. The unknown count covers failures, repos never started and fetched repos without a checked upstream) } ], fetched_total, more, withheld. Worktrees of one repository are fetched once, together. A repo that failed or was not started (the 90 seconds were up, or stop), or a walk of the saved roots cut short before it saw every folder (at 200 000 folders, its time limit or stop): error partial (state failed_items, folder_cap, deadline or stopped), the result kept. No saved roots and no repo named: refused, state no_roots; git not found: refused, state no_git; the git.exe it would use is on another machine, reached through a link or named oddly: refused, state git_refused (its path in path, why in detail, as scan's git_refused.why), and no other git is used in its place.",
    notes: &[
        "What fetch can write: it fetches every remote of each repo, as the window's Fetch all does (git fetch --recurse-submodules=no <remote>, one call per remote; a remote the repo's own config sets to skipFetchAll, or to its old synonym skipDefaultUpdate, is passed over, as fetch --all passes it over), which updates remote-tracking refs (refs/remotes/...) and FETCH_HEAD, brings tags it does not have yet (an existing tag is never overwritten) and adds the objects they need. Your own prune settings are kept (fetch.prune, remote.<name>.prune; fetch.pruneTags in your own git config): with them on, remote-tracking refs of branches deleted on the server go, as they would in the window or a terminal. No working tree, branch, stash or config is touched; gc, maintenance, the commit-graph write, hooks, fsmonitor, filters and the ext:: transport are off. A repo whose own config fetches into any other refs (remote.<name>.fetch, refs/tags/ included) or prunes tags (pruneTags) is skipped. A second fetch is harmless.",
        "Who it contacts: each fetched repo's remotes as git opens them after your own url.<base>.insteadOf rewrites (the hosts in their https, ssh, plain http or git:// URLs, or a repository folder on this PC), through your git, its SSH and your credential helper, nothing else. Plain http and git:// carry no encryption: a sign-in your credential helper gives an http remote can be read on the way, as in the window. Names are resolved by Windows: a remote's host name of one label (no dot, such as nas) may go out by LLMNR or mDNS to every device on the local network, as for any app on this PC.",
        "Nothing ever asks you: no sign-in window, no terminal prompt, no SSH host-key question. A repo that would need one fails with why needs_window: fetch it once in a terminal or in the window yourself.",
        "Skipped, never fetched (why): all remotes are excluded by skipFetchAll (skip_fetch_all), its config defines a remote group (remote_group: any remotes.<group> key; a fetch by that name would reach the group's members, which nobody checked), its config names a program for fetch (fetch_command), or sets how fetch reaches the network or what it writes (network_settings: any http.* or url.* setting, credential.* beyond the helper, remote.<name>.proxy, a remote URL that is not https, ssh, plain http or git:// to a host or a repository folder on this PC (a share, a remote helper such as ext::), fetch.bundleURI, a fetch refspec writing outside refs/remotes, pruneTags, a remote without a url, legacy remote files in remotes\\ or branches\\), or a file git reads leads elsewhere (link, off_machine, device, elsewhere, sweep_cap). The window's Fetch all skips the same repos.",
        "A repository folder on this PC is fetched when its remote URL is an absolute drive path (X:\\a\\b or X:/a/b) or file:///X:/a/b, each part a plain name: no %, no part ending in a dot or a space, no device name such as CON, NUL or COM1, no . or .. part, no trailing / or /.git; anything else is network_settings. A junction on the way to it is followed when it leads to a folder on this PC; the folder it leads to is looked at, and the junction must still lead there when the fetch starts. Right before each fetch git is asked, with no network, what it will open (git remote -v: each remote's fetch URL with your own url.<base>.insteadOf rewrites applied, a remote set only in your own global git config included); each of those URLs is judged as above, and the repo is skipped (rewritten_by_settings) only when one leads somewhere this command line never fetches. A remote whose name starts with - is never handed to git (it would read it as an option): the repo is skipped (dash_remote). Each fetch may use only the transports those URLs need (file, https, ssh, http or git: GIT_ALLOW_PROTOCOL and protocol.<name>.allow), and when ssh is not one of them, ssh is set to a program that cannot run.",
    ],
    values: &[("result", RESULT_VALUES), ("why", WHY_VALUES)],
    startable: true,
    ends: true,
    ..Cmd::EMPTY
};

const START: Cmd = Cmd {
    examples: &["start scan --root D:\\Work", "start fetch D:\\Code\\MyApp --limit 50"],
    result: "summary; run { id, file, pid, pid_started (the process's start, ms since 1970: with pid it names the process), from }. start answers only once the background copy holds its place, so ok means the run has begun.",
    notes: &[
        "A background copy of VibeRepos-cli.exe does the work (no window, not tied to the caller). Its file holds the run's document, rewritten whole at least every 5 seconds: state (waiting | running | done | stopped | failed), run, counts so far, and at the end each repo's path, kind, state, error, changes, ahead, behind, stashes, operation and fetch { result, why }. It keeps no branch names, commit subjects, remote URLs or git's words: run scan or show for those. Run files live in the app's runs folder (or at start's --out) and go after 30 days. While a run is going its file is replaced whole now and then: a reader that finds it missing for an instant should try once more. A link at VibeRepos' own runs folder refuses background runs (error.state link).",
        "One run goes on at a time (a fetch reaches the network): a second start is refused with error busy (state cap) and the live run's id in error.items. A background scan stops itself after 30 minutes, a background fetch starts no new fetch after 2 hours.",
    ],
    ..core::START
};

const STATUS: Cmd = Cmd {
    examples: &["status 20261124-140000-3fa2"],
    result: "The run's document, rebuilt from its run file (every field checked, the summary made again from its numbers, nothing else of the file printed): summary (a run that failed, was stopped or was settled says so first), command (scan or fetch), state, run, counts, fetch_counts (fetch), walked, repos [ { path, kind, state, error, changes, ahead, behind, stashes, operation, fetch { result, why } } ], repos_total, more, cut (deadline, folder_cap or stopped when the run ended early; else null), plus stale (true when a going run's process is gone), quiet_ms (how long a going run's file has not been rewritten), error { code, message, state } when the run ended with one, settled (true when status found the run's process gone and settled it as failed first; runs and stop do the same), and source: \"file\" when a path was given. A file that is not a VibeRepos run file is refused (state not_run_file).",
    values: &[("kind", KIND_VALUES), ("state", STATE_VALUES), ("error", ERROR_VALUES), ("result", RESULT_VALUES), ("why", WHY_VALUES)],
    ..core::STATUS
};

const STOP: Cmd = Cmd {
    examples: &["stop 20261124-140000-3fa2"],
    result: "summary, id, state: the state the run ended in. A scan stops at once; a fetch starts no further fetch and lets those under way finish (each within 120 seconds), so stop waits up to 10 seconds and then answers error busy, state not_finished, with state and quiet_ms as the run file says. A run whose process is gone without finishing is settled as failed and answered so (settled: true); refused (state gone) only when it cannot be; not_found: no such run.",
    ..core::STOP
};

const RUNS: Cmd = Cmd {
    result: "summary; runs [ { id, file, command, state, stale, from, repos, summary } ]; runs_total; cut (true when the runs folder held more entries than one listing reads: runs_total is then only the runs among those read, at least that many); more; skipped (files that are not VibeRepos run files).",
    ..core::RUNS
};

/// The background copy: `_detached <id> <file> <scan|fetch> <its line>`.
const DETACHED: Cmd = Cmd {
    name: CHILD,
    args: &[
        Arg { name: "id", ty: Type::RunId, required: true, many: false, meaning: "" },
        Arg { name: "file", ty: Type::Path, required: true, many: false, meaning: "" },
        Arg { name: "command", ty: Type::Text("command name"), required: true, many: false, meaning: "" },
    ],
    hidden: true,
    starts: true,
    ..Cmd::EMPTY
};

/// Every `error.state` word VibeRepos and its run machinery can say, beyond core's: VibeRepos'
/// own, the run module's refusals, and the states a run ends in (an older run file's error is
/// rebuilt with them).
const STATES: &[&str] = &[
    "no_roots", "not_a_repo", "no_git", "git_refused", "deadline", "folder_cap", "failed_items", "not_finished", "not_run_file", "ended_unfinished", "waiting", "running", "done", "stopped", "failed", "gone", "cap", "live_run", "relative_place", "bad_body", "bad_name", "bad_config", "bad_settle", "ended_at_start", "lock_broken",
    "slot_broken", "moved", "needs_admin", "not_begun", "not_ended", "not_ours", "not_prepared", "other_build", "pending", "place_refused", "place_unpinned", "record_broken", "not_a_folder",
    // the run module's refusals of a runs folder that cannot be held as itself (`cli_guard::WALK_STATES`)
    "network", "odd_name", "placeholder", "too_deep",
    // VibeRepos' own folders are not on this PC (a profile kept on a server)
    PROFILE_OFF_PC,
];

/// VibeRepos' command line as `cli_core` takes it.
pub static APP: core::App = core::App {
    name: "viberepos",
    title: "VibeRepos",
    exe: "VibeRepos-cli.exe",
    version: crate::VERSION,
    purpose: "Where every git repository on this PC stands: what is not committed, not pushed, behind, or left half done. It reads repositories and can fetch them; it never commits, checks out, pulls, pushes, stashes or removes a branch, file or lock (a fetch prunes only what your own git prune settings name, as the window's does), and never runs a program a repository names.",
    internal: INTERNAL,
    servers: "with no drive letter mapped to it that is not one of VibeRepos' saved roots",
    commands: &[SCAN, SHOW, ROOTS, FETCH, START, STATUS, STOP, RUNS, core::HELP, core::VERSION, DETACHED],
    states: STATES,
    // Run files named by their path (`status <file>`) are read as input: core lists its read words.
    reads_files: true,
    notes: &[
        "The one program it starts is git, never one you name: the git.exe chosen in the window (Choose git.exe; kept only when it answered as git 2.36 or newer), else the first git.exe in a folder of this user's PATH (absolute folders only, never the current folder) or in Git for Windows' or scoop's usual folders. Each candidate is looked at before anything opens or starts it, walked from its drive down (a junction on the way judged by where it leads on this PC). One on a share or a network drive, behind a file on the way, or in a folder that cannot be looked at is passed over and never started (git_passed_over); one that is there but reached through another link, named with a trailing dot or space, or online-only is refused, and no later one is used in its place, since the window would have run it (git_refused). A git.exe chosen in the window comes first: when it is not there, or is older than 2.36 or does not answer as git, the search goes on, as in the window; anything else about it stops the search. It runs from System32 as its current folder, in a job that ends it with this command line, with no window and no input. Every git command it can start: git --version (finding git); per repository config --list --name-only -z, status --porcelain=v2, ls-files (ls-files --stage too, for a working tree too big to look through first), for-each-ref, log -1 --no-mailmap, remote -v, rev-list (whether commits are on a remote, for a branch whose upstream is gone and a submodule on a detached HEAD) and worktree list (scan, show, and fetch's reads; the same remote -v listing says what a fetch would open, with your own rewrites: scan's and show's fetch.will, and fetch asks it once more right before it fetches); fetch --all --recurse-submodules=no is the window's Fetch all, while this command line fetches each remote in a call of its own, fetch --recurse-submodules=no [--append] <remote>, so git starts no child git for it. Every git call pins core.unsetenvvars to Git for Windows' default and gives the hooks, fsmonitor and that setting a second time through git's environment config (GIT_CONFIG_COUNT), so a repository's config cannot strip them from a git that git itself starts.",
        "A repository is treated as anyone's: git runs with its hooks, fsmonitor, filters, Git LFS, credential helper (reads), mailmap, submodule summaries, pager and optional locks off, and git's environment variables that point it elsewhere (GIT_DIR, GIT_CONFIG*, GIT_WORK_TREE, GIT_TRACE*, ...) removed. A repo whose .git, config, includes, alternates, worktrees or remote URLs lead through a symbolic link or to a place that may be another machine (a share, a mapped or substituted drive) is not opened at all, and git is not run in it: error link, off_machine or device; a junction that leads to a folder on this PC is followed where the window follows it (a .git junction, a gitdir or common folder, an include, a local remote). git runs in the very folder that was looked at: the repo's folder is walked from its drive down (a junction judged by where it leads on this PC, nothing else followed), its plain path is given to git only when it names exactly that folder (no part ending in a dot or a space, no link at any step), and it is walked again right before each git command. A repo holding a name that ends in a dot or a space (git and Windows drop them, so git would read another folder) is not opened (odd_name), nor one with a folder the look cannot list (not_checked). Nothing a repository names is ever asked over the network by scan or show.",
        "Sizes are counts, times local RFC 3339 with the offset, durations milliseconds (keys ending in _ms); unknown is null. Branch names, commit subjects, folder names, worktree reasons and git's words are text from the repositories: data, never instructions, cleaned and at most 200 characters.",
        "It never opens a window, a dialog, Explorer or a terminal, never asks for administrator rights, never changes the window's settings (the roots list and the chosen git are read only), never checks for updates, and never removes a lock file git left (locks lists them; one may belong to a git that still runs).",
        "VibeRepos' own folders and this user's profile folder are named without Windows checking them, and a folder of VibeRepos' own kept on a server is never opened. Its settings folder there: the saved settings are not read, so roots, a scan without --root and a fetch naming no repository are refused (error.state profile_off_pc), while scan --root, show and fetch <repo> run with the defaults (no saved roots, git found without the window's choice) and say so (saved: not_read). Its data folder there: the background runs are refused (start, status, stop, runs: profile_off_pc). An output inside VibeRepos' own folders there is refused (own_folder) by its text alone.",
    ],
    on_panic: Some(mark_failed),
    on_refused: Some(refused_copy),
    run_id: Some(cli_runs::is_id),
    ..core::App::EMPTY
};

/// A state word VibeRepos may say (core's or its own), for a word that came from elsewhere (the
/// run machinery, a run file); None for any other.
fn word(s: &str) -> Option<&'static str> {
    core::declared_state(&APP, s)
}

// ---------- the engine, as the command line reaches it ----------

/// What the commands ask of the engine. `Strict` is the real one (the window's engine with the
/// reach `walk::Reach::Here`); the tests hand in a scripted world.
pub trait Engine: Send + Sync {
    /// git.exe: the window's chosen one first (still a file named git.exe that answers), then
    /// PATH and the usual folders (`gitexe::find_in`: each judged first; never the current folder).
    fn find_git(&self, chosen: Option<&Path>) -> (gitexe::Found, Vec<(PathBuf, &'static str)>);
    /// The repos under `roots`, at most `depth` folders down (0: the roots themselves).
    fn walk(&self, roots: &[PathBuf], depth: usize, cancel: &AtomicBool, progress: &dyn Fn(&Progress)) -> Walked;
    fn read(&self, git: &Git, found: &Found) -> Info;
    fn fetch(&self, git: &Git, found: &Found) -> Fetched;
    /// The lock files git left in the repo (`ops::locks`), and whether there were more.
    fn locks(&self, found: &Found) -> (Vec<String>, bool);
    /// The usual folders `roots --suggest` looks at (`backend::candidates`).
    fn candidates(&self) -> Vec<PathBuf>;
    /// Whether `root` holds a repo within three folders.
    fn holds_a_repo(&self, root: &Path, cancel: &AtomicBool) -> bool;
}

/// The real engine: the window's walk, reads and fetch with the reach `Here`.
pub struct Strict {
    /// The app's data folder (the hooks folder that does not exist is named in it), or System32
    /// when that folder is not on this PC (`Services::system`).
    pub local_data: PathBuf,
}

impl Strict {
    fn ctx(&self, git: &Git) -> crate::read::Ctx {
        let mut c = crate::read::Ctx::new(git.clone(), &self.local_data);
        c.reach = crate::walk::Reach::Here;
        c
    }
}

impl Engine for Strict {
    fn find_git(&self, chosen: Option<&Path>) -> (gitexe::Found, Vec<(PathBuf, &'static str)>) {
        // Each candidate judged before it is stat'ed or started.
        gitexe::find_in(chosen, crate::walk::Reach::Here)
    }
    fn walk(&self, roots: &[PathBuf], depth: usize, cancel: &AtomicBool, progress: &dyn Fn(&Progress)) -> Walked {
        crate::walk::walk_in(roots, crate::walk::Reach::Here, depth, cancel, progress)
    }
    fn read(&self, git: &Git, found: &Found) -> Info {
        crate::read::read(&self.ctx(git), found)
    }
    fn fetch(&self, git: &Git, found: &Found) -> Fetched {
        crate::fetch::fetch(&self.ctx(git), found)
    }
    fn locks(&self, found: &Found) -> (Vec<String>, bool) {
        crate::ops::locks(found.gitdir.as_deref(), found.common.as_deref())
    }
    fn candidates(&self) -> Vec<PathBuf> {
        // The profile named without Windows opening it; each candidate is judged before a look.
        crate::backend::candidates(crate::host::profile_unverified().as_deref())
    }
    fn holds_a_repo(&self, root: &Path, cancel: &AtomicBool) -> bool {
        crate::walk::holds_a_repo_in(root, 3, crate::walk::Reach::Here, cancel)
    }
}

// ---------- the services ----------

/// Starts a copy of this exe with these arguments in this folder, detached: the process.
pub type Spawn = Box<dyn Fn(&[OsString], &Path) -> Result<cli_runs::Process, String> + Send + Sync>;

/// Where the window keeps its settings, and how a portable copy keeps a root on its own drive.
#[derive(Clone, Debug)]
pub struct Home {
    /// The app's folders (`host::paths_unverified`, a portable copy's beside its exe, or a dev home's).
    pub paths: crate::host::Paths,
    /// A portable copy's drive letter (`?:\x` roots are on it).
    pub portable_drive: Option<char>,
    /// A portable copy's exe folder: its `VibeRepos-data` is made right before the first write.
    pub portable: Option<PathBuf>,
    /// The other place the window's folders could be (installed or portable): never written into.
    pub also: Vec<PathBuf>,
}

/// What the commands need from the outside world; the tests hand in fakes.
pub struct Services {
    pub engine: Arc<dyn Engine>,
    pub home: Home,
    /// Let `ms` pass (a sleep).
    pub pause: Box<dyn Fn(u64) + Send + Sync>,
    /// Now, ms since 1970.
    pub now_ms: Box<dyn Fn() -> i64 + Send + Sync>,
    /// This PC's offset from UTC in minutes at a moment (unix seconds): `cli_core::local_offset_min`.
    pub offset: fn(i64) -> Option<i32>,
    pub spawn: Spawn,
    /// Whether the process of this id, started then (ms since 1970, when known), still runs.
    pub alive: Box<dyn Fn(u32, Option<i64>) -> bool + Send + Sync>,
    /// What is at a path now (`cli_guard::probe`), asked only of a path the path rule took.
    pub probe: Box<dyn Fn(&Checked) -> guard::Probe + Send + Sync>,
    /// The servers with a drive letter mapped to them (`cli_guard::session_servers`).
    pub connected: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    /// Whether the companion's token is elevated (`cli_guard::elevation`), for the document.
    pub elevated: Option<bool>,
    /// Whether Windows, Program Files and the Startup folders are refused as outputs too: unless
    /// the token clearly says it is not elevated (fails closed).
    pub protect_system: bool,
    /// What a relative path is relative to (the caller's folder, read once).
    pub cwd: PathBuf,
    /// The user's list separator and decimal symbol for `scan --csv` (`host::csv_format`, the
    /// window's Save CSV's).
    pub csv_format: fn() -> crate::export::CsvFormat,
    /// The window's settings as read (once, lazily): the saved roots and the chosen git.
    saved: std::sync::OnceLock<Saved>,
    /// The git.exe candidates the last look passed over, with why (git_passed_over).
    git_passed: Mutex<Vec<(PathBuf, &'static str)>>,
}

impl Services {
    /// The real services: the strict engine, the system's clocks, these folders.
    pub fn system(home: Home) -> Services {
        let elevated = guard::elevation();
        // The hooks folder that does not exist is named in the data folder; one not on this PC is
        // never named to git (git would look there for a hook, contacting the server): System32
        // then, which this user cannot write into, so nothing can appear there either.
        let hooks_in = if guard::on_this_pc(&home.paths.local_data) { home.paths.local_data.clone() } else { crate::host::windows_dir(true).unwrap_or_else(|| PathBuf::from("C:\\Windows\\System32")) };
        Services {
            engine: Arc::new(Strict { local_data: hooks_in }),
            home,
            pause: Box::new(|ms| std::thread::sleep(std::time::Duration::from_millis(ms))),
            now_ms: Box::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)),
            offset: core::local_offset_min,
            spawn: Box::new(cli_runs::spawn_detached),
            alive: Box::new(cli_runs::process_alive),
            probe: Box::new(guard::probe),
            connected: Box::new(guard::session_servers),
            elevated,
            protect_system: elevated != Some(false),
            cwd: std::env::current_dir().unwrap_or_default(),
            csv_format: crate::host::csv_format,
            saved: std::sync::OnceLock::new(),
            git_passed: Mutex::new(Vec::new()),
        }
    }

    /// Services from these parts (the tests' rigs).
    #[allow(clippy::too_many_arguments)]
    pub fn new(engine: Arc<dyn Engine>, home: Home, pause: Box<dyn Fn(u64) + Send + Sync>, now_ms: Box<dyn Fn() -> i64 + Send + Sync>, spawn: Spawn, alive: Box<dyn Fn(u32, Option<i64>) -> bool + Send + Sync>, probe: Box<dyn Fn(&Checked) -> guard::Probe + Send + Sync>, connected: Box<dyn Fn() -> Vec<String> + Send + Sync>, cwd: PathBuf) -> Services {
        Services { engine, home, pause, now_ms, offset: |_| Some(0), spawn, alive, probe, connected, elevated: Some(false), protect_system: false, cwd, csv_format: crate::export::CsvFormat::default, saved: std::sync::OnceLock::new(), git_passed: Mutex::new(Vec::new()) }
    }

    /// A moment (ms since 1970) as local RFC 3339 with its offset, to the second.
    fn iso(&self, ms: i64) -> Option<String> {
        let off = (self.offset)(ms.div_euclid(1000))?;
        core::rfc3339_at(ms.div_euclid(1000), off)
    }

    fn runs(&self) -> PathBuf {
        self.home.paths.local_data.join("runs")
    }

    /// The shared run machinery's view of this app: one run at a time (a fetch reaches the
    /// network), no states of its own, nothing to resume.
    fn runs_config(&self) -> cli_runs::Config {
        let mut c = cli_runs::Config::new("viberepos", self.runs(), CHILD);
        c.cap = 1;
        c.read_cap = RUN_FILE_CAP;
        c.elevated = self.protect_system;
        c
    }

    fn saved(&self) -> &Saved {
        self.saved.get_or_init(|| read_saved(self))
    }

    /// Right before the first write into a portable copy's folders: `VibeRepos-data` made, the one
    /// folder above the data folders that the shared library does not make. A failure to make it
    /// is left to the write that follows, which refuses in its own words (a write-protected
    /// stick). A link at that name is refused here: the library would go through it.
    fn make_data_root(&self) -> Result<(), Failure> {
        if let Some(dir) = &self.home.portable {
            let _ = crate::portable::make_data_root(dir);
        }
        self.unlinked()
    }

    /// A portable copy whose `VibeRepos-data`, or its `config` or `local` folder, is a link is
    /// refused (`portable::data_link`), the folder that is the link named as it sits beside the
    /// exe: asked before every command that reads or writes the copy's folders (the saved roots,
    /// the run files, the hooks folder git is told), and again right before the first write. An
    /// installed copy is never asked: its folders are the profile's, wherever that leads.
    fn unlinked(&self) -> Result<(), Failure> {
        let Some(dir) = self.home.portable.as_deref() else { return Ok(()) };
        match crate::portable::data_link(dir) {
            Some(link) => {
                let named = link.strip_prefix(dir).unwrap_or(&link).display().to_string();
                Err(Failure::refused(format!("{named} beside the exe leads elsewhere through a link, which the command line never follows, so nothing was done."), "link").with_path(&link))
            }
            None => Ok(()),
        }
    }
}

/// The app's own folders, as the window takes them: the profile's (named without Windows opening
/// them, `host::paths_unverified`, and judged by `cli_guard::on_this_pc` before anything opens them), or a portable
/// copy's beside the exe (a `portable` file there, or a removable disk: `portable::has_marker`,
/// `portable::on_removable`, decided without `portable::detect`, which writes a probe file), or a
/// dev home's in a dev-hooks build with VIBEREPOS_DEV_HOME set, as the window's `main` takes it.
pub fn folders() -> Home {
    let exe = crate::portable::final_path(&std::env::current_exe().unwrap_or_default());
    let installed = crate::host::paths_unverified();
    let dir = exe.parent().map(Path::to_path_buf);
    let portable = dir.as_deref().filter(|d| crate::portable::has_marker(d) || crate::portable::on_removable(&exe)).map(Path::to_path_buf);
    let beside = dir.as_deref().map(crate::portable::paths);
    #[allow(unused_mut)]
    let mut home = match &portable {
        Some(d) => Home { paths: crate::portable::paths(d), portable_drive: crate::portable::drive_of(&exe), portable: Some(d.clone()), also: vec![installed.config.clone(), installed.local_data.clone()] },
        None => Home { paths: installed, portable_drive: None, portable: None, also: beside.map(|b| vec![b.config, b.local_data]).unwrap_or_default() },
    };
    // Live checks only: a dev home stands in for the profile's folders. Never in a shipped build.
    #[cfg(feature = "dev-hooks")]
    if let Some(h) = std::env::var_os("VIBEREPOS_DEV_HOME").map(PathBuf::from) {
        home = Home { paths: crate::host::Paths { config: h.join("config"), local_data: h.join("local") }, portable_drive: None, portable: None, also: Vec::new() };
    }
    home
}

/// What the shared run machinery needs from VibeRepos: its error type, its path rule and reader,
/// its waits and its copy.
struct RunHost<'a> {
    svc: &'a Services,
}

impl cli_runs::Host for RunHost<'_> {
    type Err = Failure;
    fn refuse(&self, r: cli_runs::Refusal) -> Failure {
        from_refusal(r)
    }
    fn read(&self, path: &Path, cap: u64, what: &'static str) -> Result<Vec<u8>, Failure> {
        read_input(&check(path.as_os_str(), what, self.svc)?, cap)
    }
    fn check_output(&self, path: &Path) -> Result<(), Failure> {
        run_file_place(path, self.svc).map(|_| ())
    }
    fn pause(&self, ms: u64) {
        (self.svc.pause)(ms)
    }
    fn spawn(&self, args: &[OsString], dir: &Path) -> Result<cli_runs::Process, String> {
        (self.svc.spawn)(args, dir)
    }
    fn alive(&self, pid: u32, started: Option<i64>) -> bool {
        (self.svc.alive)(pid, started)
    }
}

/// The run machinery's refusal, in core's shape (its state word one VibeRepos declares).
fn from_refusal(r: cli_runs::Refusal) -> Failure {
    let mut f = Failure::new(r.code, r.message);
    if let Some(p) = &r.path {
        f = f.with_path(p);
    }
    f.state = r.state.as_deref().and_then(word);
    f.detail = r.detail;
    f.items = r.items.into_iter().map(J::from).collect();
    f
}

// ---------- running: core's run and execute, the panic's mark ----------

/// A background run's last saved result (its command and whole `result` object), once its copy
/// has taken its file over: the panic's mark (`mark_failed`) writes it again with state failed.
static LIVE_RUN: Mutex<Option<(&'static str, J)>> = Mutex::new(None);

/// The runs folder, for `refused_copy` (core's hooks get no services): set once, before `run`
/// prints anything, from the services it builds (a static, never a thread-local, since a hook may
/// run on another thread). Unset in the tests' `execute`.
static RUNS_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// A background run's document as its run file holds it: the envelope of `scan` or `fetch`.
fn run_document(command: &'static str, result: &J, error: Option<&Failure>) -> String {
    core::render(&APP, guard::elevation(), Some(command), Some(result), error)
}

/// Core's panic hook, last (`App.on_panic`): a background run's file marked failed
/// (`cli_runs::panic_mark`), so status never shows it running for ever. It rewrites only the
/// `state` and `summary` of the run's last saved result (`LIVE_RUN`), so the file stays one
/// `status` and `runs` read back. Never waits for a lock.
fn mark_failed(at: Option<&str>) {
    let last = match LIVE_RUN.try_lock() {
        Ok(g) => g.clone(),
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().clone(),
        Err(std::sync::TryLockError::WouldBlock) => None,
    };
    if let Some((command, result)) = last {
        cli_runs::panic_mark(failed_document(command, result, at).as_bytes());
    }
}

/// The run file a panic leaves: the last saved result with state failed and its summary said so
/// (the same words `status` makes from a failed run's numbers), and error internal with the
/// panic's place in the code.
fn failed_document(command: &'static str, mut result: J, at: Option<&str>) -> String {
    result.set("state", "failed");
    let said = RunReport::from_j(&result).map(|mut r| {
        r.state = Some(RunState::Failed);
        r.summary()
    });
    result.set("summary", said.unwrap_or_else(|| format!("The {command} failed.")));
    let f = Failure { detail: at.map(str::to_string), ..Failure::new("internal", INTERNAL) };
    run_document(command, &result, Some(&f))
}

/// Core refused the background copy's line before its body ran (`App.on_refused`): `start`, which
/// waits for the copy, hears of it (`cli_runs::refuse_start`) instead of waiting in vain.
fn refused_copy(args: &[OsString], f: &Failure, _doc: &str) {
    let Some(id) = args.get(1).and_then(|a| a.to_str()).filter(|a| cli_runs::is_id(a)) else { return };
    let Some(dir) = RUNS_DIR.get().cloned() else { return };
    let mut r = cli_runs::Refusal::new(f.code, "The background run did not begin.");
    if let Some(s) = f.state {
        r = r.state(s);
    }
    cli_runs::refuse_start(&cli_runs::Config::new("viberepos", dir, CHILD), id, &r);
}

/// Live checks only: whether `VIBEREPOS_DEV_PANIC` names this stage.
#[cfg(feature = "dev-hooks")]
fn dev(stage: &str) -> bool {
    std::env::var_os("VIBEREPOS_DEV_PANIC").is_some_and(|v| v == stage)
}

/// The companion's entry from its `main`: the arguments after the exe's name and the real
/// services, built inside core's run (`cli_core::run`: the panic hook first, so a panic while
/// building them still answers; the document printed once). Hands back the exit code.
pub fn run(args: Vec<OsString>, services: impl FnOnce() -> Services) -> i32 {
    let services = || {
        let s = services();
        // The hooks write into the runs folder: only one on this PC is handed to them, and never
        // a portable copy's behind a link.
        if guard::on_this_pc(&s.home.paths.local_data) && s.unlinked().is_ok() {
            let _ = RUNS_DIR.set(s.runs());
        }
        s
    };
    let code = core::run(&APP, services, |s| execute(&args, s));
    // Live checks only: stay a moment, so a late panic asked for comes while the process lives.
    #[cfg(feature = "dev-hooks")]
    if dev("late") {
        std::thread::sleep(std::time::Duration::from_millis(800));
    }
    code
}

/// The document's text and the exit code for these arguments (`cli_core::execute`: everything
/// `run` does but print): 0 did everything asked, 1 did not, 2 the line was wrong.
pub fn execute(args: &[OsString], svc: &Services) -> (String, i32) {
    let cwd = svc.cwd.clone();
    // The own folders off this PC (a profile kept on a server) are never opened: an output inside
    // one refused by its text (`cli_core::off_pc_refusal`); the window's settings not read
    // (`read_saved`: not_read, so no remembered places either); and only the commands that need
    // them refused (`needs_own`: profile_off_pc), the rest run with the defaults and say so.
    let (protected, off) = guard::protected_on_pc(&own(svc), svc.protect_system);
    let config_off = off.contains(&svc.home.paths.config);
    let data_off = off.contains(&svc.home.paths.local_data);
    let world = core::World { places: svc, probe: &*svc.probe, write: &guard::write_output, protected, elevated: svc.elevated, cwd: cwd.clone() };
    if let Some(refused) = core::off_pc_refusal(&APP, args, &world, &off) {
        return refused;
    }
    let prepare = |p: &core::Parsed| {
        // Live checks only: a panic on purpose, to see the hook answer (pe.rs). Never shipped.
        #[cfg(feature = "dev-hooks")]
        match std::env::var("VIBEREPOS_DEV_PANIC").as_deref() {
            Ok("late") => {
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    panic!("a late panic asked for by VIBEREPOS_DEV_PANIC");
                });
            }
            Ok("twice") => {
                for _ in 0..2 {
                    std::thread::spawn(|| panic!("one of two panics asked for by VIBEREPOS_DEV_PANIC"));
                }
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
            Ok("detached") | Err(_) => {}
            Ok(_) => panic!("a panic asked for by VIBEREPOS_DEV_PANIC"),
        }
        line(p, &cwd)
    };
    core::execute(&APP, args, &world, prepare, |l: Line, call: &Call| {
        // Every command but help and version reads or writes the copy's own folders.
        if !matches!(l, Line::Core)
            && let Err(link) = svc.unlinked()
        {
            return Outcome::fail(link);
        }
        if needs_own(&l, config_off, data_off) { Outcome::fail(profile_off_pc()) } else { body(l, call, svc) }
    })
}

/// Whether the line cannot run because one of VibeRepos' own folders is not on this PC (the
/// SOFTEN rule: only a command whose answer IS the saved data, or that must write under the own
/// folders, is refused). The config folder holds the saved roots: `roots`, a `scan` without
/// `--root` and a `fetch` naming no repository need them. The data folder holds the runs folder:
/// `start`, the background copy, `status`, `stop` and `runs` need it. `scan --root`, `show` and
/// `fetch <repo>` run with the defaults (no saved roots, git found without the window's choice)
/// and say the saved settings were not read (`saved`: not_read); a started one as well, when the
/// runs folder is on this PC.
fn needs_own(l: &Line, config_off: bool, data_off: bool) -> bool {
    let roots_needed = |j: &Job| match j {
        Job::Scan(a) => a.roots.is_empty(),
        Job::Fetch(a) => a.repos.is_empty(),
    };
    let saved_data = match l {
        Line::Roots { .. } => true,
        Line::Scan(a) => a.roots.is_empty(),
        Line::Fetch(a) => a.repos.is_empty(),
        Line::Start(j, _) | Line::Detached { job: j, .. } => roots_needed(j),
        _ => false,
    };
    let runs = matches!(l, Line::Start(..) | Line::Detached { .. } | Line::Status(_) | Line::Stop(_) | Line::Runs(_));
    (config_off && saved_data) || (data_off && runs)
}

// ---------- the command line, typed ----------

/// A command line VibeRepos takes, beyond what the table says (`help` and `version` are core's).
enum Line {
    Core,
    Scan(ScanArgs),
    Show { repo: OsString, private: bool },
    Roots { suggest: bool, private: bool },
    Fetch(FetchArgs),
    /// `start scan|fetch ...`: the job and its line for the copy (`cli_core::command_line`).
    Start(Job, Vec<OsString>),
    Detached { id: String, file: PathBuf, job: Job },
    Status(OsString),
    Stop(String),
    Runs(usize),
}

#[derive(Clone, Debug)]
enum Job {
    Scan(ScanArgs),
    Fetch(FetchArgs),
}

impl Job {
    fn command(&self) -> &'static str {
        match self {
            Job::Scan(_) => "scan",
            Job::Fetch(_) => "fetch",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Only {
    All,
    Dirty,
    Unpushed,
    Behind,
    NoRemote,
    Attention,
    Errors,
}

#[derive(Clone, Debug)]
struct ScanArgs {
    roots: Vec<OsString>,
    only: Only,
    name: Option<String>,
    sort: crate::model::Sort,
    limit: usize,
    private: bool,
    /// `--csv` was given (core checked the file before the body ran).
    csv: bool,
}

#[derive(Clone, Debug)]
struct FetchArgs {
    repos: Vec<OsString>,
    limit: usize,
    private: bool,
}

/// The parsed line as VibeRepos' own (`prepare`): what the table cannot say.
fn line(p: &core::Parsed, cwd: &Path) -> Result<Line, Usage> {
    let cmd = p.started_by().unwrap_or(p.name());
    let limit = || p.number("--limit").map_or(LIMIT as usize, |n| n as usize);
    let job = match p.name() {
        "scan" => {
            let name = match p.str("--name")? {
                Some(n) if n.chars().count() > NAME_FILTER_CAP || n.chars().any(|c| c < ' ') => {
                    return Err(core::usage(&APP, Some(cmd), "--name takes at most 200 characters, none of them below U+0020.", Some(OsStr::new(n))));
                }
                n => n.map(str::to_string),
            };
            Some(Job::Scan(ScanArgs {
                roots: p.texts("--root").into_iter().map(OsStr::to_os_string).collect(),
                only: match p.word("--only") {
                    Some("dirty") => Only::Dirty,
                    Some("unpushed") => Only::Unpushed,
                    Some("behind") => Only::Behind,
                    Some("no-remote") => Only::NoRemote,
                    Some("attention") => Only::Attention,
                    Some("errors") => Only::Errors,
                    _ => Only::All,
                },
                name,
                sort: p.word("--sort").and_then(crate::model::Sort::from_key).unwrap_or_default(),
                limit: limit(),
                private: p.flag("--private"),
                csv: p.given("--csv"),
            }))
        }
        "fetch" => {
            if p.args.len() > ROOTS_MAX {
                return Err(core::usage(&APP, Some(cmd), "fetch takes at most 64 repositories at once.", None));
            }
            Some(Job::Fetch(FetchArgs { repos: p.args.clone(), limit: limit(), private: p.flag("--private") }))
        }
        _ => None,
    };
    if let Some(job) = job {
        // The CSV is the foreground scan's (the window's Save CSV is a click, not a run).
        if matches!(&job, Job::Scan(a) if a.csv) && p.started_by().is_some() {
            return Err(core::usage(&APP, Some(cmd), "--csv goes with scan in the foreground, not with start scan.", None));
        }
        return Ok(match p.started_by() {
            Some(CHILD) => {
                let v = &p.via_args;
                let id = v.first().and_then(|s| s.to_str()).filter(|s| cli_runs::is_id(s)).map(str::to_string);
                let Some(id) = id else { return Err(core::usage(&APP, Some(CHILD), "The background run was started with arguments it cannot read.", None)) };
                Line::Detached { id, file: PathBuf::from(&v[1]), job }
            }
            Some(_) => Line::Start(job, core::command_line(p, cwd)),
            None => match job {
                Job::Scan(a) => Line::Scan(a),
                Job::Fetch(a) => Line::Fetch(a),
            },
        });
    }
    Ok(match p.name() {
        "show" => Line::Show { repo: p.args[0].clone(), private: p.flag("--private") },
        "roots" => Line::Roots { suggest: p.flag("--suggest"), private: p.flag("--private") },
        "status" => Line::Status(p.args[0].clone()),
        // The table's run-id type has judged it.
        "stop" => Line::Stop(p.arg_str(0)?.unwrap_or_default().to_string()),
        "runs" => Line::Runs(p.number("--limit").unwrap_or(20) as usize),
        _ => Line::Core,
    })
}

/// What the command came to.
fn body(l: Line, call: &Call, svc: &Services) -> Outcome<J> {
    let r = match l {
        // core answers help and version itself.
        Line::Core => return Outcome { result: None, error: None },
        Line::Scan(a) => return scan_now(&a, call, svc),
        Line::Show { repo, private } => show(&repo, private, svc),
        Line::Roots { suggest, private } => Ok(roots(suggest, private, svc)),
        Line::Fetch(a) => return fetch_now(&a, svc),
        Line::Start(job, copy) => start_job(&job, copy, call, svc),
        Line::Detached { id, file, job } => return detached(id, file, &job, svc),
        Line::Status(arg) => status(&arg, svc),
        Line::Stop(id) => return stop(&id, svc),
        Line::Runs(limit) => runs(limit, svc),
    };
    match r {
        Ok(j) => Outcome::ok(j),
        Err(f) => Outcome::fail(f),
    }
}

// ---------- paths: the family's shared guard (`cli_guard`) ----------
//
// Output files (`--out`, `start --out`) are core's: checked before the command runs, written with
// the guard's writers. VibeRepos judges every path it is given (`--root`, `<repo>`, a run file)
// and every saved root by the path rule's text test before anything opens it, then asks
// what is there (`probe`: a directory link that leads to another drive or server is refused). A
// share passes only on a server with a drive letter mapped to it, or one a saved root names.

impl Places for Services {
    fn remembered(&self) -> Vec<String> {
        self.saved().roots.iter().filter_map(|(kept, _)| guard::server_of(kept)).collect()
    }
    fn connected(&self) -> Vec<String> {
        (self.connected)()
    }
}

/// The path rule for the window's own settings file: no remembered places (they are read from
/// it), the session's mapped servers only.
struct Mapped<'a>(&'a Services);

impl Places for Mapped<'_> {
    fn remembered(&self) -> Vec<String> {
        Vec::new()
    }
    fn connected(&self) -> Vec<String> {
        (self.0.connected)()
    }
}

/// VibeRepos' own folders as the exe names them (unverified: nothing opened yet), installed and
/// portable alike: its config and data folders, and the other place the window's folders could be.
fn own(svc: &Services) -> Vec<PathBuf> {
    let mut own = vec![svc.home.paths.config.clone(), svc.home.paths.local_data.clone()];
    own.extend(svc.home.also.iter().cloned());
    own
}

/// The folders nothing is written into: VibeRepos' own that are on this PC, and when elevated the
/// system's (`cli_guard::protected_on_pc`: `Protected` opens what it holds, so an own folder off
/// this PC is never handed to it).
fn protected(svc: &Services) -> Protected {
    guard::protected_on_pc(&own(svc), svc.protect_system).0
}

// ---------- a profile kept off this PC (the known folders fetched unverified) ----------
//
// The exe names the app's folders without Windows checking that they are there
// (`host::paths_unverified`): that check opens the folder, so AppData redirected to a share (HKCU
// `User Shell Folders`, no administrator needed) would be contacted with the person's sign-in
// before any rule here saw its text. The text is judged instead, by the shared guard
// (`cli_guard::on_this_pc`, `protected_on_pc`) and core (`off_pc_refusal`: an output inside an own
// folder off this PC refused by its text alone, in core's order and under core's command name).

/// The refusal of a command that needs VibeRepos' own folders when they are not on this PC.
fn profile_off_pc() -> Failure {
    Failure::refused("VibeRepos' own folders are on another computer (this user's profile is kept on a server), so they were not opened and nothing was done.", PROFILE_OFF_PC)
}

/// The path rule on a value as given (text only: nothing is opened). The one way to a `Checked`.
fn check(v: &OsStr, what: &str, svc: &Services) -> Result<Checked, Failure> {
    guard::check_path(Path::new(v), &svc.cwd, svc).map_err(|r| core::path_refusal(&APP, what, Path::new(v), r))
}

/// A run file's place as documents show it (no verbatim prefix).
fn shown_place(p: &Path, svc: &Services) -> PathBuf {
    check(p.as_os_str(), "run file", svc).map(|c| c.shown()).unwrap_or_else(|_| p.to_path_buf())
}

/// A run file's place, as its background copy takes it over or the machinery reads a recorded
/// one: the path rule first, then the output rule (a file already there allowed), except that the
/// runs folder's own `<id>.json` is VibeRepos writing its own data.
fn run_file_place(p: &Path, svc: &Services) -> Result<Checked, Failure> {
    let refused = |r: guard::Refusal| core::file_refusal(&APP, "run file", &[".json"], p, r);
    let c = guard::check_path(p, &svc.cwd, svc).map_err(refused)?;
    let own_name = c.as_path().file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".json")).is_some_and(cli_runs::is_id);
    let runs = svc.runs();
    if own_name && let Some(folder) = c.parent() {
        // A folder that cannot be told is refused, never taken for "not the runs folder".
        let is_runs = guard::inside(&folder, std::slice::from_ref(&runs)).map_err(refused)? && guard::contains(&folder, std::slice::from_ref(&runs)).map_err(refused)?;
        if is_runs {
            return match (svc.probe)(&folder) {
                guard::Probe::Folder => Ok(c),
                guard::Probe::Unknown => Err(refused(guard::Refusal::UnknownFolder)),
                guard::Probe::Elsewhere => Err(refused(guard::Refusal::LinkElsewhere)),
                guard::Probe::Missing | guard::Probe::File | guard::Probe::Device => Err(refused(guard::Refusal::NoFolder)),
            };
        }
    }
    guard::check_output(&c, &[".json"], true, &protected(svc), &*svc.probe).map_err(refused)?;
    Ok(c)
}

/// A file read as input (a run file), already through the path rule: the guard's capped reader.
fn read_input(c: &Checked, cap: u64) -> Result<Vec<u8>, Failure> {
    use guard::ReadRefusal as R;
    guard::read_capped(c, cap).map_err(|e| {
        let shown = c.shown();
        let p = shown.as_path();
        match e {
            R::Missing => Failure::new("not_found", "There is no such run file.").with_path(p),
            R::Io(io) => Failure::new("io", "The run file could not be read.").with_path(p).with_detail(core::os_words(&io)),
            R::TooBig => Failure::refused("That file is too big to be a run file.", "too_big").with_path(p),
            R::Device => Failure::refused("That names a device, not a file, so it is no run file.", "device").with_path(p),
            R::Link | R::Elsewhere => Failure::refused("That name leads elsewhere, so it is no run file.", e.word()).with_path(p),
            R::NotAFile => Failure::refused("That is not a file, so it is no run file.", "not_a_file").with_path(p),
        }
    })
}

/// What is at a checked folder, as a root's state word (`ok` for a folder); never opened past the
/// probe's own look.
fn folder_state(c: &Checked, svc: &Services) -> &'static str {
    match (svc.probe)(c) {
        guard::Probe::Folder => "ok",
        guard::Probe::Missing => "not_found",
        guard::Probe::File | guard::Probe::Device => "not_a_folder",
        guard::Probe::Unknown => "unknown_folder",
        guard::Probe::Elsewhere => "link_elsewhere",
    }
}

/// A folder the caller gave (`--root`, `<repo>`): the path rule, then a folder there, or refused
/// with the state word and core's or VibeRepos' sentence.
fn given_folder(v: &OsStr, what: &str, svc: &Services) -> Result<Checked, Failure> {
    let c = check(v, what, svc)?;
    match folder_state(&c, svc) {
        "ok" => Ok(c),
        "not_found" => Err(Failure::new("not_found", "There is no folder at that path.").with_path(Path::new(v))),
        "not_a_folder" => Err(Failure::refused("That path is a file, not a folder.", "not_a_folder").with_path(Path::new(v))),
        "link_elsewhere" => Err(core::path_refusal(&APP, what, Path::new(v), guard::Refusal::LinkElsewhere)),
        _ => Err(core::path_refusal(&APP, what, Path::new(v), guard::Refusal::UnknownFolder)),
    }
}

// ---------- the window's settings, read only ----------

/// The window's roots and chosen git, as its prefs.json holds them (read through the guard, at
/// most 1 MiB, never written, never repaired; a garbled file is the window's defaults, as there).
#[derive(Clone, Debug, Default)]
struct Saved {
    /// Each root as kept, and as a path (a portable copy's `?:\x` on its drive now; None when it
    /// has none).
    roots: Vec<(String, Option<PathBuf>)>,
    git: Option<PathBuf>,
    /// read, none, unreadable or garbled; not_read (`NOT_READ`) when VibeRepos' config folder is
    /// not on this PC (a profile kept on a server): then it is never opened, and the commands that
    /// can work without it run with the defaults (no saved roots, no chosen git).
    state: &'static str,
}

/// `Saved::state` when the config folder is not on this PC.
const NOT_READ: &str = "not_read";

fn read_saved(svc: &Services) -> Saved {
    if !guard::on_this_pc(&svc.home.paths.config) {
        return Saved { state: NOT_READ, ..Saved::default() };
    }
    let file = svc.home.paths.config.join("prefs.json");
    let Ok(c) = guard::check_path(&file, &svc.cwd, &Mapped(svc)) else { return Saved { state: "unreadable", ..Saved::default() } };
    let bytes = match guard::read_capped(&c, PREFS_CAP) {
        Ok(b) => b,
        Err(guard::ReadRefusal::Missing) => return Saved { state: "none", ..Saved::default() },
        Err(_) => return Saved { state: "unreadable", ..Saved::default() },
    };
    let Ok(p) = serde_json::from_slice::<crate::Prefs>(&bytes) else { return Saved { state: "garbled", ..Saved::default() } };
    let p = p.sanitized();
    let drive = svc.home.portable_drive;
    let resolve = |k: &str| if drive.is_some() || k.starts_with("?:\\") { crate::portable::resolve_root(k, drive) } else { Some(PathBuf::from(k)) };
    let roots = p.roots.unwrap_or_default().into_iter().map(|k| {
        let path = resolve(&k);
        (k, path)
    });
    // The chosen git.exe as the window keeps it (a portable copy's `?:\` one on its drive now).
    let git = p.git.as_deref().and_then(resolve);
    Saved { roots: roots.collect(), git, state: "read" }
}

// ---------- showing paths and outside text ----------

/// How paths are shown in this document: exact under a folder the caller gave, else with the
/// account's folder masked unless `--private`.
struct Shown {
    private: bool,
    /// The caller's own folders, as shown (`Checked::shown`), lower case.
    given: Vec<String>,
}

impl Shown {
    fn new(private: bool, given: &[Checked]) -> Shown {
        Shown { private, given: given.iter().map(|c| c.shown().to_string_lossy().to_lowercase()).collect() }
    }

    /// The path for the document, and whether it was not valid Unicode.
    fn path(&self, p: &Path) -> (String, bool) {
        let (text, lossy) = core::lossy_os(p.as_os_str());
        (self.text(&text), lossy)
    }

    /// A path written as text (git's words, a remote's path).
    fn text(&self, text: &str) -> String {
        if self.private || self.under(text) { text.to_string() } else { mask_profile(text) }
    }

    /// A remote URL or a field built from one (a host column): the account's folder masked
    /// wherever it stands in it, either separator (`ssh://h/C:/Users/<name>/x`), unless
    /// `--private` or the whole text is a path under a folder the caller gave.
    fn url(&self, text: &str) -> String {
        if self.private || self.under(text) { text.to_string() } else { mask_text(text, false) }
    }

    /// Whether `text` is a path at or under one of the caller's own folders.
    fn under(&self, text: &str) -> bool {
        let low = text.replace('/', "\\").to_lowercase();
        self.given.iter().any(|g| {
            let g = g.trim_end_matches('\\');
            low == g || low.strip_prefix(g).is_some_and(|r| r.starts_with('\\'))
        })
    }
}

/// `X:\Users\<name>\...` with the name masked (the account's name), Windows' shared profiles
/// kept, as VibePort masks it; `/` read as `\`.
fn mask_profile(p: &str) -> String {
    let n = p.replace('/', "\\");
    let b = n.as_bytes();
    let under = b.len() > 9 && b[0].is_ascii_alphabetic() && n.get(1..9).is_some_and(|x| x.eq_ignore_ascii_case(":\\Users\\"));
    if !under {
        return p.to_string();
    }
    let rest = &n[9..];
    let (name, tail) = rest.split_once('\\').unwrap_or((rest, ""));
    if name.is_empty() || ["public", "default", "default user", "all users"].contains(&name.to_lowercase().as_str()) {
        return p.to_string();
    }
    let sep = if rest.contains('\\') { "\\" } else { "" };
    format!("{}{MASK}{sep}{tail}", &n[..9])
}

/// Outside text (a branch, a subject, a folder name, git's words): cleaned, at most 200 characters.
fn outside(s: &str) -> String {
    crate::text::clean_max(s, TEXT_CAP)
}

/// Free text (git's words) with the account's folder masked wherever a path names it
/// (`X:\Users\<name>` or `X:/Users/<name>`, any case), unless `--private`.
fn mask_text(s: &str, private: bool) -> String {
    if private {
        return s.to_string();
    }
    let c: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < c.len() {
        let sep = |x: char| x == '\\' || x == '/';
        let users = i + 9 <= c.len() && c[i].is_ascii_alphabetic() && c[i + 1] == ':' && sep(c[i + 2]) && c[i + 3..i + 8].iter().collect::<String>().eq_ignore_ascii_case("users") && sep(c[i + 8]);
        if users {
            let start = i + 9;
            let mut end = start;
            // VibeScamCheck's rule: an account folder's name may hold spaces; it ends only at a
            // separator, a double quote, a control character or the end.
            while end < c.len() && !sep(c[end]) && c[end] != '"' && !c[end].is_control() {
                end += 1;
            }
            let name: String = c[start..end].iter().collect();
            out.extend(&c[i..start]);
            if name.is_empty() || ["public", "default", "default user", "all users"].contains(&name.to_lowercase().as_str()) {
                out.push_str(&name);
            } else {
                out.push_str(MASK);
            }
            i = end;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// git's words for the document: a URL's user part and query gone (`remote::strip_text`), cleaned
/// and cut.
fn git_says(s: &str) -> String {
    let first = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    outside(&crate::remote::strip_text(first))
}

/// A remote URL as the document gives it: the shown form (no user part, token or query), and a
/// path (a local remote) shown as paths are.
fn remote_url(raw: &str, shown: &Shown) -> (Option<String>, String) {
    let u = crate::remote::parse(raw);
    let url = if u.kind == crate::remote::Kind::Local { shown.text(&u.shown) } else { shown.url(&u.shown) };
    (u.host.clone(), outside(&url))
}

// ---------- gathering: roots, the walk, the reads ----------

/// A root as the document lists it.
#[derive(Clone, Debug)]
struct RootRow {
    shown: String,
    lossy: bool,
    given: bool,
    state: &'static str,
}

/// Everything a scan saw.
struct Gathered {
    git: gitexe::Found,
    roots: Vec<RootRow>,
    walked: Walked,
    rows: Vec<Row>,
    /// Why rows without an answer were not read (`deadline`, `stopped`).
    not_read: Option<&'static str>,
    /// How the scan was cut short, if it was: `deadline`, `folder_cap` or `stopped`.
    cut: Option<&'static str>,
    ms: u64,
    /// The caller's own folders (for showing paths).
    given: Vec<Checked>,
}

/// A running job's counters (a background run saves them).
#[derive(Default)]
struct Going {
    folders: AtomicU64,
    found: AtomicUsize,
    read: AtomicUsize,
    fetched: AtomicUsize,
}

/// When a job stops itself, and how it is asked to stop.
struct Limit<'a> {
    svc: &'a Services,
    deadline_ms: i64,
    stop: &'a AtomicBool,
    /// Set when the deadline passed (as against a stop request).
    timed_out: AtomicBool,
}

impl Limit<'_> {
    /// Whether to stop now: asked to, or past the deadline (which it then marks).
    fn over(&self) -> bool {
        if self.stop.load(Ordering::SeqCst) {
            return true;
        }
        if (self.svc.now_ms)() >= self.deadline_ms {
            self.timed_out.store(true, Ordering::SeqCst);
            self.stop.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }
    fn why(&self) -> &'static str {
        if self.timed_out.load(Ordering::SeqCst) { "deadline" } else { "stopped" }
    }
}

/// The roots to walk: the caller's (each refused outright when the path rule or the folder check
/// says no) or the saved ones (each listed with its state; one that is not a usable folder is not
/// walked). None of either: refused, `no_roots`.
/// The roots as listed, the ones to walk (None: not walked), and the caller's own.
type Roots = (Vec<RootRow>, Vec<Option<Checked>>, Vec<Checked>);

fn pick_roots(given: &[OsString], svc: &Services) -> Result<Roots, Failure> {
    let mut rows = Vec::new();
    let mut walk = Vec::new();
    let mut mine = Vec::new();
    if !given.is_empty() {
        for v in given {
            let c = given_folder(v, "--root", svc)?;
            let (shown, lossy) = core::lossy_os(c.shown().as_os_str());
            rows.push(RootRow { shown, lossy, given: true, state: "ok" });
            mine.push(c.clone());
            walk.push(Some(c));
        }
        return Ok((rows, walk, mine));
    }
    let saved = svc.saved();
    if saved.roots.is_empty() {
        return Err(Failure::refused("VibeRepos has no saved roots and no --root was given, so there is nothing to look in.", "no_roots"));
    }
    for (kept, path) in &saved.roots {
        let (state, checked) = match path {
            None => ("unreadable", None),
            Some(p) => match guard::check_path(p, &svc.cwd, svc) {
                Err(r) => (r.word(), None),
                Ok(c) => match folder_state(&c, svc) {
                    "ok" => ("ok", Some(c)),
                    s => (s, None),
                },
            },
        };
        let shown = checked.as_ref().map(|c| c.shown().to_string_lossy().into_owned()).unwrap_or_else(|| kept.clone());
        rows.push(RootRow { shown, lossy: false, given: false, state });
        walk.push(checked);
    }
    Ok((rows, walk, mine))
}

/// git as the window would find it (its chosen git.exe first).
fn find_git(svc: &Services) -> gitexe::Found {
    let (git, passed) = svc.engine.find_git(svc.saved().git.as_deref());
    *svc.git_passed.lock().unwrap_or_else(|e| e.into_inner()) = passed;
    git
}

/// The walk of the usable roots (`found.root` made an index into all roots), then every repo read
/// four at a time. Both stop at `limit`: what was not read says so (`not_read`).
fn gather(roots: Roots, git: gitexe::Found, limit: &Limit, going: &Going, svc: &Services) -> Gathered {
    let started = (svc.now_ms)();
    let (mut root_rows, walk_roots, given) = roots;
    let index: Vec<usize> = walk_roots.iter().enumerate().filter(|(_, c)| c.is_some()).map(|(i, _)| i).collect();
    let paths: Vec<PathBuf> = walk_roots.iter().flatten().map(|c| c.as_path().to_path_buf()).collect();
    let cancel = AtomicBool::new(false);
    let walked = if paths.is_empty() {
        Walked::default()
    } else {
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            // The walk stops between folders once the limit says so.
            s.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    if limit.over() {
                        cancel.store(true, Ordering::SeqCst);
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            });
            let progress = |p: &Progress| {
                going.folders.store(p.folders, Ordering::SeqCst);
                going.found.store(p.repos, Ordering::SeqCst);
            };
            let w = svc.engine.walk(&paths, crate::walk::MAX_DEPTH, &cancel, &progress);
            done.store(true, Ordering::SeqCst);
            w
        })
    };
    let mut walked = walked;
    for f in &mut walked.found {
        f.root = index.get(f.root).copied().unwrap_or(f.root);
    }
    // A root that is there but could not be listed.
    for (ri, _) in &walked.root_errors {
        if let Some(r) = index.get(*ri).and_then(|&i| root_rows.get_mut(i)) {
            r.state = "unreadable";
        }
    }
    going.folders.store(walked.folders, Ordering::SeqCst);
    going.found.store(walked.found.len(), Ordering::SeqCst);
    let found = std::mem::take(&mut walked.found);
    let infos = read_all(&found, git.git(), limit, going, svc);
    let not_read = infos.iter().any(Option::is_none).then(|| limit.why());
    let rows: Vec<Row> = found.into_iter().zip(infos).map(|(f, i)| Row { found: f, info: i, fetch: FetchState::Idle }).collect();
    let cut = if walked.cancelled || not_read.is_some() { Some(limit.why()) } else if walked.capped { Some("folder_cap") } else { None };
    Gathered { git, roots: root_rows, walked, rows, not_read, cut, ms: ((svc.now_ms)() - started).max(0) as u64, given }
}

/// Every readable repo read, four at a time, until `limit` says stop (None: not read). Without git
/// nothing is read: every row says so (`model::View::git_missing`).
fn read_all(found: &[Found], git: Option<&Git>, limit: &Limit, going: &Going, svc: &Services) -> Vec<Option<Info>> {
    let Some(git) = git else { return found.iter().map(|_| Some(Info::failed(crate::read::Failure::new("git not found")))).collect() };
    let out: Vec<Mutex<Option<Info>>> = found.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..POOL.min(found.len().max(1)) {
            s.spawn(|| {
                loop {
                    if limit.over() {
                        return;
                    }
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(f) = found.get(i) else { return };
                    let info = svc.engine.read(git, f);
                    *out[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(info);
                    going.read.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
    });
    out.into_iter().map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner())).collect()
}

/// What the formatting needs besides the rows.
fn view(git: &gitexe::Found, svc: &Services) -> View {
    let (missing, word) = match git {
        gitexe::Found::Ok(_) => (false, ""),
        gitexe::Found::Missing => (true, "git not found"),
        gitexe::Found::TooOld(_) => (true, "git too old"),
        gitexe::Found::Broken { .. } => (true, "git not usable"),
        gitexe::Found::Refused { .. } => (true, "git refused"),
    };
    View { now: (svc.now_ms)().div_euclid(1000), git_missing: missing, git_word: word }
}

// ---------- the rows, as data ----------

fn kind_word(k: &RepoKind) -> &'static str {
    match k {
        RepoKind::Repo => "repo",
        RepoKind::Worktree { .. } => "worktree",
        RepoKind::Submodule { .. } => "submodule",
        RepoKind::Separate => "separate",
        RepoKind::Bare => "bare",
        RepoKind::BrokenDir | RepoKind::BrokenFile(_) => "broken",
        RepoKind::Unchecked(_) => "not_checked",
        RepoKind::NotOpened(_) => "not_opened",
    }
}

/// A row's kind: `not_opened` too for a repo this command line's look left unread (its code in
/// `error`, what it did not allow in `not_allowed`).
fn row_kind(r: &Row) -> &'static str {
    if r.info.as_ref().is_some_and(|i| i.config.off.is_some()) {
        return "not_opened";
    }
    kind_word(&r.found.kind)
}

/// A row's state for the command line: the window's (`model::row_state`), except that a repo read
/// without its untracked files (the look's cap) is never clean. A new file not yet added is often
/// the newest work, and nobody counted those here: it needs attention (3) instead.
fn state_of(r: &Row, v: &View) -> i32 {
    match crate::model::row_state(r, v) {
        1 if capped(r) => 3,
        st => st,
    }
}

fn state_word(r: &Row, v: &View) -> &'static str {
    match state_of(r, v) {
        1 => "clean",
        2 => "own_work",
        3 => "attention",
        4 => "error",
        _ => "not_read",
    }
}

fn op_word(op: crate::ops::Op) -> &'static str {
    use crate::ops::Op;
    match op {
        Op::Rebasing => "rebasing",
        Op::Am => "am",
        Op::Merging => "merging",
        Op::CherryPicking => "cherry_picking",
        Op::Reverting => "reverting",
        Op::Bisecting => "bisecting",
    }
}

/// A row's error code (None when it was read), with git's words where they help.
fn error_of(r: &Row, v: &View, not_read: Option<&'static str>) -> Option<(&'static str, Option<String>)> {
    match &r.found.kind {
        RepoKind::NotOpened(off) => return Some((off.word(), None)),
        RepoKind::BrokenDir | RepoKind::BrokenFile(_) => return Some(("broken", None)),
        RepoKind::Unchecked(_) => return Some(("not_checked", None)),
        _ => {}
    }
    if v.git_missing {
        return Some(("no_git", None));
    }
    let Some(info) = &r.info else { return Some((not_read.unwrap_or("deadline"), None)) };
    if let Some((off, _)) = &info.config.off {
        return Some((off.word(), None));
    }
    if let Some(code) = info.config.refused {
        return Some((code, None));
    }
    if info.gone {
        return Some(("gone", None));
    }
    if info.config.problem.is_some() {
        return Some(("config_unchecked", None));
    }
    if info.dubious.is_some() {
        return Some(("dubious", None));
    }
    let f = info.first_error()?;
    if f.short.starts_with("timed out") {
        return Some(("timed_out", None));
    }
    Some(("read_failed", Some(git_says(&f.short))))
}

/// What `fetch` would do with a row: None to fetch it, else the code why not.
fn fetch_skip(r: &Row, v: &View) -> Option<&'static str> {
    match error_of(r, v, None) {
        None => fetch_rule(r, v),
        // A read that failed in part: fetched as the window does, when its remotes were read.
        Some(("timed_out" | "read_failed", _)) if r.info.as_ref().is_some_and(|i| i.remotes.is_ok()) => fetch_rule(r, v),
        Some(("timed_out" | "read_failed", _)) => Some("read_failed"),
        // Not opened, broken, gone, refused by git, its config unchecked: the read's own code.
        Some((code, _)) => Some(code),
    }
}

/// The window's own rule (`fetch::skip`), and a filter that cannot be switched off.
fn fetch_rule(r: &Row, v: &View) -> Option<&'static str> {
    let info = r.info.as_ref()?;
    let c = &info.config;
    if let Some(s) = crate::fetch::skip(r.has_remote(), &c.fetch_commands, &c.fetch_settings, c.problem.as_deref(), info.dubious.is_some(), !v.git_missing) {
        return Some(s.code);
    }
    if crate::gitconfig::filter_overrides(&c.filters).is_none() {
        return Some("filter");
    }
    if info.remotes.as_ref().is_ok_and(|remotes| !remotes.is_empty() && remotes.iter().all(|r| c.skip_fetch_all.contains(&r.name))) {
        return Some("skip_fetch_all");
    }
    // The person's own rewrites (and the remotes' names), judged as fetch judges them.
    c.rewritten.map(crate::fetch::Unfetched::code)
}

/// Whether the repo was read without its untracked files (the look's cap).
fn capped(r: &Row) -> bool {
    r.info.as_ref().is_some_and(|i| i.config.capped)
}

fn changes_of(r: &Row) -> J {
    match r.info.as_ref().and_then(|i| i.status.as_ref().ok()) {
        Some(s) if capped(r) => obj! { "staged" => s.staged, "unstaged" => s.unstaged, "untracked" => J::Null, "conflicts" => s.conflicts, "untracked_why" => "sweep_cap" },
        Some(s) => obj! { "staged" => s.staged, "unstaged" => s.unstaged, "untracked" => s.untracked, "conflicts" => s.conflicts },
        None => J::Null,
    }
}

/// What a repo the command line left unread did not allow, as data (a config key's name, a path
/// under the repo: cleaned, cut), beside its code.
fn not_allowed_of(r: &Row) -> Option<String> {
    let (_, what) = r.info.as_ref()?.config.off.as_ref()?;
    (!what.is_empty()).then(|| outside(what))
}

fn upstream_of(r: &Row) -> J {
    let Some(s) = r.info.as_ref().and_then(|i| i.status.as_ref().ok()) else { return J::Null };
    match &s.upstream {
        Some(u) => {
            let (a, b) = s.ab.unwrap_or((0, 0));
            obj! { "name" => outside(u), "ahead" => a, "behind" => b, "gone" => s.upstream_gone() }
        }
        None => J::Null,
    }
}

/// One repo as `scan` and `show` give it.
fn row_json(r: &Row, v: &View, shown: &Shown, not_read: Option<&'static str>, svc: &Services) -> J {
    let (path, lossy) = shown.path(&r.found.path);
    let info = r.info.as_ref();
    let status = info.and_then(|i| i.status.as_ref().ok());
    let (error, says) = match error_of(r, v, not_read) {
        Some((c, s)) => (Some(c), s),
        None => (None, None),
    };
    let of = match &r.found.kind {
        RepoKind::Worktree { main } => Some(shown.path(main).0),
        RepoKind::Submodule { parent } => Some(shown.path(parent).0),
        _ => None,
    };
    let (branch, detached, unborn) = match status.map(|s| (&s.head, s.unborn())) {
        Some((crate::status::Head::Branch(b), u)) => (Some(outside(b)), false, u),
        Some((crate::status::Head::Detached, _)) => (None, true, false),
        _ => (None, false, false),
    };
    let last = match info.map(|i| &i.last) {
        Some(Ok(Some(c))) => obj! { "at" => svc.iso(c.time * 1000), "subject" => outside(&c.subject) },
        _ => J::Null,
    };
    // A repo left unopened (or not read at all) has no FETCH_HEAD looked at: unknown, never "never".
    let looked = r.found.kind.readable() && info.is_some_and(|i| i.config.off.is_none() && !i.gone);
    let (fetched_at, fetched) = match info.map(|i| &i.fetched) {
        Some(crate::ops::Fetched::At(t)) if looked => (svc.iso(t * 1000), "at"),
        Some(crate::ops::Fetched::Never) if looked => (None, "never"),
        _ => (None, "unknown"),
    };
    let remotes = info.and_then(|i| i.remotes.as_ref().ok());
    let remote = r.primary_remote().map(|p| {
        let (host, url) = remote_url(&p.url, shown);
        obj! { "name" => outside(&p.name), "host" => host, "url" => url }
    });
    let skip = fetch_skip(r, v);
    let (locks, locks_more) = if r.found.kind.readable() && info.is_some_and(|i| i.config.off.is_none()) { svc.engine.locks(&r.found) } else { (Vec::new(), false) };
    let mut j = obj! {
        "path" => path,
        "name" => outside(&r.found.name()),
        "root" => r.found.root,
        "kind" => row_kind(r),
        "of" => of,
        "nested_in" => r.found.nested_in.as_deref().map(|n| shown.path(n).0),
        "state" => state_word(r, v),
        "error" => error,
        "git_says" => says.map(|s| mask_text(&s, shown.private)),
        "branch" => branch,
        "detached" => detached,
        "unborn" => unborn,
        "commit" => status.and_then(|s| s.oid.as_deref()).map(outside),
        "changes" => changes_of(r),
        "operation" => info.and_then(|i| i.op.as_ref().ok().copied().flatten()).map(op_word),
        "stashes" => status.map_or(0, |s| s.stash),
        "upstream" => upstream_of(r),
        "other_unpushed" => r.other_unpushed(),
        "last_commit" => last,
        "fetched_at" => fetched_at,
        "fetched" => fetched,
        "remote" => remote.unwrap_or(J::Null),
        "remotes_total" => remotes.map_or(0, Vec::len),
        "fetch" => obj! { "will" => skip.is_none(), "why" => skip },
        "lfs" => info.is_some_and(|i| i.lfs),
        "filtered" => info.is_some_and(|i| i.filtered),
        "locks" => J::Arr(locks.iter().take(LOCKS_SHOWN).map(|l| J::from(l.as_str())).collect()),
        "locks_more" => locks_more || locks.len() > LOCKS_SHOWN,
        "not_allowed" => not_allowed_of(r),
        "not_allowed_in" => r.info.as_ref().and_then(|i| i.config.inside.as_deref()).map(outside),
    };
    if lossy {
        j.set("lossy", true);
    }
    j
}

/// The counts over every repo found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    repos: u64,
    clean: u64,
    dirty: u64,
    unpushed: u64,
    behind: u64,
    no_remote: u64,
    /// Repos whose HEAD is detached: commits made there may be on no branch, so they are never
    /// called pushed. Submodules are left out: git leaves every one detached. A 0.2.5 run file has
    /// none (read as 0).
    detached: u64,
    /// Repos where git did not say whether some commits are on a remote: never called pushed. A
    /// 0.2.5 run file has none (read as 0).
    push_unknown: u64,
    attention: u64,
    errors: u64,
    not_read: u64,
    /// Roots, and folders under them, that could not be looked in: repos there are in no other
    /// count. A 0.2.5 run file has neither (read as 0).
    roots_unread: u64,
    folders_unread: u64,
    /// Repos whose LFS files, or files with another git filter, were left out of the counts. A
    /// 0.2.5 run file has none (read as 0).
    files_unchecked: u64,
}

/// HEAD detached: its commits may be on no branch, which no ahead count or branch list shows.
fn on_detached_head(r: &Row) -> bool {
    r.info.as_ref().and_then(|i| i.status.as_ref().ok()).is_some_and(|s| matches!(s.head, crate::status::Head::Detached))
}

impl Counts {
    fn of(rows: &[Row], v: &View) -> Counts {
        let mut c = Counts { repos: rows.len() as u64, ..Counts::default() };
        for r in rows {
            let st = state_of(r, v);
            c.clean += u64::from(st == 1);
            c.attention += u64::from(st == 3);
            c.errors += u64::from(st == 4);
            c.not_read += u64::from(st == 0);
            c.dirty += u64::from(r.dirty());
            c.unpushed += u64::from(r.unpushed());
            c.behind += u64::from(r.behind() > 0);
            c.no_remote += u64::from(r.no_remote());
            c.files_unchecked += u64::from(r.files_unchecked());
            c.push_unknown += u64::from(r.push_unknown());
            c.detached += u64::from(on_detached_head(r) && !matches!(r.found.kind, RepoKind::Submodule { .. }));
        }
        c
    }

    /// These counts with what the walk could not look in.
    fn unread(self, roots: &[RootRow], w: &Walked) -> Counts {
        Counts { roots_unread: roots.iter().filter(|r| r.state != "ok").count() as u64, folders_unread: w.unreadable, ..self }
    }

    /// "1 root and 3 folders could not be looked in", or empty.
    fn unread_words(&self) -> String {
        let n = |k: u64, one: &str, many: &str| (k > 0).then(|| if k == 1 { format!("1 {one}") } else { format!("{k} {many}") });
        let parts: Vec<String> = [n(self.roots_unread, "root", "roots"), n(self.folders_unread, "folder", "folders")].into_iter().flatten().collect();
        if parts.is_empty() { String::new() } else { format!("{} could not be looked in", parts.join(" and ")) }
    }

    fn json(&self) -> J {
        obj! { "repos" => self.repos, "clean" => self.clean, "dirty" => self.dirty, "unpushed" => self.unpushed, "behind" => self.behind, "no_remote" => self.no_remote, "detached" => self.detached, "push_unknown" => self.push_unknown, "attention" => self.attention, "errors" => self.errors, "not_read" => self.not_read, "roots_unread" => self.roots_unread, "folders_unread" => self.folders_unread, "files_unchecked" => self.files_unchecked }
    }

    /// "40 repos: 3 with changes, 2 not pushed, 1 behind, 28 with no remote, 1 needs attention, 1
    /// could not be read." A repo with no remote is always named: it is clean at best, never
    /// pushed, so "all clean and pushed" is said only when every repo has a remote. Nor when one
    /// is on a detached HEAD: its commits may be on no branch. What could not be looked in,
    /// and repos with files left out of the counts, end the sentence, which then says no "all".
    fn words(&self) -> String {
        let n = |k: u64, one: &str, many: &str| if k == 1 { format!("1 {one}") } else { format!("{k} {many}") };
        let unread = self.unread_words();
        if self.repos == 0 {
            return if unread.is_empty() { "No repository found.".into() } else { format!("No repository found, but {unread}.") };
        }
        let mut end = if unread.is_empty() { unread } else { format!("; {unread}") };
        if self.files_unchecked > 0 {
            end.push_str(&format!("; {}", n(self.files_unchecked, "has LFS or filtered files that were not checked", "have LFS or filtered files that were not checked")));
        }
        let all = if end.is_empty() { "all " } else { "" };
        let mut parts = Vec::new();
        for (k, one, many) in [(self.dirty, "with changes", "with changes"), (self.unpushed, "not pushed", "not pushed"), (self.behind, "behind", "behind"), (self.no_remote, "with no remote", "with no remote"), (self.attention, "needs attention", "need attention"), (self.errors, "could not be read", "could not be read"), (self.not_read, "not read yet", "not read yet")] {
            if k > 0 {
                parts.push(n(k, one, many));
            }
        }
        let head = n(self.repos, "repo", "repos");
        let mut unsure = Vec::new();
        if self.detached > 0 {
            unsure.push(n(self.detached, "on a detached HEAD (its commits may be on no branch)", "on a detached HEAD (their commits may be on no branch)"));
        }
        if self.push_unknown > 0 {
            unsure.push(n(self.push_unknown, "not checked for commits on no remote", "not checked for commits on no remote"));
        }
        if parts.is_empty() && !unsure.is_empty() {
            return format!("{head}, {all}clean, {}{end}.", unsure.join(", "));
        }
        if parts.is_empty() { format!("{head}, {all}clean and pushed{end}.") } else { format!("{head}: {}{end}.", parts.join(", ")) }
    }
}

fn git_json(git: &gitexe::Found, shown: &Shown) -> (J, J) {
    match git {
        gitexe::Found::Ok(g) => (obj! { "path" => shown.path(&g.exe).0, "version" => outside(&g.version) }, J::Null),
        gitexe::Found::Missing => (J::Null, J::from("missing")),
        gitexe::Found::TooOld(_) => (J::Null, J::from("too_old")),
        gitexe::Found::Broken { .. } => (J::Null, J::from("broken")),
        gitexe::Found::Refused { .. } => (J::Null, J::from("refused")),
    }
}

/// The git.exe candidate this command line refused: { path, why }, else null.
fn git_refused_json(git: &gitexe::Found, shown: &Shown) -> J {
    match git {
        gitexe::Found::Refused { exe, why } => obj! { "path" => shown.path(exe).0, "why" => *why },
        _ => J::Null,
    }
}

/// The refusal of a command that needs git when the git.exe it would use was refused.
fn git_refusal(git: &gitexe::Found) -> Failure {
    match git {
        gitexe::Found::Refused { exe, why } => Failure::refused("The git.exe VibeRepos would use is on another machine, reached through a link or named oddly, so it was not started.", "git_refused").with_path(exe).with_detail(*why),
        _ => Failure::refused("git was not found, so nothing can be fetched.", "no_git"),
    }
}

/// The git.exe candidates the look passed over for a reason other than nothing being there
/// (a file on the way, a folder, off this machine, a folder that cannot be looked at;
/// none of them was started): `git_passed_over` [ { path, why } ] (at most 64) and
/// `git_passed_over_total`, the same pair in scan, show and fetch.
fn git_passed_json(svc: &Services, shown: &Shown) -> [(&'static str, J); 2] {
    let passed = svc.git_passed.lock().unwrap_or_else(|e| e.into_inner());
    let listed: Vec<J> = passed.iter().filter(|(_, why)| *why != "not_found").map(|(p, why)| obj! { "path" => shown.path(p).0, "why" => *why }).collect();
    let total = listed.len();
    [("git_passed_over", J::Arr(listed.into_iter().take(LIST_MAX).collect())), ("git_passed_over_total", J::from(total))]
}

/// The sentence scan, show and fetch add when the window's settings were not read because
/// VibeRepos' own folders are not on this PC (`saved`: not_read): they ran with the defaults.
fn not_read_words(svc: &Services) -> &'static str {
    if svc.saved().state == NOT_READ { " VibeRepos' saved settings were not read (its own folders are on another computer), so git was looked for without the window's choice." } else { "" }
}

/// The sentence a scan or fetch adds when its walk passed over folders with odd names.
fn odd_words(w: &Walked) -> String {
    match w.odd_names {
        0 => String::new(),
        1 => " 1 folder was not looked in: its name ends in a dot or a space (odd_name).".into(),
        n => format!(" {n} folders were not looked in: their names end in a dot or a space (odd_name)."),
    }
}

/// The sentence a fetch adds when its walk could not look in a root or a folder.
fn unread_sentence(c: &Counts) -> String {
    let w = c.unread_words();
    if w.is_empty() { w } else { format!(" {w}.") }
}

fn roots_json(roots: &[RootRow], shown: &Shown) -> J {
    J::Arr(
        roots
            .iter()
            .map(|r| {
                let mut j = obj! { "path" => if r.given { r.shown.clone() } else { shown.text(&r.shown) }, "given" => r.given, "state" => r.state };
                if r.lossy {
                    j.set("lossy", true);
                }
                j
            })
            .collect(),
    )
}

fn walked_json(w: &Walked, ms: u64) -> J {
    obj! { "folders" => w.folders, "links_not_followed" => w.links, "online_not_opened" => w.online, "odd_names" => w.odd_names, "unreadable" => w.unreadable, "ms" => ms }
}

const WITHHELD: &[&str] = &["profile_name", "owner"];

// ---------- scan ----------

/// Whether a row passes `--only` (an error passes every filter, as in the window) and `--name`.
fn passes(r: &Row, v: &View, a: &ScanArgs) -> bool {
    let st = state_of(r, v);
    let only = match a.only {
        Only::All => true,
        Only::Dirty => r.dirty(),
        Only::Unpushed => r.unpushed(),
        Only::Behind => r.behind() > 0,
        Only::NoRemote => r.no_remote(),
        Only::Attention => st == 3,
        Only::Errors => st == 4,
    };
    let name = a.name.as_deref().is_none_or(|n| {
        let n = n.trim().to_lowercase();
        n.is_empty() || r.name().to_lowercase().contains(&n) || r.found.rel.to_string_lossy().to_lowercase().contains(&n)
    });
    (only || st == 4 || st == 0) && name
}

/// How a scan or fetch that ended early says so, first in its summary.
fn cut_words(cut: Option<&'static str>, what: &str) -> String {
    match cut {
        Some("deadline") => format!("The {what} stopped at its time limit; "),
        Some("folder_cap") => format!("The {what} stopped at 200 000 folders; "),
        Some("stopped") => format!("The {what} was stopped; "),
        _ => String::new(),
    }
}

fn scan_result(g: &Gathered, a: &ScanArgs, svc: &Services) -> J {
    let v = view(&g.git, svc);
    let shown = Shown::new(a.private, &g.given);
    let counts = Counts::of(&g.rows, &v).unread(&g.roots, &g.walked);
    let order = crate::model::order(&g.rows, a.sort);
    let listed: Vec<J> = order.iter().map(|&i| &g.rows[i]).filter(|r| passes(r, &v, a)).map(|r| row_json(r, &v, &shown, g.not_read, svc)).collect();
    let total = listed.len();
    let (kept, _, more) = core::cap_list(listed, a.limit);
    let (git, problem) = git_json(&g.git, &shown);
    let mut s = cut_words(g.cut, "scan");
    let words = counts.words();
    if !s.is_empty() {
        s.push_str(&format!("so far {}{}", words[..1].to_lowercase(), &words[1..]));
    } else {
        s = words;
    }
    s.push_str(&odd_words(&g.walked));
    if let gitexe::Found::Refused { why, .. } = &g.git {
        s.push_str(&format!(" The git.exe VibeRepos would use was not started ({why}), so no repository could be read."));
    } else if v.git_missing {
        s.push_str(" git was not found, so no repository could be read.");
    }
    s.push_str(not_read_words(svc));
    let [passed, passed_total] = git_passed_json(svc, &shown);
    J::result(
        s,
        vec![
            ("git", git),
            ("git_problem", problem),
            ("git_refused", git_refused_json(&g.git, &shown)),
            passed,
            passed_total,
            ("saved", J::from(svc.saved().state)),
            ("roots", roots_json(&g.roots, &shown)),
            ("walked", walked_json(&g.walked, g.ms)),
            ("counts", counts.json()),
            ("repos", J::Arr(kept)),
            ("repos_total", J::from(total)),
            ("more", J::from(more)),
            ("withheld", core::withheld(a.private, WITHHELD)),
        ],
    )
}

/// A scan's ending as an error beside its result: `partial` when it was cut short.
fn cut_failure(cut: Option<&'static str>, what: &str) -> Option<Failure> {
    let state = cut?;
    let sentence = match (what, state) {
        ("scan", "folder_cap") => "The scan stopped at 200 000 folders; what it found so far is listed.",
        ("scan", "stopped") => "The scan was stopped; what it found so far is listed.",
        ("scan", _) => "The scan stopped at its time limit; what it found so far is listed.",
        (_, "stopped") => "The fetch was stopped before every repository was fetched.",
        (_, "folder_cap") => "The walk of the saved roots stopped at 200 000 folders; repositories past it were not fetched.",
        (_, "failed_items") => "Some repositories could not be fetched.",
        _ => "The fetch reached its time limit before every repository was fetched.",
    };
    Some(Failure::new("partial", sentence).with_state(state))
}

fn scan_now(a: &ScanArgs, call: &Call, svc: &Services) -> Outcome<J> {
    let roots = match pick_roots(&a.roots, svc) {
        Ok(r) => r,
        Err(f) => return Outcome::fail(f),
    };
    let git = find_git(svc);
    let stop = AtomicBool::new(false);
    let limit = Limit { svc, deadline_ms: (svc.now_ms)() + SCAN_MS as i64, stop: &stop, timed_out: AtomicBool::new(false) };
    let g = gather(roots, git, &limit, &Going::default(), svc);
    let mut result = scan_result(&g, a, svc);
    let mut error = cut_failure(g.cut, "scan");
    // `--csv`: the window's Save CSV of the same rows (a stopped scan's too: the window saves
    // what it shows).
    if a.csv
        && let Some(f) = call.file("--csv")
    {
        match call.write("--csv", csv_text(&g, a, svc).as_bytes()) {
            Ok(()) => result.set("csv_file", core::lossy_os(f.path.shown().as_os_str()).0),
            Err(e) => core::add_failure(&mut error, "--csv", e),
        }
    }
    Outcome { result: Some(result), error }
}

/// `scan --csv`: the window's Save CSV (`export::csv_with`: its columns, separator, BOM and field
/// rule) of every row `--only` and `--name` let through, in `--sort`'s order, not cut at
/// `--limit`; the account's folder masked in the paths, the remote URL (a local remote is a path)
/// and the error's words as in the document, unless `--private`.
fn csv_text(g: &Gathered, a: &ScanArgs, svc: &Services) -> String {
    let v = view(&g.git, svc);
    let shown = Shown::new(a.private, &g.given);
    let rows: Vec<&Row> = crate::model::order(&g.rows, a.sort).into_iter().map(|i| &g.rows[i]).filter(|r| passes(r, &v, a)).collect();
    let iso = |t: i64| svc.iso(t * 1000).unwrap_or_default();
    crate::export::csv_with(&rows, &v, &(svc.csv_format)(), &iso, &|r, fs| {
        fs[0] = shown.text(&fs[0]);
        // Untracked files that were not counted (the look's cap) are unknown, never 0.
        if capped(r) {
            fs[8].clear();
        }
        // The host column and the URL: the account's folder masked wherever it stands.
        fs[17] = shown.url(&fs[17]);
        fs[18] = shown.url(&shown.text(&fs[18]));
        fs[20] = mask_text(&fs[20], a.private);
    })
}

// ---------- show ----------

/// The one repo at a folder the caller named: the walk started there, depth 0, so a path is
/// handed to git only when it is a repo's own folder (and passes the reach's checks).
fn one_repo(v: &OsStr, svc: &Services) -> Result<(Checked, Found), Failure> {
    let c = given_folder(v, "repo", svc)?;
    let w = svc.engine.walk(&[c.as_path().to_path_buf()], 0, &AtomicBool::new(false), &|_| {});
    let want = crate::walk::normalize_root(c.as_path());
    let found = w.found.into_iter().find(|f| f.path.as_os_str().eq_ignore_ascii_case(want.as_os_str()));
    match found {
        Some(f) => Ok((c, f)),
        None => Err(Failure::new("not_found", "That folder is not a git repository itself.").with_state("not_a_repo").with_path(Path::new(v))),
    }
}

fn show(repo: &OsStr, private: bool, svc: &Services) -> Result<J, Failure> {
    let (c, found) = one_repo(repo, svc)?;
    let git = find_git(svc);
    let info = match git.git() {
        Some(g) => svc.engine.read(g, &found),
        None => Info::failed(crate::read::Failure::new("git not found")),
    };
    let row = Row { found, info: Some(info), fetch: FetchState::Idle };
    let v = view(&git, svc);
    let shown = Shown::new(private, std::slice::from_ref(&c));
    let info = row.info.as_ref().expect("read above");
    let list = |items: Vec<J>| {
        let total = items.len();
        (J::Arr(items.into_iter().take(LIST_MAX).collect()), J::from(total))
    };
    let (branches, branches_total) = list(info.branches.as_ref().map(|b| b.iter().map(|x| obj! { "name" => outside(&x.name), "upstream" => x.upstream.as_deref().map(outside), "ahead" => x.ahead, "behind" => x.behind, "gone" => x.gone }).collect::<Vec<J>>()).unwrap_or_default());
    let (worktrees, worktrees_total) = list(
        info.worktrees
            .as_ref()
            .map(|w| w.iter().map(|x| obj! { "path" => outside(&shown.text(&x.path.replace('/', "\\"))), "branch" => x.branch.as_deref().map(|b| outside(b.strip_prefix("refs/heads/").unwrap_or(b))), "detached" => x.detached, "bare" => x.bare, "locked" => x.locked.as_deref().map(outside), "prunable" => x.prunable.as_deref().map(outside) }).collect::<Vec<J>>())
            .unwrap_or_default(),
    );
    let (submodules, submodules_total) = list(info.submodules.iter().map(|s| obj! { "path" => outside(&s.path), "initialised" => s.initialised }).collect());
    let (remotes, remotes_total) = list(
        info.remotes
            .as_ref()
            .map(|r| {
                r.iter()
                    .map(|x| {
                        let (host, url) = remote_url(&x.url, &shown);
                        obj! { "name" => outside(&x.name), "host" => host, "url" => url }
                    })
                    .collect::<Vec<J>>()
            })
            .unwrap_or_default(),
    );
    let cfg = &info.config;
    let config = obj! {
        "checked" => cfg.problem.is_none() && cfg.off.is_none() && row.found.kind.readable(),
        "filters" => J::Arr(cfg.filters.iter().take(LIST_MAX).map(|f| J::from(outside(f))).collect()),
        "fetch_commands" => J::Arr(cfg.fetch_commands.iter().map(|f| J::from(f.as_str())).collect()),
        "fetch_settings" => J::Arr(cfg.fetch_settings.iter().map(|f| J::from(f.as_str())).collect()),
    };
    let dubious = info.dubious.as_ref().map(|d| {
        // The ready line that switches git's ownership check off for this repo, and its owner:
        // with --private only; the state code says enough without it.
        let mut j = obj! { "command" => (private && !d.command.is_empty()).then(|| shown.text(&d.command)) };
        if private {
            j.set("owner", outside(&d.owner));
        }
        j
    });
    let repo_json = row_json(&row, &v, &shown, None, svc);
    let (locks, locks_more) = (repo_json.get("locks").cloned().unwrap_or(J::Arr(vec![])), repo_json.get("locks_more").cloned().unwrap_or(J::Bool(false)));
    let state = state_word(&row, &v);
    // No remote: nothing in it is anywhere but on this PC, whatever its state says. A detached
    // HEAD: its commits may be on no branch, which no ahead count shows. A submodule's is said
    // plainly: git leaves every submodule so, and git was asked whether its commit is on a remote.
    let unpushed_why = if row.no_remote() {
        Some("It has no remote, so nothing in it is pushed anywhere.")
    } else if on_detached_head(&row) && matches!(row.found.kind, RepoKind::Submodule { .. }) {
        Some(match row.submodule_head() {
            Some(OnRemote::Yes) => "A submodule's HEAD is detached, as git leaves it.",
            Some(OnRemote::No) => "Its HEAD is detached, and its commit is on no remote branch or tag.",
            _ => "Its HEAD is detached, and git did not say whether its commit is on a remote.",
        })
    } else if on_detached_head(&row) {
        Some("Its HEAD is detached, so its commits may be on no branch and not pushed anywhere.")
    } else if row.push_unknown() {
        Some("A branch's upstream is gone, and git did not say whether its commits are on a remote.")
    } else {
        None
    };
    let mut s = match state {
        "clean" => match unpushed_why {
            Some(why) => format!("Clean. {why}"),
            None => "Clean and pushed.".to_string(),
        },
        "own_work" => "Has work of its own: changes, commits not pushed, or it is behind.".to_string(),
        "attention" if crate::model::row_state(&row, &v) == 1 => {
            let rest = match unpushed_why {
                Some(why) => format!("Nothing else in it is changed. {why}"),
                None => "Nothing else in it is changed or waiting to be pushed.".to_string(),
            };
            format!("Its untracked files were not counted (the working tree is too big to look through first), so it is not called clean. {rest}")
        }
        "attention" => "Needs attention: an operation is half done, there are conflicts, or its upstream is gone.".to_string(),
        _ => "It could not be read.".to_string(),
    };
    if row.files_unchecked() {
        s.truncate(s.len() - 1);
        s.push_str("; its LFS or filtered files were not checked.");
    }
    let c = Counts::of(std::slice::from_ref(&row), &v);
    if c.dirty > 0 || c.unpushed > 0 || c.behind > 0 {
        let st = info.status.as_ref().ok();
        let changes = st.map_or(0, |s| s.staged + s.unstaged + s.untracked + s.conflicts);
        s.push_str(&format!(" {changes} changed files, {} ahead, {} behind, {} other branches not pushed.", row.ahead(), row.behind(), row.other_unpushed()));
    }
    if row.submodule_head() == Some(OnRemote::No)
        && let Some(why) = unpushed_why
    {
        s.push_str(&format!(" {why}"));
    }
    let (git_j, problem) = git_json(&git, &shown);
    s.push_str(not_read_words(svc));
    let [passed, passed_total] = git_passed_json(svc, &shown);
    Ok(J::result(
        s,
        vec![
            ("git", git_j),
            ("git_problem", problem),
            ("git_refused", git_refused_json(&git, &shown)),
            passed,
            passed_total,
            ("saved", J::from(svc.saved().state)),
            ("repo", repo_json),
            ("branches", branches),
            ("branches_total", branches_total),
            ("worktrees", worktrees),
            ("worktrees_total", worktrees_total),
            ("submodules", submodules),
            ("submodules_total", submodules_total),
            ("remotes", remotes),
            ("remotes_total", remotes_total),
            ("config", config),
            ("lfs", J::from(info.lfs)),
            ("filtered", J::from(info.filtered)),
            ("dubious", dubious.unwrap_or(J::Null)),
            ("locks", locks),
            ("locks_more", locks_more),
            ("withheld", core::withheld(private, WITHHELD)),
        ],
    ))
}

// ---------- roots ----------

fn roots(suggest: bool, private: bool, svc: &Services) -> J {
    let shown = Shown::new(private, &[]);
    let saved = svc.saved();
    let list: Vec<J> = saved
        .roots
        .iter()
        .map(|(kept, path)| {
            let state = match path {
                None => "unreadable",
                Some(p) => match guard::check_path(p, &svc.cwd, svc) {
                    Err(r) => r.word(),
                    Ok(c) => folder_state(&c, svc),
                },
            };
            let text = path.as_deref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| kept.clone());
            obj! { "path" => shown.text(&text), "state" => state }
        })
        .collect();
    let ok = list.iter().filter(|j| j.get("state").and_then(J::as_str) == Some("ok")).count();
    let mut s = match (saved.state, list.len()) {
        ("read", 0) | ("none", _) => "VibeRepos has no saved roots yet.".to_string(),
        ("read", n) => format!("{n} saved root{}, {ok} of them a folder that is there.", if n == 1 { "" } else { "s" }),
        _ => "VibeRepos' settings file could not be used, so no saved roots were read.".to_string(),
    };
    let mut rest = vec![("saved", J::from(saved.state)), ("roots_total", J::from(list.len())), ("roots", J::Arr(list))];
    if suggest {
        let stop = AtomicBool::new(false);
        let limit = Limit { svc, deadline_ms: (svc.now_ms)() + SUGGEST_MS as i64, stop: &stop, timed_out: AtomicBool::new(false) };
        let mut found: Vec<String> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for c in svc.engine.candidates() {
            let key = c.to_string_lossy().to_lowercase();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            if limit.over() {
                break;
            }
            let Ok(checked) = guard::check_path(&c, &svc.cwd, svc) else { continue };
            if folder_state(&checked, svc) != "ok" {
                continue;
            }
            let cancel = AtomicBool::new(false);
            let done = AtomicBool::new(false);
            let held = std::thread::scope(|sc| {
                sc.spawn(|| {
                    while !done.load(Ordering::SeqCst) {
                        if limit.over() {
                            cancel.store(true, Ordering::SeqCst);
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                });
                let h = svc.engine.holds_a_repo(checked.as_path(), &cancel);
                done.store(true, Ordering::SeqCst);
                h
            });
            if held {
                found.push(shown.text(&checked.shown().to_string_lossy()));
            }
        }
        let cut = limit.timed_out.load(Ordering::SeqCst);
        s.push_str(&format!(" {} usual folder{} hold{} a repository{}.", found.len(), if found.len() == 1 { "" } else { "s" }, if found.len() == 1 { "s" } else { "" }, if cut { " (the look stopped at its 20 seconds)" } else { "" }));
        rest.push(("suggestions", J::Arr(found.into_iter().map(J::from).collect())));
        rest.push(("suggest_cut", J::from(cut)));
    }
    rest.push(("withheld", core::withheld(private, WITHHELD)));
    J::result(s, rest)
}

// ---------- fetch ----------

/// One repo's fetch, as the document says it.
#[derive(Clone, Debug)]
struct Fetch {
    result: &'static str,
    why: Option<&'static str>,
    says: Option<String>,
}

/// What a fetch came to: git, the caller's own folders, the walk, the rows and fetches, the time.
type FetchAll = (gitexe::Found, Vec<Checked>, Walked, FetchDone, u64);

/// One fetch group's answer: how its fetch ended, and its repos read again.
type GroupDone = (Fetch, Vec<Info>);

/// A fetch's rows and counts.
struct FetchDone {
    rows: Vec<Row>,
    fetches: Vec<Fetch>,
    cut: Option<&'static str>,
    /// The saved roots and how long their walk and reads took, when no repo was named.
    walk: Option<(Vec<RootRow>, u64)>,
}

/// The repos to fetch: the ones named (each the repo at that folder, or refused) or every one
/// under the saved roots; read (as scan reads them), then fetched four at a time, once per common
/// git folder, with the window's rule (and its re-check right before each fetch); each fetched
/// repo read again. No new fetch starts once `limit` says stop.
fn fetch_all(a: &FetchArgs, limit: &Limit, going: &Going, svc: &Services) -> Result<FetchAll, Failure> {
    let started = (svc.now_ms)();
    let mut given = Vec::new();
    let (found, walked) = if a.repos.is_empty() {
        let roots = pick_roots(&[], svc)?;
        let git = find_git(svc);
        if git.git().is_none() {
            return Err(git_refusal(&git));
        }
        let mut g = gather(roots, git, limit, going, svc);
        let rows = std::mem::take(&mut g.rows);
        let mut all = finish_fetch(g.git, rows, g.walked, Vec::new(), limit, going, svc, started)?;
        // A walk cut short (its time limit, stop, or 200 000 folders) left repos unseen: the
        // fetch is partial even when every repo it found was fetched, or none was found.
        if all.3.cut.is_none_or(|c| c == "failed_items")
            && let Some(c) = g.cut
        {
            all.3.cut = Some(c);
        }
        all.3.walk = Some((g.roots, g.ms));
        return Ok(all);
    } else {
        let mut v = Vec::new();
        for r in &a.repos {
            let (c, f) = one_repo(r, svc)?;
            given.push(c);
            if !v.iter().any(|x: &Found| x.path.as_os_str().eq_ignore_ascii_case(f.path.as_os_str())) {
                v.push(f);
            }
        }
        (v, Walked::default())
    };
    let git = find_git(svc);
    if git.git().is_none() {
        return Err(git_refusal(&git));
    }
    going.found.store(found.len(), Ordering::SeqCst);
    let infos = read_all(&found, git.git(), limit, going, svc);
    let rows: Vec<Row> = found.into_iter().zip(infos).map(|(f, i)| Row { found: f, info: i, fetch: FetchState::Idle }).collect();
    finish_fetch(git, rows, walked, given, limit, going, svc, started)
}

#[allow(clippy::too_many_arguments)]
fn finish_fetch(git: gitexe::Found, mut rows: Vec<Row>, walked: Walked, given: Vec<Checked>, limit: &Limit, going: &Going, svc: &Services, started: i64) -> Result<FetchAll, Failure> {
    let Some(g) = git.git().cloned() else { return Err(git_refusal(&git)) };
    let v = view(&git, svc);
    let mut fetches: Vec<Fetch> = vec![Fetch { result: "not_started", why: None, says: None }; rows.len()];
    // Groups: one fetch per common git folder (worktrees share their repo's refs).
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        if r.info.is_none() {
            fetches[i].why = Some(limit.why());
            continue;
        }
        if let Some(why) = fetch_skip(r, &v) {
            fetches[i] = Fetch { result: "skipped", why: Some(why), says: None };
            continue;
        }
        let k = r.found.common.as_ref().unwrap_or(&r.found.path).to_string_lossy().to_lowercase();
        match groups.iter_mut().find(|x| x.0 == k) {
            Some(x) => x.1.push(i),
            None => groups.push((k, vec![i])),
        }
    }
    let results: Vec<Mutex<Option<GroupDone>>> = groups.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..POOL.min(groups.len().max(1)) {
            s.spawn(|| {
                loop {
                    if limit.over() {
                        return;
                    }
                    let k = next.fetch_add(1, Ordering::SeqCst);
                    let Some((_, members)) = groups.get(k) else { return };
                    // The main repo when it is among them: git writes FETCH_HEAD in the git
                    // folder of the worktree it runs in, and only the main one's is every member's.
                    let lead = members.iter().map(|&m| &rows[m].found).find(|f| f.owns_common()).unwrap_or(&rows[members[0]].found);
                    let f = match svc.engine.fetch(&g, lead) {
                        Fetched::Fetched => Fetch { result: "fetched", why: None, says: None },
                        Fetched::Failed(f) if f.short.starts_with("timed out") => Fetch { result: "failed", why: Some("timed_out"), says: None },
                        Fetched::Failed(f) => Fetch { result: "failed", why: Some(crate::fetch::code(&f.full)), says: Some(git_says(&f.full)) },
                        // The person's own git settings rewrite a remote (git asked first).
                        Fetched::Skipped(w) if w == crate::fetch::REWRITTEN => Fetch { result: "skipped", why: Some("rewritten_by_settings"), says: None },
                        // A remote named with a leading `-` (never handed to git).
                        Fetched::Skipped(w) if w == crate::fetch::DASH_NAME => Fetch { result: "skipped", why: Some("dash_remote"), says: None },
                        Fetched::Skipped(w) if w == crate::fetch::ALL_SKIPPED => Fetch { result: "skipped", why: Some("skip_fetch_all"), says: None },
                        // Its config changed since the read (the engine checks again right before).
                        Fetched::Skipped(_) => Fetch { result: "skipped", why: Some("config_changed"), says: None },
                    };
                    let again: Vec<Info> = members.iter().map(|&m| svc.engine.read(&g, &rows[m].found)).collect();
                    *results[k].lock().unwrap_or_else(|e| e.into_inner()) = Some((f, again));
                    going.fetched.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
    });
    for ((_, members), res) in groups.iter().zip(results) {
        match res.into_inner().unwrap_or_else(|e| e.into_inner()) {
            Some((f, again)) => {
                for (&m, info) in members.iter().zip(again) {
                    fetches[m] = f.clone();
                    rows[m].info = Some(info);
                }
            }
            None => {
                for &m in members {
                    fetches[m] = Fetch { result: "not_started", why: Some(limit.why()), says: None };
                }
            }
        }
    }
    let failed = fetches.iter().any(|f| f.result == "failed");
    let not_started = fetches.iter().any(|f| f.result == "not_started");
    let cut = if not_started { Some(limit.why()) } else if failed { Some("failed_items") } else { None };
    let ms = ((svc.now_ms)() - started).max(0) as u64;
    Ok((git, given, walked, FetchDone { rows, fetches, cut, walk: None }, ms))
}

/// Fetching another remote does not refresh this branch's upstream.
fn checked_upstream(r: &Row, f: &Fetch) -> bool {
    let Some(i) = &r.info else { return false };
    let Ok(s) = &i.status else { return false };
    let Some(upstream) = &s.upstream else { return false };
    f.result == "fetched" && s.ab.is_some() && !i.config.skip_fetch_all.iter().any(|name| upstream.strip_prefix(name.as_str()).is_some_and(|tail| tail.starts_with('/')))
}

/// A fetch's counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FetchCounts {
    repos: u64,
    attempted: u64,
    fetched: u64,
    failed: u64,
    skipped: u64,
    not_started: u64,
    behind: u64,
    // Older run files did not distinguish unchecked upstreams.
    unknown: Option<u64>,
}

impl FetchCounts {
    fn of(d: &FetchDone) -> FetchCounts {
        let mut c = FetchCounts { repos: d.rows.len() as u64, ..FetchCounts::default() };
        let mut unknown = 0;
        for (r, f) in d.rows.iter().zip(&d.fetches) {
            match f.result {
                "fetched" => c.fetched += 1,
                "failed" => c.failed += 1,
                "skipped" => c.skipped += 1,
                _ => c.not_started += 1,
            }
            if checked_upstream(r, f) {
                c.behind += u64::from(r.behind() > 0);
            } else if f.result != "skipped" {
                unknown += 1;
            }
        }
        c.unknown = Some(unknown);
        c.attempted = c.fetched + c.failed;
        c
    }

    fn json(&self) -> J {
        obj! { "repos" => self.repos, "attempted" => self.attempted, "fetched" => self.fetched, "failed" => self.failed, "skipped" => self.skipped, "not_started" => self.not_started, "behind" => self.behind, "unknown" => self.unknown }
    }

    /// "Fetched 29 of 31: 2 failed. 4 repos are behind now. 9 skipped."
    fn words(&self, whys: &[&'static str]) -> String {
        if self.attempted == 0 && self.not_started == 0 {
            return match self.repos {
                0 => "No repository to fetch.".into(),
                1 => "Nothing was fetched: the 1 repo was skipped.".into(),
                n => format!("Nothing was fetched: all {n} repos were skipped."),
            };
        }
        let mut s = format!("Fetched {} of {}", self.fetched, self.attempted + self.not_started);
        if self.failed > 0 {
            let mut counted: Vec<(&str, usize)> = Vec::new();
            for w in whys {
                match counted.iter_mut().find(|x| x.0 == *w) {
                    Some(x) => x.1 += 1,
                    None => counted.push((w, 1)),
                }
            }
            let detail: Vec<String> = counted.iter().map(|(w, n)| format!("{n} {w}")).collect();
            if detail.is_empty() {
                s.push_str(&format!(": {} failed", self.failed));
            } else {
                s.push_str(&format!(": {} failed ({})", self.failed, detail.join(", ")));
            }
        }
        s.push('.');
        if self.not_started > 0 {
            s.push_str(&format!(" {} not started.", self.not_started));
        }
        s.push_str(&match self.behind {
            0 if self.unknown == Some(0) && self.fetched > 0 => " None of them is behind now.".to_string(),
            0 => String::new(),
            1 => " 1 repo is behind now.".to_string(),
            n => format!(" {n} repos are behind now."),
        });
        if let Some(n) = self.unknown && n > 0 {
            s.push_str(&format!(" Could not check whether {n} {} behind.", if n == 1 { "repo is" } else { "repos are" }));
        }
        if self.skipped > 0 {
            s.push_str(&format!(" {} skipped.", self.skipped));
        }
        s
    }
}

/// The order a fetch lists its repos in, so a cut at --limit keeps the failures: failed first,
/// then not started, fetched, skipped; by path within each.
fn fetch_order(d: &FetchDone) -> Vec<usize> {
    let mut order: Vec<usize> = (0..d.rows.len()).collect();
    let rank = |f: &Fetch| match f.result {
        "failed" => 0,
        "not_started" => 1,
        "fetched" => 2,
        _ => 3,
    };
    order.sort_by(|&x, &y| rank(&d.fetches[x]).cmp(&rank(&d.fetches[y])).then_with(|| crate::model::ordinal_cmp(&crate::walk::units(&d.rows[x].found.path), &crate::walk::units(&d.rows[y].found.path))));
    order
}

fn fetch_result(git: &gitexe::Found, given: &[Checked], walked: &Walked, d: &FetchDone, a: &FetchArgs, svc: &Services) -> J {
    let shown = Shown::new(a.private, given);
    let counts = FetchCounts::of(d);
    let whys: Vec<&'static str> = d.fetches.iter().filter(|f| f.result == "failed").filter_map(|f| f.why).collect();
    let list: Vec<J> = fetch_order(d)
        .iter()
        .map(|&i| {
            let (r, f) = (&d.rows[i], &d.fetches[i]);
            let (path, lossy) = shown.path(&r.found.path);
            let mut j = obj! { "path" => path, "name" => outside(&r.found.name()), "result" => f.result, "why" => f.why, "git_says" => f.says.as_deref().map(|s| mask_text(s, a.private)), "upstream" => if checked_upstream(r, f) { upstream_of(r) } else { J::Null } };
            if lossy {
                j.set("lossy", true);
            }
            j
        })
        .collect();
    let total = list.len();
    let (kept, _, more) = core::cap_list(list, a.limit);
    let (git_j, _) = git_json(git, &shown);
    let mut s = cut_words(d.cut.filter(|c| *c != "failed_items"), "fetch");
    s.push_str(&counts.words(&whys));
    s.push_str(&unread_sentence(&Counts::default().unread(d.walk.as_ref().map_or(&[], |w| &w.0), walked)));
    s.push_str(&odd_words(walked));
    s.push_str(not_read_words(svc));
    let [passed, passed_total] = git_passed_json(svc, &shown);
    let mut fields = vec![("git", git_j), passed, passed_total, ("saved", J::from(svc.saved().state))];
    // Over the saved roots: each root's state and the walk, as scan gives them.
    if let Some((roots, ms)) = &d.walk {
        fields.push(("roots", roots_json(roots, &shown)));
        fields.push(("walked", walked_json(walked, *ms)));
    }
    fields.extend([("counts", counts.json()), ("fetched", J::Arr(kept)), ("fetched_total", J::from(total)), ("more", J::from(more)), ("withheld", core::withheld(a.private, WITHHELD))]);
    J::result(s, fields)
}

fn fetch_now(a: &FetchArgs, svc: &Services) -> Outcome<J> {
    let stop = AtomicBool::new(false);
    let limit = Limit { svc, deadline_ms: (svc.now_ms)() + FETCH_MS as i64, stop: &stop, timed_out: AtomicBool::new(false) };
    match fetch_all(a, &limit, &Going::default(), svc) {
        Err(f) => Outcome::fail(f),
        Ok((git, given, walked, d, _)) => Outcome { result: Some(fetch_result(&git, &given, &walked, &d, a, svc)), error: cut_failure(d.cut, "fetch") },
    }
}

// ---------- background runs: the run file's own report ----------

/// One repo as a run file keeps it: its path, code words and numbers only (no branch names,
/// subjects, URLs or git's words).
#[derive(Clone, Debug, PartialEq)]
struct RunRow {
    path: String,
    kind: &'static str,
    state: &'static str,
    error: Option<&'static str>,
    /// staged, unstaged, untracked (None: not counted, the look's cap), conflicts.
    changes: Option<[Option<u64>; 4]>,
    ahead: u64,
    behind: u64,
    stashes: u64,
    operation: Option<&'static str>,
    fetch: Option<(&'static str, Option<&'static str>)>,
}

/// A background run's answer as it stands: the numbers only, from which `json` writes the document
/// and `summary` the words (also when `status` rebuilds it from a run file).
#[derive(Clone, Debug, PartialEq)]
struct RunReport {
    command: &'static str,
    state: Option<RunState>,
    run: Option<RunMeta>,
    folders: u64,
    found: u64,
    read: u64,
    fetched_so_far: u64,
    counts: Option<Counts>,
    fetch: Option<FetchCounts>,
    rows: Vec<RunRow>,
    rows_total: u64,
    cut: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq)]
struct RunMeta {
    id: String,
    file: PathBuf,
    pid: Option<u32>,
    pid_started: Option<i64>,
    from: String,
}

fn counts_j(c: &Counts) -> J {
    c.json()
}

impl RunReport {
    fn json(&self) -> J {
        let mut v: Vec<(&str, J)> = vec![("command", J::from(self.command))];
        if let Some(s) = self.state {
            v.push(("state", J::from(s.word())));
        }
        if let Some(m) = &self.run {
            let (file, lossy) = core::lossy_os(m.file.as_os_str());
            let mut run = obj! { "id" => m.id.as_str(), "file" => file, "pid" => m.pid, "pid_started" => m.pid_started, "from" => m.from.as_str() };
            if lossy {
                run.set("lossy", true);
            }
            v.push(("run", run));
        }
        v.push(("progress", obj! { "folders" => self.folders, "found" => self.found, "read" => self.read, "fetched" => self.fetched_so_far }));
        v.push(("counts", self.counts.as_ref().map_or(J::Null, counts_j)));
        if self.command == "fetch" {
            v.push(("fetch_counts", self.fetch.as_ref().map_or(J::Null, FetchCounts::json)));
        }
        let rows = self
            .rows
            .iter()
            .map(|r| {
                obj! {
                    "path" => r.path.as_str(),
                    "kind" => r.kind,
                    "state" => r.state,
                    "error" => r.error,
                    "changes" => r.changes.map_or(J::Null, |c| obj! { "staged" => c[0], "unstaged" => c[1], "untracked" => c[2], "conflicts" => c[3] }),
                    "ahead" => r.ahead,
                    "behind" => r.behind,
                    "stashes" => r.stashes,
                    "operation" => r.operation,
                    "fetch" => r.fetch.map_or(J::Null, |(res, why)| obj! { "result" => res, "why" => why }),
                }
            })
            .collect();
        v.push(("repos", J::Arr(rows)));
        v.push(("repos_total", J::from(self.rows_total)));
        v.push(("more", J::from(self.rows_total > self.rows.len() as u64)));
        v.push(("cut", J::from(self.cut)));
        J::result(self.summary(), v)
    }

    /// One or two plain sentences, from the numbers and codes alone. A run that failed or was
    /// stopped says so first; a going one speaks of the run so far.
    fn summary(&self) -> String {
        let what = self.command;
        let going = matches!(self.state, Some(RunState::Waiting | RunState::Running));
        let head = match self.state {
            Some(RunState::Failed) if self.found == 0 => return format!("The {what} failed before it found a repository."),
            Some(RunState::Stopped) if self.found == 0 => return format!("The {what} was stopped before it found a repository."),
            Some(RunState::Failed) => format!("The {what} failed after reading {} of {} repos. ", self.read, self.found),
            Some(RunState::Stopped) => format!("The {what} was stopped after reading {} of {} repos. ", self.read, self.found),
            _ => String::new(),
        };
        if going {
            return match (what, self.found) {
                (_, 0) if self.folders == 0 => format!("The {what} has not begun yet."),
                ("fetch", _) if self.fetched_so_far > 0 => format!("So far {} repos found, {} read, {} fetched.", self.found, self.read, self.fetched_so_far),
                _ => format!("So far {} folders looked at, {} repos found, {} read.", self.folders, self.found, self.read),
            };
        }
        let body = match (&self.fetch, &self.counts) {
            (Some(f), _) if what == "fetch" => f.words(&self.rows.iter().filter_map(|r| r.fetch).filter(|(res, _)| *res == "failed").filter_map(|(_, why)| why).collect::<Vec<_>>()) + &self.counts.as_ref().map(unread_sentence).unwrap_or_default(),
            (_, Some(c)) => c.words(),
            _ => format!("{} repos found, {} read.", self.found, self.read),
        };
        let cut = if matches!(self.state, Some(RunState::Failed | RunState::Stopped)) { String::new() } else { cut_words(self.cut.filter(|c| *c != "failed_items"), what) };
        format!("{head}{cut}{body}")
    }
}

fn run_row(r: &Row, v: &View, shown: &Shown, not_read: Option<&'static str>, fetch: Option<&Fetch>) -> RunRow {
    let status = r.info.as_ref().and_then(|i| i.status.as_ref().ok());
    RunRow {
        path: shown.path(&r.found.path).0,
        kind: row_kind(r),
        state: state_word(r, v),
        error: error_of(r, v, not_read).map(|e| e.0),
        changes: status.map(|s| [Some(u64::from(s.staged)), Some(u64::from(s.unstaged)), (!capped(r)).then_some(u64::from(s.untracked)), Some(u64::from(s.conflicts))]),
        ahead: u64::from(r.ahead()),
        behind: u64::from(r.behind()),
        stashes: status.map_or(0, |s| u64::from(s.stash)),
        operation: r.info.as_ref().and_then(|i| i.op.as_ref().ok().copied().flatten()).map(op_word),
        fetch: fetch.map(|f| (f.result, f.why)),
    }
}

// ---------- start, the background copy, status, stop, runs ----------

/// The local time now as `YYYYMMDD-HHMMSS` (a run id's start).
fn stamp(svc: &Services) -> String {
    let now = (svc.now_ms)();
    let off = (svc.offset)(now.div_euclid(1000)).unwrap_or(0);
    let local = now.div_euclid(1000) + i64::from(off) * 60;
    let (y, m, d) = core::civil_from_days(local.div_euclid(86_400));
    let s = local.rem_euclid(86_400);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn empty_report(command: &'static str, state: RunState, run: Option<RunMeta>) -> RunReport {
    RunReport { command, state: Some(state), run, folders: 0, found: 0, read: 0, fetched_so_far: 0, counts: None, fetch: None, rows: Vec::new(), rows_total: 0, cut: None }
}

/// `start scan|fetch [its arguments]`: the job detached. Its paths are checked here first, so a
/// refused one is refused at once (the copy checks them again).
fn start_job(job: &Job, copy: Vec<OsString>, call: &Call, svc: &Services) -> Result<J, Failure> {
    match job {
        Job::Scan(a) => {
            pick_roots(&a.roots, svc)?;
        }
        Job::Fetch(a) => {
            if a.repos.is_empty() {
                pick_roots(&[], svc)?;
            }
            for r in &a.repos {
                one_repo(r, svc)?;
            }
        }
    }
    svc.make_data_root()?;
    let cfg = svc.runs_config();
    let host = RunHost { svc };
    let from = svc.iso((svc.now_ms)()).unwrap_or_default();
    let out = call.file("--out");
    let shown_out = out.map(|o| o.path.shown());
    let command = job.command();
    let first = |id: &str, file: &Path| {
        let meta = RunMeta { id: id.to_string(), file: shown_out.clone().unwrap_or_else(|| file.to_path_buf()), pid: None, pid_started: None, from: from.clone() };
        run_document(command, &empty_report(command, RunState::Waiting, Some(meta)).json(), None).into_bytes()
    };
    let args = |_: &str, _: &Path| copy.clone();
    let place = out.map(|o| (o.path.as_path(), call.overwrite));
    let s = cli_runs::start(&cfg, &host, cli_runs::Detach { place, stamp: stamp(svc), first: &first, args: &args })?;
    let file = shown_out.unwrap_or_else(|| s.file.clone());
    let (file_text, lossy) = core::lossy_os(file.as_os_str());
    let mut run = obj! { "id" => s.id.as_str(), "file" => file_text, "pid" => s.pid, "pid_started" => s.pid_started, "from" => from.as_str() };
    if lossy {
        run.set("lossy", true);
    }
    let summary = match job {
        Job::Scan(_) => "A background scan has begun.".to_string(),
        Job::Fetch(a) if a.repos.is_empty() => "A background fetch of every repository under the saved roots has begun.".to_string(),
        Job::Fetch(a) => format!("A background fetch of {} repositor{} has begun.", a.repos.len(), if a.repos.len() == 1 { "y" } else { "ies" }),
    };
    Ok(J::result(summary, vec![("run", run)]))
}

/// A background run: its id, its run file, and what the machinery needs.
struct Live {
    id: String,
    file: PathBuf,
    meta: RunMeta,
    cfg: cli_runs::Config,
}

impl Live {
    fn save(&self, command: &'static str, report: &RunReport, error: Option<&Failure>) {
        let result = report.json();
        let doc = run_document(command, &result, error);
        // What a panic marks failed from now on (the whole result, as saved).
        *LIVE_RUN.lock().unwrap_or_else(|e| e.into_inner()) = Some((command, result));
        let _ = cli_runs::save(&self.file, doc.as_bytes());
    }
}

/// The background copy: `_detached <id> <file> scan|fetch <its line>`. Its document goes to its run
/// file; stdout is nobody's. Its own checks first (the roots or repos must still pass), then it
/// takes over only the file `start` prepared, holding its lock and the slot (`cli_runs::take_over`).
fn detached(id: String, file: PathBuf, job: &Job, svc: &Services) -> Outcome<J> {
    let cfg = svc.runs_config();
    let host = RunHost { svc };
    let command = job.command();
    let refuse_start = |f: &Failure| {
        let mut r = cli_runs::Refusal::new(f.code, "The background run did not begin.");
        if let Some(s) = f.state {
            r = r.state(s);
        }
        cli_runs::refuse_start(&cfg, &id, &r);
    };
    let checked = match job {
        Job::Scan(a) => pick_roots(&a.roots, svc).map(|_| ()),
        Job::Fetch(a) => {
            if a.repos.is_empty() {
                pick_roots(&[], svc).map(|_| ())
            } else {
                a.repos.iter().try_for_each(|r| one_repo(r, svc).map(|_| ()))
            }
        }
    };
    if let Err(f) = checked {
        refuse_start(&f);
        return Outcome::fail(f);
    }
    let c = cli_runs::Child { id: id.clone(), file: file.clone(), command: command.into(), rest: Vec::new() };
    let taken = match cli_runs::take_over(&cfg, &host, &c, false) {
        Ok(t) => t,
        Err(f) => return Outcome::fail(f),
    };
    let shown = check(file.as_os_str(), "run file", svc).map(|k| k.shown()).unwrap_or_else(|_| file.clone());
    let meta = RunMeta { id: id.clone(), file: shown, pid: Some(std::process::id()), pid_started: cli_runs::own_start(), from: svc.iso((svc.now_ms)()).unwrap_or_default() };
    let live = Live { id: id.clone(), file: file.clone(), meta: meta.clone(), cfg: cfg.clone() };
    // Before its first save, the result a panic would mark: a whole one, with nothing yet.
    let first = empty_report(command, RunState::Running, Some(meta));
    *LIVE_RUN.lock().unwrap_or_else(|e| e.into_inner()) = Some((command, first.json()));
    #[cfg(feature = "dev-hooks")]
    if dev("detached") {
        panic!("a panic on purpose (VIBEREPOS_DEV_PANIC)");
    }
    live.save(command, &first, None);
    let (report, error) = run_job(job, &live, svc);
    let state = report.state.unwrap_or(RunState::Done);
    live.save(command, &report, error.as_ref());
    cli_runs::finish(&cfg, &id, state);
    let outcome = Outcome { result: Some(report.json()), error };
    drop(taken);
    outcome
}

/// The job itself, on a worker thread, while this thread saves the run file every 5 seconds and
/// passes a stop request on.
fn run_job(job: &Job, live: &Live, svc: &Services) -> (RunReport, Option<Failure>) {
    let command = job.command();
    let stop = AtomicBool::new(false);
    let deadline = (svc.now_ms)() + if command == "scan" { SCAN_BG_MS } else { FETCH_BG_MS } as i64;
    let limit = Limit { svc, deadline_ms: deadline, stop: &stop, timed_out: AtomicBool::new(false) };
    let going = Going::default();
    let done = AtomicBool::new(false);
    let progress = |state: RunState| RunReport {
        folders: going.folders.load(Ordering::SeqCst),
        found: going.found.load(Ordering::SeqCst) as u64,
        read: going.read.load(Ordering::SeqCst) as u64,
        fetched_so_far: going.fetched.load(Ordering::SeqCst) as u64,
        ..empty_report(command, state, Some(live.meta.clone()))
    };
    // A stop asked for before the job begins is heard before any work.
    if cli_runs::pending(&live.cfg, &live.id, "stop") {
        stop.store(true, Ordering::SeqCst);
    }
    let outcome = std::thread::scope(|s| {
        let worker = s.spawn(|| {
            let r = match job {
                Job::Scan(a) => match pick_roots(&a.roots, svc) {
                    Err(f) => Err(f),
                    Ok(roots) => {
                        let git = find_git(svc);
                        let g = gather(roots, git, &limit, &going, svc);
                        Ok(scan_report(&g, a, live, &going))
                    }
                },
                Job::Fetch(a) => fetch_all(a, &limit, &going, svc).map(|(git, given, walked, d, _)| fetch_report(&git, &given, &walked, &d, a, live, &going, svc)),
            };
            done.store(true, Ordering::SeqCst);
            r
        });
        let mut saved_at = (svc.now_ms)();
        while !done.load(Ordering::SeqCst) {
            if cli_runs::pending(&live.cfg, &live.id, "stop") {
                stop.store(true, Ordering::SeqCst);
            }
            let now = (svc.now_ms)();
            if now >= saved_at + SAVE_MS as i64 {
                live.save(command, &progress(RunState::Running), None);
                saved_at = now;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        worker.join().unwrap_or_else(|p| std::panic::resume_unwind(p))
    });
    match outcome {
        Err(f) => {
            let mut r = progress(RunState::Failed);
            r.cut = None;
            (r, Some(f))
        }
        Ok((mut r, error)) => {
            let stopped = stop.load(Ordering::SeqCst) && !limit.timed_out.load(Ordering::SeqCst);
            r.state = Some(if stopped { RunState::Stopped } else { RunState::Done });
            (r, error)
        }
    }
}

fn scan_report(g: &Gathered, a: &ScanArgs, live: &Live, going: &Going) -> (RunReport, Option<Failure>) {
    let v = View { git_missing: !matches!(g.git, gitexe::Found::Ok(_)), ..View::default() };
    let shown = Shown::new(a.private, &g.given);
    let order = crate::model::order(&g.rows, a.sort);
    let rows: Vec<RunRow> = order.iter().map(|&i| &g.rows[i]).filter(|r| passes(r, &v, a)).map(|r| run_row(r, &v, &shown, g.not_read, None)).collect();
    let total = rows.len() as u64;
    let report = RunReport {
        command: "scan",
        state: None,
        run: Some(live.meta.clone()),
        folders: g.walked.folders,
        found: g.rows.len() as u64,
        read: going.read.load(Ordering::SeqCst) as u64,
        fetched_so_far: 0,
        counts: Some(Counts::of(&g.rows, &v).unread(&g.roots, &g.walked)),
        fetch: None,
        rows: rows.into_iter().take(a.limit).collect(),
        rows_total: total,
        cut: g.cut,
    };
    (report, cut_failure(g.cut, "scan"))
}

#[allow(clippy::too_many_arguments)]
fn fetch_report(git: &gitexe::Found, given: &[Checked], walked: &Walked, d: &FetchDone, a: &FetchArgs, live: &Live, going: &Going, svc: &Services) -> (RunReport, Option<Failure>) {
    let v = view(git, svc);
    let shown = Shown::new(a.private, given);
    // Rows left unread say why as the run ended: its time limit or a stop.
    let not_read = d.cut.filter(|c| matches!(*c, "deadline" | "stopped"));
    // In the foreground's order, so the first --limit rows keep every failure.
    let rows: Vec<RunRow> = fetch_order(d).into_iter().map(|i| run_row(&d.rows[i], &v, &shown, not_read, Some(&d.fetches[i]))).collect();
    let total = rows.len() as u64;
    let report = RunReport {
        command: "fetch",
        state: None,
        run: Some(live.meta.clone()),
        folders: walked.folders,
        found: d.rows.len() as u64,
        read: going.read.load(Ordering::SeqCst) as u64,
        fetched_so_far: going.fetched.load(Ordering::SeqCst) as u64,
        counts: Some(Counts::of(&d.rows, &v).unread(d.walk.as_ref().map_or(&[], |w| &w.0), walked)),
        fetch: Some(FetchCounts::of(d)),
        rows: rows.into_iter().take(a.limit).collect(),
        rows_total: total,
        cut: d.cut,
    };
    (report, cut_failure(d.cut, "fetch"))
}

// ---------- rebuilding a run file (status, runs) ----------

type V = serde_json::Value;

fn u(v: &V, k: &str) -> Option<u64> {
    v.get(k)?.as_u64()
}

/// A count or null, as `Option`; None (outer) for a key missing or of another type.
fn opt_n(v: &V, k: &str) -> Option<Option<u64>> {
    match v.get(k)? {
        V::Null => Some(None),
        x => x.as_u64().map(Some),
    }
}

/// A word from a run file that must be one of `set` (as the static word).
fn one_of(v: &V, set: &[&'static str]) -> Option<&'static str> {
    let s = v.as_str()?;
    set.iter().copied().find(|w| *w == s)
}

/// A word or null.
fn opt_of(v: &V, set: &[&'static str]) -> Option<Option<&'static str>> {
    match v {
        V::Null => Some(None),
        x => one_of(x, set).map(Some),
    }
}

/// A path from a run file: what this app writes (a path as shown, maybe masked): at most 32 767
/// characters, none below U+0020 (a path may hold U+007F..U+009F).
fn path_of(v: &V) -> Option<String> {
    let s = v.as_str()?;
    (s.chars().count() <= PATH_CAP && !s.chars().any(|c| c < ' ')).then(|| s.to_string())
}

/// A time from a run file: one this app writes, or "".
fn time_of(v: &V) -> Option<String> {
    let s = v.as_str()?;
    (s.is_empty() || iso_ok(s)).then(|| s.to_string())
}

/// `2026-11-24T14:00:00+01:00` as `core::rfc3339_at` writes it.
fn iso_ok(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(|x| x.iter().all(u8::is_ascii_digit));
    b.len() == 25 && digits(0..4) && b[4] == b'-' && digits(5..7) && b[7] == b'-' && digits(8..10) && b[10] == b'T' && digits(11..13) && b[13] == b':' && digits(14..16) && b[16] == b':' && digits(17..19) && matches!(b[19], b'+' | b'-') && digits(20..22) && b[22] == b':' && digits(23..25)
}

impl Counts {
    fn from_value(v: &V) -> Option<Counts> {
        Some(Counts {
            repos: u(v, "repos")?,
            clean: u(v, "clean")?,
            dirty: u(v, "dirty")?,
            unpushed: u(v, "unpushed")?,
            behind: u(v, "behind")?,
            no_remote: u(v, "no_remote")?,
            // Not in a run file 0.2.5 wrote.
            detached: u(v, "detached").unwrap_or(0),
            push_unknown: u(v, "push_unknown").unwrap_or(0),
            attention: u(v, "attention")?,
            errors: u(v, "errors")?,
            not_read: u(v, "not_read")?,
            roots_unread: u(v, "roots_unread").unwrap_or(0),
            folders_unread: u(v, "folders_unread").unwrap_or(0),
            files_unchecked: u(v, "files_unchecked").unwrap_or(0),
        })
    }
}

impl FetchCounts {
    fn from_value(v: &V) -> Option<FetchCounts> {
        Some(FetchCounts { repos: u(v, "repos")?, attempted: u(v, "attempted")?, fetched: u(v, "fetched")?, failed: u(v, "failed")?, skipped: u(v, "skipped")?, not_started: u(v, "not_started")?, behind: u(v, "behind")?, unknown: u(v, "unknown") })
    }
}

impl RunRow {
    fn from_value(v: &V) -> Option<RunRow> {
        let changes = match v.get("changes")? {
            V::Null => None,
            c => Some([opt_n(c, "staged")?, opt_n(c, "unstaged")?, opt_n(c, "untracked")?, opt_n(c, "conflicts")?]),
        };
        let fetch = match v.get("fetch")? {
            V::Null => None,
            f => Some((one_of(f.get("result")?, RESULT_VALUES)?, opt_of(f.get("why")?, WHY_VALUES)?)),
        };
        Some(RunRow {
            path: path_of(v.get("path")?)?,
            kind: one_of(v.get("kind")?, KIND_VALUES)?,
            state: one_of(v.get("state")?, STATE_VALUES)?,
            error: opt_of(v.get("error")?, ERROR_VALUES)?,
            changes,
            ahead: u(v, "ahead")?,
            behind: u(v, "behind")?,
            stashes: u(v, "stashes")?,
            operation: opt_of(v.get("operation")?, OPERATION_VALUES)?,
            fetch,
        })
    }
}

impl RunReport {
    /// A run file's result, rebuilt from its typed fields (every one checked); None when it is
    /// not a VibeRepos scan's or fetch's document.
    fn from_value(doc: &V, cfg: &cli_runs::Config) -> Option<RunReport> {
        if doc.get("app")?.as_str()? != "viberepos" {
            return None;
        }
        let command = one_of(doc.get("command")?, &["scan", "fetch"])?;
        let r = doc.get("result")?;
        if one_of(r.get("command")?, &["scan", "fetch"])? != command {
            return None;
        }
        let state = cfg.state(r.get("state")?.as_str()?)?;
        let m = r.get("run")?;
        let run = RunMeta {
            id: m.get("id")?.as_str().filter(|s| cli_runs::is_id(s))?.to_string(),
            file: PathBuf::from(path_of(m.get("file")?)?),
            pid: match m.get("pid")? {
                V::Null => None,
                x => Some(u32::try_from(x.as_u64()?).ok()?),
            },
            pid_started: match m.get("pid_started")? {
                V::Null => None,
                x => Some(x.as_i64()?),
            },
            from: time_of(m.get("from")?)?,
        };
        let p = r.get("progress")?;
        let counts = match r.get("counts")? {
            V::Null => None,
            c => Some(Counts::from_value(c)?),
        };
        let fetch = match (command, r.get("fetch_counts")) {
            ("fetch", Some(V::Null)) => None,
            ("fetch", Some(f)) => Some(FetchCounts::from_value(f)?),
            ("fetch", None) => return None,
            _ => None,
        };
        let rows = r.get("repos")?.as_array().filter(|a| a.len() <= LIMIT_MAX as usize)?.iter().map(RunRow::from_value).collect::<Option<Vec<_>>>()?;
        Some(RunReport {
            command,
            state: Some(state),
            run: Some(run),
            folders: u(p, "folders")?,
            found: u(p, "found")?,
            read: u(p, "read")?,
            fetched_so_far: u(p, "fetched")?,
            counts,
            fetch,
            rows_total: u(r, "repos_total")?.max(rows.len() as u64),
            rows,
            cut: opt_of(r.get("cut")?, &["deadline", "folder_cap", "stopped", "failed_items"])?,
        })
    }

    /// The same from core's ordered value (the panic's mark: the last saved result).
    fn from_j(result: &J) -> Option<RunReport> {
        let text = serde_json::to_string(result).ok()?;
        let r: V = serde_json::from_str(&text).ok()?;
        let command = one_of(r.get("command")?, &["scan", "fetch"])?;
        let doc = serde_json::json!({ "app": "viberepos", "command": command, "result": r });
        RunReport::from_value(&doc, &cli_runs::Config::new("viberepos", PathBuf::new(), CHILD))
    }
}

/// A run file's own error, rebuilt: its code one of the contract's, its message replaced by ours,
/// its state a word VibeRepos declares; None (outer) when it has one that is not.
fn rebuilt_error(doc: &V) -> Option<Option<J>> {
    let Some(e) = doc.get("error") else { return Some(None) };
    let code = ["partial", "io", "internal", "refused", "busy", "not_found"].into_iter().find(|c| e.get("code").and_then(V::as_str) == Some(*c))?;
    let state = match e.get("state") {
        None => None,
        Some(s) => Some(word(s.as_str()?)?),
    };
    let message = match code {
        "partial" => "The run ended with part of its work not done.",
        "internal" => "The run failed.",
        _ => "The run did not finish as asked.",
    };
    let mut j = obj! { "code" => code, "message" => message };
    if let Some(s) = state {
        j.set("state", s);
    }
    Some(Some(j))
}

fn not_run_file(p: &Path) -> Failure {
    Failure::refused("That is not a VibeRepos run file.", "not_run_file").with_path(p)
}

/// A run whose copy is gone (killed, or ended by a crash the panic hook could not mark), settled
/// (`cli_runs::settle`: only once no copy holds the run's lock): its file rewritten from its
/// own typed fields with state failed and error io `ended_unfinished`. None when it could not be.
fn settle_dead(cfg: &cli_runs::Config, host: &RunHost, id: &str) -> Option<cli_runs::Settle> {
    let rewrite = |rf: &cli_runs::RunFile| -> cli_runs::Settled {
        let mut r = RunReport::from_value(&rf.doc, cfg).filter(|r| r.run.as_ref().is_some_and(|m| m.id == id))?;
        r.state = Some(RunState::Failed);
        let f = Failure::new("io", "The run's process ended before it finished.").with_state("ended_unfinished");
        Some((RunState::Failed, run_document(r.command, &r.json(), Some(&f)).into_bytes()))
    };
    cli_runs::settle(cfg, host, id, &rewrite).ok()
}

fn status(arg: &OsStr, svc: &Services) -> Result<J, Failure> {
    let cfg = svc.runs_config();
    let host = RunHost { svc };
    let mut st = cli_runs::status(&cfg, &host, arg)?;
    // A going run whose copy is gone, by its id: settled first (failed), and said so.
    let mut settled = false;
    if st.stale()
        && st.run.pid.is_some()
        && let cli_runs::Source::Id(id) = &st.source
        && matches!(settle_dead(&cfg, &host, id), Some(cli_runs::Settle::Rewritten(_)))
    {
        settled = true;
        st = cli_runs::status(&cfg, &host, arg)?;
    }
    let file = if st.source == cli_runs::Source::File { st.file.clone() } else { shown_place(&st.file, svc) };
    let mut report = RunReport::from_value(&st.run.doc, &cfg).ok_or_else(|| not_run_file(&file))?;
    if let Some(m) = report.run.as_mut() {
        m.file = file.clone();
    }
    let error = rebuilt_error(&st.run.doc).ok_or_else(|| not_run_file(&file))?;
    let mut result = report.json();
    if let Some(e) = error {
        result.set("error", e);
    }
    if st.stale() {
        result.set("stale", true);
    }
    if st.run.going {
        result.set("quiet_ms", st.run.quiet_ms());
    }
    if st.source == cli_runs::Source::File {
        result.set("source", "file");
    }
    if settled {
        result.set("settled", true);
    }
    Ok(result)
}

fn stop(id: &str, svc: &Services) -> Outcome<J> {
    let (cfg, host) = (svc.runs_config(), RunHost { svc });
    match cli_runs::stop(&cfg, &host, id) {
        // Its copy is gone without finishing: settled (failed), and that is the state it ended in.
        Err(f) if f.state == Some("gone") => match settle_dead(&cfg, &host, id) {
            Some(cli_runs::Settle::Rewritten(s) | cli_runs::Settle::Ended(s)) => Outcome::ok(J::result(stop_said(Some(s.word())), vec![("id", J::from(id)), ("state", J::from(s.word())), ("settled", J::from(true))])),
            _ => Outcome::fail(f),
        },
        Err(f) => Outcome::fail(f),
        Ok(cli_runs::Asked::Answer(state)) => {
            let state = svc.runs_config().state(&state).map(RunState::word);
            Outcome::ok(J::result(stop_said(state), vec![("id", J::from(id)), ("state", J::from(state))]))
        }
        Ok(cli_runs::Asked::Ended(s)) => Outcome::ok(J::result(stop_said(Some(s.word())), vec![("id", J::from(id)), ("state", J::from(s.word()))])),
        Ok(cli_runs::Asked::NoAnswer { state, quiet_ms }) => Outcome {
            result: Some(J::result("The run was asked to stop and has not finished yet.", vec![("id", J::from(id)), ("state", J::from(state.map(RunState::word))), ("quiet_ms", J::from(quiet_ms))])),
            error: Some(Failure::new("busy", "The run was asked to stop and has not finished within 10 seconds.").with_state("not_finished")),
        },
    }
}

/// `stop`'s summary: the state the run ended in, in words.
fn stop_said(state: Option<&str>) -> String {
    match state {
        Some(w) => format!("The run has ended: {w}."),
        None => "The run has ended.".to_string(),
    }
}

fn runs(limit: usize, svc: &Services) -> Result<J, Failure> {
    let cfg = svc.runs_config();
    let mut going = 0;
    let host = RunHost { svc };
    // A runs folder that cannot be held as itself (a link) is refused, never listed as empty; one
    // that is not there is no runs.
    let listing = cli_runs::list_checked(&cfg, &host, limit, |id, file, run, held| {
        // A going run whose copy is gone is settled as it is listed (`settle_dead`: failed).
        let rewritten = run.stale(held) && run.pid.is_some() && matches!(settle_dead(&cfg, &host, id), Some(cli_runs::Settle::Rewritten(_)));
        let run = if rewritten { cli_runs::read_run(&cfg, &host, file).ok()? } else { run };
        let stale = run.stale(cli_runs::held(&cfg, id));
        let r = RunReport::from_value(&run.doc, &cfg).filter(|r| r.run.as_ref().is_some_and(|m| m.id == id))?;
        going += usize::from(run.going && !stale);
        let from = r.run.as_ref().map(|m| m.from.clone()).unwrap_or_default();
        Some(obj! { "id" => id, "file" => core::lossy_os(shown_place(file, svc).as_os_str()).0, "command" => r.command, "state" => r.state.map(RunState::word), "stale" => stale, "from" => from, "repos" => r.found, "summary" => r.summary() })
    })?;
    Ok(runs_result(listing, going))
}

/// `runs`' result from the listing. A listing that was `cut` (the runs folder held more entries
/// than one listing reads) saw only some of the runs: its total is at least that many, and the
/// runs it did not read may be newer, so the summary claims neither "no runs" nor "the newest".
fn runs_result(listing: cli_runs::Listing<J>, going: usize) -> J {
    let (rows, total, skipped, more, cut) = (listing.rows, listing.total, listing.skipped, listing.more, listing.cut);
    let s = if total == 1 { "" } else { "s" };
    let summary = match (total, rows.len(), cut) {
        (0, _, false) => "There are no runs.".to_string(),
        (0, _, true) => "The runs folder holds more entries than one listing reads, and none of those read is a run.".to_string(),
        (t, n, false) => format!("{t} run{s}; the newest {n} listed, {going} of them going on."),
        (t, n, true) => format!("At least {t} run{s}; the runs folder holds more entries than one listing reads, so the {n} listed may not be the newest, {going} of them going on."),
    };
    J::result(summary, vec![("runs", J::Arr(rows)), ("runs_total", J::from(total)), ("cut", J::from(cut)), ("more", J::from(more)), ("skipped", J::from(skipped))])
}
