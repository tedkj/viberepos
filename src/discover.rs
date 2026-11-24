//! What a folder holding `.git` is (SPEC section 2), pure: a `.git` file's `gitdir:` line, where
//! it points (a linked worktree's `commondir`, a submodule's `.git\modules\...`), a bare repo,
//! and the tags a row carries. The walker (`walk.rs`) reads the bytes; this decides.

use std::path::{Component, Path, PathBuf};

/// How much of a `.git` file is read: its first line is all git reads.
pub const GIT_FILE_MAX: u64 = 4096;

/// A `.git` file's first line, `gitdir: <path>`, as a path: relative to the file's folder,
/// forward slashes taken as git writes them on Windows, `.` and `..` resolved by name. Err: the
/// file is not one git would follow ("broken .git file"), in words.
pub fn parse_git_file(bytes: &[u8], folder: &Path) -> Result<PathBuf, String> {
    let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let line = b.split(|&c| c == b'\n').next().unwrap_or(b"");
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let Some(rest) = line.strip_prefix(b"gitdir: ") else {
        return Err("its first line is not \"gitdir: <path>\"".into());
    };
    let Ok(p) = std::str::from_utf8(rest) else { return Err("its path is not text".into()) };
    let p = p.trim_end();
    if p.is_empty() {
        return Err("its gitdir line names no folder".into());
    }
    if p.contains(['\0', '<', '>', '|', '?', '*', '"']) {
        return Err("its path holds characters no Windows path can".into());
    }
    let p = p.replace('/', "\\");
    // `/c/Users/...` is how some MSYS tools write a drive; git for Windows writes `C:/...`.
    let p = msys_drive(&p).unwrap_or(p);
    let path = PathBuf::from(&p);
    let full = if path.is_absolute() || p.starts_with("\\\\") { path } else { folder.join(path) };
    Ok(lexical(&full))
}

/// `\c\x` (an MSYS path) as `C:\x`.
fn msys_drive(p: &str) -> Option<String> {
    let b = p.as_bytes();
    (b.len() >= 3 && b[0] == b'\\' && b[1].is_ascii_alphabetic() && b[2] == b'\\').then(|| format!("{}:{}", (b[1] as char).to_ascii_uppercase(), &p[2..]))
}

/// `.` and `..` resolved by name (no disk read), the way git resolves a gitdir line.
pub fn lexical(p: &Path) -> PathBuf {
    let mut out: Vec<Component> = Vec::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.last(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !matches!(out.last(), Some(Component::RootDir | Component::Prefix(_))) {
                    out.push(c);
                }
            }
            c => out.push(c),
        }
    }
    out.iter().collect()
}

/// A linked worktree's `commondir` file (inside its gitdir): the shared git folder, relative to
/// the gitdir. None when the bytes name nothing.
pub fn parse_commondir(bytes: &[u8], gitdir: &Path) -> Option<PathBuf> {
    let line = bytes.split(|&c| c == b'\n').next()?;
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let s = std::str::from_utf8(line).ok()?.trim();
    if s.is_empty() || s.contains('\0') {
        return None;
    }
    let s = s.replace('/', "\\");
    let p = PathBuf::from(&s);
    Some(lexical(&if p.is_absolute() || s.starts_with("\\\\") { p } else { gitdir.join(p) }))
}

/// The repo a git folder belongs to: the working folder around a `.git` folder, or the git
/// folder itself (a bare repo, a separate git folder).
pub fn owner_of(common: &Path) -> PathBuf {
    match common.file_name() {
        Some(n) if n.eq_ignore_ascii_case(".git") => common.parent().map(Path::to_path_buf).unwrap_or_else(|| common.to_path_buf()),
        _ => common.to_path_buf(),
    }
}

/// A gitdir under `<x>\.git\modules\...`: the folder `<x>` whose submodule this is.
pub fn submodule_parent(gitdir: &Path) -> Option<PathBuf> {
    let parts: Vec<Component> = gitdir.components().collect();
    let i = parts.windows(2).position(|w| matches!((w[0], w[1]), (Component::Normal(a), Component::Normal(b)) if a.eq_ignore_ascii_case(".git") && b.eq_ignore_ascii_case("modules")))?;
    if i + 2 >= parts.len() {
        return None; // `.git\modules` itself is no submodule's folder
    }
    Some(parts[..i].iter().collect())
}

/// What a `.git` entry made of a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A working tree with its own `.git` folder.
    Repo,
    /// A linked worktree (`git worktree add`) of the repo at `main` (its working folder, or the
    /// bare repo's folder).
    Worktree { main: PathBuf },
    /// A submodule of the repo at `parent`.
    Submodule { parent: PathBuf },
    /// A `.git` file pointing at a git folder elsewhere (`git init --separate-git-dir`).
    Separate,
    /// A bare repo (no working tree).
    Bare,
    /// A `.git` folder without `HEAD`.
    BrokenDir,
    /// A `.git` file git would not follow, or one pointing nowhere: why.
    BrokenFile(String),
    /// A `.git` file whose gitdir is on a server that did not answer in time, even when asked
    /// again at the end of the walk: not checked yet (why), and never called broken.
    Unchecked(String),
    /// Not opened at all: its `.git`, or a path its `.git` file names, leads off this machine or
    /// through a link (the command line's walk only, `walk::Reach::Here`: the window asks such a
    /// path through its bounded probe instead).
    NotOpened(Off),
}

/// Why the command line's walk or read left a repo unopened (`walk::Reach::Here`): nothing was
/// asked of the place, so no packet left this PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Off {
    /// A symbolic link or junction where git would read (`.git` itself, a file or folder in the
    /// git folder, a config file, an include): it may lead to another machine.
    Link,
    /// A share, a mapped or substituted drive, an unknown drive, or a link on the way.
    OffMachine,
    /// A device path (`\\.\...`, `\\?\GLOBALROOT\...`, `NUL`).
    Device,
    /// A path git would read lies outside the repo itself, on this machine: `core.worktree`
    /// naming another folder, or a nested `.git` (or a `commondir`) naming a git folder elsewhere.
    Elsewhere,
    /// The look at everything git could open (its working tree for nested `.git` entries, its git
    /// folder for links) reached its cap before it ended: not known to be safe, so not opened.
    TooBig,
    /// A key in the repo's own config that is not on the command line's harmless list.
    ConfigKey,
    /// An `include.path` or `includeIf.<..>.path` in the repo's own config (never followed).
    ConfigInclude,
    /// `objects\info\alternates` or `http-alternates` in a git folder (another object store).
    Alternates,
    /// A `.git` file (or a `commondir`/`gitdir` file) the command line cannot read strictly.
    GitFile,
    /// A name in the repo's folders (or on the way to them) that is not one plain name: a trailing
    /// dot or space, which git (and Windows) drop when they open it, so git would read another
    /// folder than the one looked at (A-Repos-1).
    OddName,
    /// A folder git would read could not be listed, or the folder git would run in could not be
    /// walked as itself (Windows' refusal, a cloud placeholder, a step that changed): not known to
    /// be safe, so not opened (A-Repos-2). Its word is `not_checked`.
    Unlisted,
}

impl Off {
    /// The code word the command line says.
    pub fn word(self) -> &'static str {
        match self {
            Off::Link => "link",
            Off::OffMachine => "off_machine",
            Off::Device => "device",
            Off::Elsewhere => "elsewhere",
            Off::TooBig => "sweep_cap",
            Off::ConfigKey => "config_key",
            Off::ConfigInclude => "config_include",
            Off::Alternates => "alternates",
            Off::GitFile => "git_file",
            Off::OddName => "odd_name",
            Off::Unlisted => "not_checked",
        }
    }
    /// In a sentence (the window never shows one: its walk never makes it).
    pub fn words(self) -> &'static str {
        match self {
            Off::Link => "not opened: git would read through a link",
            Off::OffMachine => "not opened: it names a place that may be on another machine",
            Off::Device => "not opened: it names a device path",
            Off::Elsewhere => "not opened: git would read a folder outside this repo",
            Off::TooBig => "not opened: too many folders to look through first",
            Off::ConfigKey => "not opened: its config holds a setting not on the harmless list",
            Off::ConfigInclude => "not opened: its config includes another file",
            Off::Alternates => "not opened: it borrows objects from another store",
            Off::GitFile => "not opened: a .git file that cannot be read strictly",
            Off::OddName => "not opened: a name ending in a dot or a space, which git would read as another",
            Off::Unlisted => "not opened: a folder git would read could not be looked through first",
        }
    }
}

impl Kind {
    /// Rows git can be asked about.
    pub fn readable(&self) -> bool {
        !matches!(self, Kind::BrokenDir | Kind::BrokenFile(_) | Kind::Unchecked(_) | Kind::NotOpened(_))
    }
    pub fn bare(&self) -> bool {
        matches!(self, Kind::Bare)
    }
    /// The kind as the CSV and the copies name it.
    pub fn word(&self) -> &'static str {
        match self {
            Kind::Repo => "repo",
            Kind::Worktree { .. } => "worktree",
            Kind::Submodule { .. } => "submodule",
            Kind::Separate => "separate git folder",
            Kind::Bare => "bare",
            Kind::BrokenDir | Kind::BrokenFile(_) => "broken",
            Kind::Unchecked(_) => "not checked yet",
            Kind::NotOpened(_) => "not opened",
        }
    }
}

/// The tag (and the start of the row's line) of a `.git` file on a server that was too slow.
pub const UNCHECKED: &str = "not checked yet (server slow)";

/// A folder name that marks a bare repo by its name (`project.git`).
pub fn bare_name(name: &str) -> bool {
    name.len() > 4 && name.get(name.len() - 4..).is_some_and(|e| e.eq_ignore_ascii_case(".git"))
}

/// The tag a row carries after the repo's name: "worktree of X", "submodule of X", "bare",
/// "separate git folder", "nested in X" (another repo's working tree holds it), or nothing.
pub fn tag(kind: &Kind, nested_in: Option<&str>) -> String {
    let name = |p: &Path| crate::text::clean(&p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned()));
    match kind {
        Kind::Worktree { main } => format!("worktree of {}", name(main)),
        Kind::Submodule { parent } => format!("submodule of {}", name(parent)),
        Kind::Bare => "bare".into(),
        Kind::Separate => "separate git folder".into(),
        Kind::BrokenDir => "broken .git (no HEAD)".into(),
        Kind::BrokenFile(_) => "broken .git file".into(),
        Kind::Unchecked(_) => UNCHECKED.into(),
        Kind::NotOpened(_) => "not opened".into(),
        Kind::Repo => nested_in.map(|n| format!("nested in {}", crate::text::clean(n))).unwrap_or_default(),
    }
}
