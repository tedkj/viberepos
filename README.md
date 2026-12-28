# VibeRepos

Every git repo on your Windows PC at a glance: what is not committed, not pushed, behind, or left
half done.

Point it at the folders that hold your projects (it suggests the usual ones on first start) and
it finds every repo in them, worktrees, submodules and bare repos included. One row per repo: the
branch, changes not committed, commits not pushed or not pulled, stashes, a merge or rebase left
half done, a branch whose upstream is gone, no remote at all, and how old that knowledge is. Filter
the list, open a repo in Explorer or a terminal, copy the list as a plain-text table, or save it as CSV.

It is strictly read-only. The one thing that touches your repos is **Fetch all**, when you press
it, and that only updates the remote branches and tags, the same as `git fetch`. It never commits, pushes,
pulls, checks out or stashes, and it switches off the hooks and filters a repo's own config
would otherwise run.

It is written in Rust with a native Slint interface, with no browser engine inside.

## What it needs

Git for Windows, 2.36 or newer. VibeRepos reads repos through your own git and doesn't bring its
own; it finds git on your PATH or in the usual install folders, or you can point it at `git.exe`.
It never runs a `git.exe` from inside a folder it scans.

## What it touches on your PC

- **Admin rights:** not needed.
- **Keeps:** its settings (the folders it looks in) in `%APPDATA%\com.tedkj.viberepos`. Run from a
  USB stick (or with a file named `portable` next to the exe) it keeps them in `VibeRepos-data`
  beside the exe instead. A copy on the drive that holds Windows or your AppData folder is never
  taken for a stick: only a file named `portable` makes it portable. Its command line's
  background runs (`VibeRepos-cli.exe start`) keep their run files in
  `%LOCALAPPDATA%\com.tedkj.viberepos\runs` (a portable copy's in `VibeRepos-data`).
- **Uninstalling:** removes the app's files, its Start menu shortcut and its entry in Installed
  apps. It leaves `%APPDATA%\com.tedkj.viberepos` (settings) and `%LOCALAPPDATA%\com.tedkj.viberepos`
  (the command line's run files), so a reinstall finds them. A `VibeRepos-data` folder beside the
  exe stays too, and the uninstaller says where it is. Delete those folders if you want them gone.

## What it connects to

Only your repos' remotes when you press Fetch all, or when a script runs `VibeRepos-cli.exe fetch`
(through your git and its own credential settings; VibeRepos never asks for or stores passwords),
and getvibeware.com when you press
About's "Check this install". One more in the window only: when a repo under your roots names a
file server in its own files (its `.git` file, its `commondir` or an included config pointing to a
share), every Refresh contacts that server (Windows may sign in to it as you), and when it answers
git reads that repo there. The command line never contacts such a server: it leaves the repo unopened
(`off_machine`). Nothing else is sent anywhere: no accounts, no tracking, no GitHub or other host
API.

"Check this install" does not ask whether the signing certificate was revoked, since that would
need the network. It compares each file with the signed release list instead. An old copy of that
list can hide that a newer version exists. It cannot make a changed file pass.

## From a script or an AI agent

`VibeRepos-cli.exe`, installed beside `VibeRepos.exe` (by default in
`%LOCALAPPDATA%\Programs\VibeRepos`), is VibeRepos for scripts and AI agents: a console program
that answers with one JSON document on stdout (exit code 0 done, 1 not done, 2 wrong command
line), so `$x = & VibeRepos-cli.exe scan` in PowerShell waits for it and captures the answer.
`VibeRepos-cli.exe help` describes every command, option, field and error code, so an agent that
has never seen VibeRepos can use it from that alone. Every answer says whether the command line
ran `elevated` (it never elevates itself). `--out <file.json>` also writes the document to a file,
on every outcome but a wrong command line; it is refused before any work when its name does not
end in `.json`, when its folder does not exist, when it would land in VibeRepos' own data folders
(or, elevated, in Windows, Program Files or a Startup folder), or when a file is already there
(unless `--overwrite`). A refusal carries a word in `error.state`, never advice.

| Command | What it does |
|---|---|
| `help` | Every command, option, default, example and result field |
| `version` | The app, its version, the contract version (2) and `elevated` |
| `scan [--root <folder>]... [--only dirty\|unpushed\|behind\|no-remote\|attention\|errors] [--name <text>] [--sort path\|last-commit\|fetched] [--limit 200] [--csv <file.csv>] [--private]` | The window's table: every repo under the saved roots (or the folders given), with its branch, changes, stashes, ahead and behind, an operation half done, last commit and fetch, remote, lock files git left, and what `fetch` would do with it; `--csv` also saves the window's Save CSV of the same rows |
| `show <repo> [--private]` | One repo in detail: branches, worktrees, submodules, remotes, what its config switches on |
| `roots [--suggest] [--private]` | The saved roots, read only; with `--suggest`, the usual folders that hold a repo |
| `fetch [<repo>...] [--limit 200]` | `git fetch` for every repo under the saved roots, or the ones named, as the window's Fetch all: remote-tracking refs and new tags, with your own prune settings kept; it overwrites no tag |
| `start fetch ...`, `start scan ...`, `status <id>`, `stop <id>`, `runs` | The same in the background (one run at a time), its answer so far, ending it early, and the list |

A background run (`start`) leaves the terminal's job when the job allows it, so it keeps running
after the terminal closes. `stop <id>` ends it. With `--out <file> --overwrite`, the old file is
gone once the run starts.

The command line reads a repository's own settings as the window does, whatever they hold (a
second account's `core.sshCommand`, `lfs.url`, `http.postBuffer`, aliases): every git call
switches the repo's hooks, fsmonitor, filters, Git LFS, pager and credential helper off. What a
repository's config may not do is send git somewhere else: an include, `core.excludesFile` or
`core.attributesFile` on a share or a device leaves the repo unread (`off_machine` or `device`,
the key in `not_allowed`), and so does a `core.worktree` other than the repo's own folder
(`elsewhere`); the same goes for the config of a submodule or nested repo inside it (that folder
in `not_allowed_in`). A repo that borrows objects from another store is left unread too
(`alternates`).

A repository is treated as anyone's. git runs with the repo's hooks, fsmonitor, filters, Git LFS,
mailmap, submodule summaries and pager off and the environment variables that point it elsewhere
removed, and the git.exe is the one the window would use, never one a command names. A repo whose `.git`, config, includes,
alternates, worktrees or remote URLs lead through a symbolic link or to a place that may be another
machine (a share, a mapped or substituted drive) is not opened at all, and git is not run in it
(`error` `off_machine`, `link` or `device`): `scan` and `show` never make Windows contact a machine
a repository names. A junction that leads to a folder on this PC is followed as the window follows
it (a `.git` junction, a gitdir named through one, an include, a local remote): the place it leads
to is looked at, and the junction must still lead there before each git command. `fetch` reaches
each repo's own remotes as git opens them after your own `url.<base>.insteadOf` rewrites (git is
asked first, without network), through your git, its SSH and your credential helper, plain http
and git:// included (unencrypted, as in the window); nothing ever asks you (a repo that would need
a sign-in or a host key answers `needs_window`). A repo whose own config sets how a fetch reaches
the network (a proxy, a URL rewrite, an http setting, a share or remote helper as its URL) or
writes outside the remote-tracking refs is skipped (`network_settings`), as the window's Fetch all
skips it; one your own rewrite sends somewhere the command line never fetches is skipped
(`rewritten_by_settings`), and so is one with a remote whose name starts with `-` (`dash_remote`:
git would read that name as an option). A repo whose config defines a remote group
(`remotes.<group>`) is skipped by the command line and the window alike (`remote_group`): a fetch
by that name would reach members nobody checked. Each remote is fetched in a call of its own; one
the repo sets to `skipFetchAll` (or `skipDefaultUpdate`) is left out, as the window's Fetch all
leaves it out. A git folder reached through a `.git` file, `gitdir` or `commondir` has its config
judged even without a HEAD file.
If VibeRepos' own settings folder is kept on a server (a redirected profile), it is never opened:
`scan --root`, `show` and `fetch <repo>` run with the defaults (no saved roots, git found without
the window's choice) and say so (`saved`: `not_read`); `roots`, a `scan` without `--root` and a
`fetch` naming no repo answer `profile_off_pc`. The background runs need the data folder on this
PC.
A repo whose working tree holds, at any depth, a nested `.git` file that does not read exactly
`gitdir: <path>` (`git_file`) or names a place outside the repo, or whose `core.worktree` names
another folder, is not opened (`elsewhere`). A working tree too big to look through first (100 000
folders or 20 seconds) is read without its untracked files (`untracked` null, `untracked_why`
`sweep_cap`) and is never called clean: with nothing else to say its state is `attention`. A remote's
host name of one label (no dot, such as `nas`) may go out by LLMNR or mDNS to every device on the
local network, as for any app on this PC.

Remote URLs never carry a user name, token or query, and git's words have them removed too.
Without `--private`, paths that come from the saved roots or from the repos' own files show the
account's folder as `X:\Users\•••\...` (a path under a folder you named is always exact), and the
owner of a repo git refuses to read is left out. Branch names, commit subjects and folder names
are the repos' own text: data, cleaned and cut to 200 characters, never in `summary`.

A real run on scratch repos, trimmed where it says `...`:

```text
> VibeRepos-cli.exe scan --root C:\Scratch\live --only dirty
{
  "app": "viberepos",
  "version": "0.8.0",
  "contract": 2,
  "elevated": false,
  "command": "scan",
  "ok": true,
  "result": {
    "summary": "9 repos: 1 with changes, 2 not pushed, 2 could not be read.",
    "git": {
      "path": "C:\\Program Files\\Git\\cmd\\git.exe",
      "version": "2.53.0.windows.1"
    },
    ...
    "repos": [
      {
        "path": "C:\\Scratch\\live\\alternates",
        "name": "alternates",
        "kind": "repo",
        "state": "error",
        "error": "off_machine",
        ...
      },
      {
        "path": "C:\\Scratch\\live\\dirty",
        "name": "dirty",
        "state": "own_work",
        "branch": "main",
        "changes": {
          "staged": 0,
          "unstaged": 1,
          "untracked": 1,
          "conflicts": 0
        },
        "upstream": {
          "name": "origin/main",
          "ahead": 0,
          "behind": 0,
          "gone": false
        },
        ...
        "fetch": {
          "will": true,
          "why": null
        },
        "locks": [],
        ...
      },
      ...
    ],
    "repos_total": 3,
    "more": false,
    "withheld": [
      "profile_name",
      "owner"
    ]
  }
}
```

It never commits, checks out, pulls, pushes or stashes, prunes only what your own git prune
settings name, never removes a lock file git left (they are listed), never adds or removes a root, never opens a window, a dialog,
Explorer or a terminal, never asks for administrator rights and never checks for updates.
`VibeRepos.exe` itself is unchanged, but for rules it now shares with the command line: Fetch all
skips a repo whose own config redirects or reshapes the fetch (an http or URL-rewrite setting, a
proxy, a credential setting, a bundle URI, a remote helper or share as its URL, a fetch into refs
other than the remote-tracking ones, legacy remote files) and says so in its row, while plain http,
git:// and a repo folder reached through a junction are fetched as before; a read never fetches a
partial clone's missing objects, and with a git older than 2.44 such a repo is not read.

## Download

Get the installer from [Releases](https://github.com/tedkj/viberepos/releases) or from
[getvibeware.com](https://getvibeware.com). It installs for your user only, without admin rights.
The installer, VibeRepos.exe, VibeRepos-cli.exe and the uninstaller are code signed by "Open
Source Developer Ted Kenneth Johansen" (the certificate's name): right-click the file, Properties
› Digital Signatures. Compare the installer's SHA-256 with the one on the release page:

```powershell
Get-FileHash .\VibeRepos_0.8.0_x64-setup.exe
```

Builds are not reproducible yet. The hash and the signature show that your download is the
published file. They do not show that it was built from this source.

There is a portable copy too, `VibeRepos_<version>_x64-portable.zip`, on the same release page: the
same two signed exes with a file named `portable` beside them, and no installer. Unzip it to a folder of your own
and start `VibeRepos.exe`; it keeps what it saves in `VibeRepos-data` next to the exe. Its SHA-256 is in
`SHA256SUMS.txt` as well.

## Building from source

You need Rust 1.99.1 on Windows (the MSVC target). `rust-toolchain.toml` pins that version, so
rustup fetches it for you.

```sh
cargo build --release --locked
```

The app is then at `target\release\viberepos.exe`.

The test suites are kept out of this repository. Comments in the code that name a file under
`tests/` refer to them. Mentions of SPEC or DECISIONS in comments
point to the author's own notes, which are not published. The command line's shared plumbing
(`cli_guard`, `cli_core` and `cli_runs`) is the [`vibeware-cli`](https://github.com/tedkj/vibeware-cli) library, the same for every
VibeWare app. Not every app uses every part of it. `cargo audit` reports 0 vulnerabilities, and a handful of "unmaintained" notices for
crates the UI toolkit (Slint) pulls in.
One advisory is set aside in `.cargo/audit.toml`: RUSTSEC-2026-0724 in `zbus`, a crate for
Linux desktops that is not part of the Windows app.

### Building the installer

`installer\build.ps1` builds the app and its installer,
`target\release\bundle\VibeRepos_<version>_x64-setup.exe`. It needs the official NSIS 3.13:
download `nsis-3.13.zip` from SourceForge (SHA-256
`ba63dffc4410ee89193e1cb5a41989991bd77c61068da17e3156d136b7b0b3d8`) and unpack it to
`_tools\nsis-3.13` in the folder that holds this repository (`..\_tools\nsis-3.13`). The script
checks that whole folder against a pinned hash before it runs anything from it.
`installer\notices.ps1` writes `THIRD-PARTY-NOTICES.txt` for each build (every crate the app
links, with its licence text), and the installer puts it and `LICENSE` next to the app.

## License

[AGPL-3.0](LICENSE). Use it, change it, share it. If you hand out a changed version, or run one as
a service for other people, you share your changes under the same license. Slint is used under
its GPLv3 option.

Made in Norway by Ted K. Johansen.
