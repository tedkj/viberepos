//! Fetch (SPEC section 5): the one thing VibeRepos does that changes refs. `git fetch --all
//! --recurse-submodules=no` with gc, maintenance, the commit-graph write, hooks, fsmonitor,
//! interactive credentials and the `ext::` transport switched off, the repo's filters switched
//! off as for the reads, 120 s per repo. Never pull, merge, rebase, checkout or prune beyond the
//! user's own `fetch.prune` (the window and the command line alike). A repo whose own config names a program for fetch is not fetched;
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

/// The fetch's own command, the window's and the command line's alike: the person's own prune
/// settings (`fetch.prune`, `remote.<name>.prune`) are kept (LOOSEN row 3). What a prune can touch
/// stays confined to `refs/remotes/`: a repo whose config fetches into other refs or prunes tags
/// is never fetched (`Loaded::fetch_settings`), and auto-follow never overwrites a tag.
pub fn command() -> Vec<&'static str> {
    vec!["fetch", "--all", "--recurse-submodules=no"]
}

/// Why the command line skips a fetch whose remotes git would open somewhere it never fetches
/// once the person's own settings have rewritten them (`opened`): the cli's
/// `rewritten_by_settings`.
pub const REWRITTEN: &str = "the person's own git settings rewrite this remote to a place this command line does not fetch (url.<base>.insteadOf): fetch it yourself";

/// The command line's net for one fetch (REPOS3-N-5): git may use exactly the transports the URLs
/// it will open were judged to need (`opened`: `file`, `https`, `ssh`, `http`, `git`) and no
/// other: `GIT_ALLOW_PROTOCOL` holds only those (git then refuses any other transport, a remote
/// helper and `ext` included, before it starts anything), `protocol.allow=never` with
/// `protocol.<each>.allow=always` says the same in config; and unless ssh was judged,
/// `GIT_SSH_COMMAND`, `GIT_SSH` and `core.sshCommand` name a program that cannot run (in the hooks
/// folder that does not exist), so a text git reads as an ssh host starts no ssh and asks no name.
/// The arguments (after the fetch's own switches) and the environment (added to the fetch only).
pub fn net(protocols: &[&str], no_ssh: &std::path::Path) -> (Vec<String>, Vec<(std::ffi::OsString, std::ffi::OsString)>) {
    let mut args: Vec<String> = vec!["-c".into(), "protocol.allow=never".into()];
    for p in protocols {
        args.extend(["-c".to_string(), format!("protocol.{p}.allow=always")]);
    }
    let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![("GIT_ALLOW_PROTOCOL".into(), protocols.join(":").into())];
    if !protocols.contains(&"ssh") {
        // Forward slashes: git hands an ssh command to its shell, which reads `\` as an escape.
        let nope = no_ssh.to_string_lossy().replace('\\', "/");
        args.extend(["-c".to_string(), format!("core.sshCommand={nope}")]);
        env.push(("GIT_SSH_COMMAND".into(), nope.clone().into()));
        env.push(("GIT_SSH".into(), nope.into()));
    }
    (args, env)
}

/// What a fetch will open (LOOSEN row 1): the transports, and the local repository folders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Opened {
    pub protocols: Vec<&'static str>,
    pub local: Vec<std::path::PathBuf>,
    /// The remotes git lists, in its order: the command line fetches each in a call of its own.
    pub remotes: Vec<String>,
}

/// The command line's fetch of one remote (REPOSP-N-1): `fetch --all` makes git start a child
/// `git fetch` per remote, and a child is where a repo's config could make the overrides go
/// missing; one top-level call per remote, each with every override, starts none. `--append` after
/// the first keeps every remote's lines in FETCH_HEAD, as `--all` does.
pub fn one_remote(name: &str, first: bool) -> Vec<&str> {
    let mut c = vec!["fetch", "--recurse-submodules=no"];
    if !first {
        c.push("--append");
    }
    c.push(name);
    c
}

/// What git will really open for `fetch --all`, asked of git with no network (`git remote`, and
/// `git remote get-url --all` per remote, which applies the person's own global or system
/// `url.<base>.insteadOf` rewrites), each URL judged as the look judges a written one
/// (`gitconfig::here_protocol`; a local path in a spelling git opens as written, a repo there
/// passing the same look: `read::local_remote_ok`). The repo's own config cannot rewrite (any
/// `url.*` there skips the fetch: `Loaded::fetch_settings`), so a rewrite here is the person's own
/// and is followed as the window follows it. None: git could not say (`get-url` names no remote
/// set only in the person's global or system config: measured with git 2.53), a remote name
/// starts with `-` (never handed to git), or a URL is one the command line never fetches
/// (`rewritten_by_settings`).
pub fn opened(ctx: &Ctx, repo: &std::path::Path) -> Option<Opened> {
    let lines = |out: Vec<u8>| -> Option<Vec<String>> { String::from_utf8(out).ok().map(|s| s.lines().map(|l| l.trim_end_matches('\r').to_string()).filter(|l| !l.is_empty()).collect()) };
    let ask = |cmd: &[&str]| ctx.call(repo, &[], cmd, crate::run::READ_TIMEOUT, false).ok().and_then(lines);
    let mut out = Opened::default();
    for n in ask(&["remote"])? {
        if n.starts_with('-') {
            return None;
        }
        out.remotes.push(n.clone());
        for url in ask(&["remote", "get-url", "--all", "--", &n])? {
            let p = crate::gitconfig::here_protocol(&url)?;
            if p == "file" {
                let crate::gitconfig::HereLocal::Path(local) = crate::gitconfig::here_local(&url) else { return None };
                if !crate::read::local_remote_ok(&local, ctx.home.as_deref()) {
                    return None;
                }
                if !out.local.contains(&local) {
                    out.local.push(local);
                }
            }
            if !out.protocols.contains(&p) {
                out.protocols.push(p);
            }
        }
    }
    Some(out)
}

/// Fetch one repo (its common git folder). The config is checked again first (with the context's
/// reach: the command line's also looks again at every file and path git would open).
pub fn fetch(ctx: &Ctx, found: &Found) -> Outcome {
    let (given_ctx, given_found) = (ctx, found);
    // The command line: held again where git will run, as the read holds it (A-Repos-1).
    let held;
    let (ctx, found) = if ctx.reach == crate::walk::Reach::Here {
        match crate::read::hold_found(ctx, found, &[]) {
            Ok(h) => {
                held = h;
                (&held.0, &held.1)
            }
            Err((off, _)) => return Outcome::Skipped(off.words().into()),
        }
    } else {
        (ctx, found)
    };
    let config = crate::read::check_config_in(found, ctx.home.as_deref(), ctx.reach);
    if let Some((off, _)) = &config.off {
        return Outcome::Skipped(off.words().into());
    }
    // The include files the look read stay held while git runs (REPOSP-N-4).
    if let Some(h) = &ctx.held {
        h.hold_files(&config.included);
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
    // The command line: git itself says what it will open, the person's own rewrites applied
    // (`opened`); the local repository folders among them are held as well, proved again with the
    // repo right before the fetch starts and kept held while it runs (REPOS3-N-1, N-4); then the
    // net from exactly those transports (REPOS3-N-5).
    let with_remotes;
    let netted;
    let mut remotes: Option<Vec<String>> = None;
    let ctx = if ctx.reach == crate::walk::Reach::Here {
        let Some(o) = opened(ctx, &found.path) else { return Outcome::Skipped(REWRITTEN.into()) };
        let ctx = if o.local.is_empty() {
            ctx
        } else {
            match crate::read::hold_found(given_ctx, given_found, &o.local) {
                Ok(h) if h.1.path == found.path => {
                    with_remotes = h;
                    if let Some(hh) = &with_remotes.0.held {
                        hh.hold_files(&config.included);
                    }
                    &with_remotes.0
                }
                Ok(_) => return Outcome::Skipped(crate::read::NOT_HELD.into()),
                Err((off, _)) => return Outcome::Skipped(off.words().into()),
            }
        };
        let (net_args, net_env) = net(&o.protocols, &ctx.hooks.join("no-ssh.exe"));
        args.extend(net_args);
        remotes = Some(o.remotes);
        netted = Ctx { fetch_env: net_env, ..ctx.clone() };
        &netted
    } else {
        ctx
    };
    // The window: `fetch --all`, as always. The command line: each remote in a top-level call of
    // its own (`one_remote`): no child git, every override on each; every remote is tried, the
    // first failure is the answer.
    let result = match &remotes {
        None => ctx.call(&found.path, &args, &command(), crate::run::FETCH_TIMEOUT, true).map(|_| ()),
        Some(names) => {
            let mut first_err = None;
            for (i, n) in names.iter().enumerate() {
                if let Err(f) = ctx.call(&found.path, &args, &one_remote(n, i == 0), crate::run::FETCH_TIMEOUT, true)
                    && first_err.is_none()
                {
                    first_err = Some(f);
                }
            }
            first_err.map_or(Ok(()), Err)
        }
    };
    match result {
        Ok(()) => Outcome::Fetched,
        Err(f) if f.short.starts_with("timed out") => {
            let gd = found.common.as_deref().map(crate::text::shown_path).unwrap_or_default();
            Outcome::Failed(Failure { short: format!("timed out; git may have left a .lock file in {gd}"), full: f.full })
        }
        Err(f) => Outcome::Failed(Failure { short: words(&f.full), full: f.full }),
    }
}
