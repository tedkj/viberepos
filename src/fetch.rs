//! Fetch (SPEC section 5): the one thing VibeRepos does that changes refs. `git fetch --all
//! --recurse-submodules=no` with gc, maintenance, the commit-graph write, hooks, fsmonitor,
//! interactive credentials and the `ext::` transport switched off, the repo's filters switched
//! off as for the reads, 120 s per repo. Never pull, merge, rebase, checkout or prune beyond the
//! user's own `fetch.prune`. A repo whose own config names a program for fetch is not fetched;
//! that config is read again right before the fetch (what the read saw is a plan, not a fact).

use crate::read::{Ctx, Failure};
use crate::walk::Found;

/// How one fetch ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Fetched,
    /// In plain words (the row), and all of git's stderr (the panel).
    Failed(Failure),
    Skipped(String),
}

/// The `-c` switches a fetch adds to the reads' own.
pub const FETCH_SWITCHES: [&str; 12] = [
    "-c",
    "gc.auto=0",
    "-c",
    "maintenance.auto=false",
    "-c",
    "fetch.writeCommitGraph=false",
    "-c",
    "credential.interactive=false",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "submodule.recurse=false",
];

/// Why a repo is not fetched, before trying: a code word (the command line's) and the window's
/// words for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skip {
    pub code: &'static str,
    pub words: String,
}

/// Why a repo is not fetched, before trying (None: fetch it). One decision for the window and the
/// command line: git found, git willing to read it, its config checked, no program named for
/// fetch, nothing that changes where or how the fetch reaches the network or what it writes
/// (`fetch_settings`), a remote.
pub fn skip(has_remote: bool, fetch_commands: &[String], fetch_settings: &[String], config_problem: Option<&str>, dubious: bool, git_found: bool) -> Option<Skip> {
    let s = |code: &'static str, words: String| Some(Skip { code, words });
    if !git_found {
        return s("no_git", "git not found".into());
    }
    if dubious {
        return s("dubious", "git refuses to read it (dubious ownership)".into());
    }
    if let Some(p) = config_problem {
        return s("config_unchecked", format!("its config could not be checked ({}); fetch it yourself", crate::text::clean(p)));
    }
    if !fetch_commands.is_empty() {
        return s("fetch_command", format!("its config sets a command for fetch ({}); fetch it yourself", fetch_commands.join(", ")));
    }
    if !fetch_settings.is_empty() {
        return s("network_settings", format!("its config sets how fetch reaches the network or what it writes ({}); fetch it yourself", fetch_settings.join(", ")));
    }
    if !has_remote {
        return s("no_remote", "no remote".into());
    }
    None
}

/// `skip`'s words alone (the window's row).
pub fn skip_reason(has_remote: bool, fetch_commands: &[String], fetch_settings: &[String], config_problem: Option<&str>, dubious: bool, git_found: bool) -> Option<String> {
    skip(has_remote, fetch_commands, fetch_settings, config_problem, dubious, git_found).map(|s| s.words)
}

/// git's stderr from a failed fetch in plain words (English: LC_ALL=C). A first line given as it
/// is never carries a URL's user part or query (a token can sit in either: `remote::strip_text`).
pub fn words(stderr: &str) -> String {
    let s = stderr;
    let has = |needles: &[&str]| needles.iter().any(|n| s.contains(n));
    if has(HOST_KEY) {
        return "SSH host key not trusted".into();
    }
    if has(SIGN_IN) {
        return "needs sign-in: fetch it once yourself".into();
    }
    if has(UNREACHABLE) {
        return "host not reachable".into();
    }
    if has(NOT_FOUND) {
        return "repository not found".into();
    }
    let first = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("git failed");
    crate::text::clean_max(&crate::remote::strip_text(first), 200)
}

const HOST_KEY: &[&str] = &["Host key verification failed", "REMOTE HOST IDENTIFICATION HAS CHANGED", "host key is known", "No matching host key"];
const SIGN_IN: &[&str] = &["Authentication failed", "terminal prompts disabled", "could not read Username", "could not read Password", "unable to get password", "unable to get username", "Permission denied (publickey", "Invalid username or password", "HTTP Basic: Access denied", "returned error: 401", "returned error: 403"];
const UNREACHABLE: &[&str] = &["Could not resolve host", "Could not resolve hostname", "Connection timed out", "Connection refused", "Failed to connect", "Network is unreachable", "No route to host", "timed out", "Couldn't connect to server", "unable to access"];
const NOT_FOUND: &[&str] = &["Repository not found", "does not appear to be a git repository", "repository not found", "not found", "does not exist"];
/// Another git (the window's Fetch all, a terminal) holds a ref's lock, or a killed one left it.
const LOCKED: &[&str] = &["cannot lock ref", "Unable to create", ".lock': File exists", "Another git process seems to be running"];

/// git's stderr from a failed fetch as a code word (the command line's `why`): `needs_window`
/// (a sign-in or a host key only a person can give: nothing ever asks here), `locked` (another
/// fetch is running in that repo, or one left a lock), `unreachable`, `repo_not_found`, or
/// `failed`.
pub fn code(stderr: &str) -> &'static str {
    let has = |needles: &[&str]| needles.iter().any(|n| stderr.contains(n));
    if has(HOST_KEY) || has(SIGN_IN) {
        "needs_window"
    } else if has(LOCKED) {
        "locked"
    } else if has(UNREACHABLE) {
        "unreachable"
    } else if has(NOT_FOUND) {
        "repo_not_found"
    } else {
        "failed"
    }
}

/// The fetch's own command. The command line's adds `--no-prune --no-prune-tags`: whatever the
/// repo's or the user's own config says, a fetch an agent starts deletes nothing (REPOS-N-3); it
/// only adds to `refs/remotes/` and brings new tags (auto-follow never overwrites a tag). The
/// window's keeps the user's own prune settings, as always.
pub fn command(reach: crate::walk::Reach) -> Vec<&'static str> {
    let mut c = vec!["fetch", "--all", "--recurse-submodules=no"];
    if reach == crate::walk::Reach::Here {
        c.extend(["--no-prune", "--no-prune-tags"]);
    }
    c
}

/// Fetch one repo (its common git folder). The config is checked again first (with the context's
/// reach: the command line's also looks again at every file and path git would open).
pub fn fetch(ctx: &Ctx, found: &Found) -> Outcome {
    let config = crate::read::check_config_in(found, ctx.home.as_deref(), ctx.reach);
    if let Some((off, _)) = &config.off {
        return Outcome::Skipped(off.words().into());
    }
    // A working tree past the look's caps: its read judges the gitlinks the index names before
    // git runs on (REPOS-R-5); a fetch never goes where the read would not.
    if ctx.reach == crate::walk::Reach::Here && config.capped {
        let Some(overrides) = crate::gitconfig::filter_overrides(&config.filters) else {
            return Outcome::Skipped("its config names a filter that cannot be switched off; fetch it yourself".into());
        };
        let listed = match ctx.call(&found.path, &overrides, &["ls-files", "--stage", "-z"], crate::run::READ_TIMEOUT, false) {
            Ok(o) => o,
            Err(f) => return Outcome::Failed(f),
        };
        if let Some(((off, _), _)) = crate::read::here_gitlinks(found, &crate::read::gitlinks(&listed), ctx.home.as_deref()) {
            return Outcome::Skipped(off.words().into());
        }
    }
    if let Some(why) = skip_reason(true, &config.fetch_commands, &config.fetch_settings, config.problem.as_deref(), false, true) {
        return Outcome::Skipped(why);
    }
    let Some(mut overrides) = crate::gitconfig::filter_overrides(&config.filters) else {
        return Outcome::Skipped("its config names a filter that cannot be switched off; fetch it yourself".into());
    };
    let mut args: Vec<String> = FETCH_SWITCHES.iter().map(|s| s.to_string()).collect();
    args.append(&mut overrides);
    match ctx.call(&found.path, &args, &command(ctx.reach), crate::run::FETCH_TIMEOUT, true) {
        Ok(_) => Outcome::Fetched,
        Err(f) if f.short.starts_with("timed out") => {
            let gd = found.common.as_deref().map(crate::text::shown_path).unwrap_or_default();
            Outcome::Failed(Failure { short: format!("timed out; git may have left a .lock file in {gd}"), full: f.full })
        }
        Err(f) => Outcome::Failed(Failure { short: words(&f.full), full: f.full }),
    }
}
