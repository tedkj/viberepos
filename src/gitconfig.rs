//! A repo's own config, read by VibeRepos itself before any git call (SPEC section 3): a small,
//! strict reader of git's INI format, for untrusted files. Git runs programs a repo's config
//! names (filters on status, ssh and credential helpers on fetch), so VibeRepos looks first and
//! switches the filters off (`-c filter.<driver>.clean=` ...) or does not fetch at all.
//!
//! The grammar is git's (config.c): `[section]`, `[section "sub"]` (the subsection exact, `\"`
//! and `\\` escaped), the old `[section.sub]` (the subsection lower-cased), `key = value` or a
//! bare `key` (true), values with quotes, the escapes `\n \t \b \\ \"`, a backslash at the end of
//! a line going on, `#` and `;` comments outside quotes. Anything else is an error with its
//! line: git would refuse such a file too, and VibeRepos then reads nothing from that repo (it
//! cannot tell what the file would run). `include.path` and `includeIf.<anything>.path` are
//! followed, every condition taken as true, at most 10 deep, each file at most 1 MiB, and at most
//! 64 files, 4 MiB and 20 000 entries in one load; an include on another machine is asked first,
//! the way a gitdir is (5 s, one question per server at a time); a missing include is skipped (as
//! git does), one that cannot be read is an error.

use std::path::{Path, PathBuf};

/// One `key = value` with where it sits. Section and key are lower case; the subsection as
/// written (case matters there); `value` None for a bare key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub section: String,
    pub sub: Option<String>,
    pub key: String,
    pub value: Option<String>,
}

pub const MAX_FILE: u64 = 1024 * 1024;

/// `Loaded::fetch_settings`' name for any `remotes.<group>` key in a repo's own config (a remote
/// group): the fetch rule skips such a repo with its own reason (`fetch::skip`: remote_group).
pub const REMOTE_GROUP: &str = "remotes.<group>";
pub const MAX_DEPTH: usize = 10;
/// What one load reads at most, all files together (the configs and every include, the same
/// file included again counted again): beyond any of these the files are not read
/// (a `problem`). Ted's 40 repos read 1 to 3 files of well under 100 entries.
pub const MAX_FILES: usize = 64;
pub const MAX_TOTAL: u64 = 4 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 20_000;

/// One file's text as entries, or the first line it cannot be read at ("line 7: ...").
pub fn parse(bytes: &[u8]) -> Result<Vec<Entry>, String> {
    let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if b.contains(&0) {
        return Err("a NUL byte".into());
    }
    let mut p = Parser { b, i: 0, line: 1 };
    let mut out = Vec::new();
    let mut section: Option<(String, Option<String>)> = None;
    loop {
        p.skip_ws();
        let Some(c) = p.peek() else { break };
        match c {
            b'\n' => {
                p.bump();
            }
            b'#' | b';' => p.skip_line(),
            b'[' => {
                p.bump();
                section = Some(p.header()?);
                // After the header, the line may hold only a comment or a key.
            }
            c if c.is_ascii_alphabetic() => {
                let key = p.name()?;
                let Some((sec, sub)) = section.clone() else { return Err(p.err("a key outside any section")) };
                p.skip_ws();
                let value = match p.peek() {
                    Some(b'=') => {
                        p.bump();
                        Some(p.value()?)
                    }
                    None | Some(b'\n') => None,
                    Some(b'#') | Some(b';') => {
                        p.skip_line();
                        None
                    }
                    Some(_) => return Err(p.err("a key followed by something other than =")),
                };
                if out.len() >= MAX_ENTRIES {
                    return Err(p.err(&format!("more than {MAX_ENTRIES} entries")));
                }
                out.push(Entry { section: sec, sub, key, value });
            }
            _ => return Err(p.err("a line that is neither a section, a key nor a comment")),
        }
    }
    Ok(out)
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
    line: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn bump(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.i += 1;
        if c == b'\n' {
            self.line += 1;
        }
        Some(c)
    }
    fn err(&self, what: &str) -> String {
        format!("line {}: {what}", self.line)
    }
    /// Spaces and tabs (and a CR, as git takes CRLF files), not line ends.
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\x0B' | b'\x0C')) {
            self.bump();
        }
    }
    fn skip_line(&mut self) {
        while let Some(c) = self.bump() {
            if c == b'\n' {
                break;
            }
        }
    }
    /// `section]`, `section "sub"]` or `section.sub]` (the `[` already read).
    fn header(&mut self) -> Result<(String, Option<String>), String> {
        let start = self.i;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == b'-' || c == b'.' {
                self.bump();
            } else {
                break;
            }
        }
        let name = std::str::from_utf8(&self.b[start..self.i]).map_err(|_| self.err("a section name that is not text"))?.to_ascii_lowercase();
        if name.is_empty() {
            return Err(self.err("an empty section name"));
        }
        match self.peek() {
            Some(b']') => {
                self.bump();
                // The old form: `[branch.main]` is section "branch", subsection "main" (lower case).
                Ok(match name.split_once('.') {
                    Some((s, sub)) if !s.is_empty() && !sub.is_empty() => (s.to_string(), Some(sub.to_string())),
                    Some(_) => return Err(self.err("a section name with an empty part")),
                    None => (name, None),
                })
            }
            Some(b' ' | b'\t') => {
                if name.contains('.') {
                    return Err(self.err("a dotted section name with a subsection"));
                }
                self.skip_ws();
                if self.peek() != Some(b'"') {
                    return Err(self.err("a section header without its quoted subsection"));
                }
                self.bump();
                let mut sub = Vec::new();
                loop {
                    // Looked at before it is taken: a line end stays on its line for the error.
                    match self.peek() {
                        None | Some(b'\n') => return Err(self.err("a subsection without its closing quote")),
                        Some(b'"') => {
                            self.bump();
                            break;
                        }
                        Some(b'\\') => {
                            self.bump();
                            match self.peek() {
                                None | Some(b'\n') => return Err(self.err("a subsection without its closing quote")),
                                Some(c) => {
                                    self.bump();
                                    sub.push(c);
                                }
                            }
                        }
                        Some(c) => {
                            self.bump();
                            sub.push(c);
                        }
                    }
                }
                if self.peek() != Some(b']') {
                    return Err(self.err("a section header not closed right after its subsection"));
                }
                self.bump();
                Ok((name, Some(String::from_utf8_lossy(&sub).into_owned())))
            }
            _ => Err(self.err("a section header that is not closed")),
        }
    }
    /// A key: a letter, then letters, digits and `-`.
    fn name(&mut self) -> Result<String, String> {
        let start = self.i;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == b'-' {
                self.bump();
            } else {
                break;
            }
        }
        Ok(String::from_utf8_lossy(&self.b[start..self.i]).to_ascii_lowercase())
    }
    /// A value up to its line's end (or a comment), as git reads it: quotes, escapes, a
    /// backslash-newline going on, whitespace outside quotes trimmed at the ends.
    fn value(&mut self) -> Result<String, String> {
        let mut out = Vec::new();
        let mut quoted = false;
        let mut spaces = 0usize;
        loop {
            let Some(c) = self.peek() else {
                if quoted {
                    return Err(self.err("a value without its closing quote"));
                }
                break;
            };
            if c == b'\n' {
                if quoted {
                    return Err(self.err("a value without its closing quote"));
                }
                self.bump();
                break;
            }
            self.bump();
            if !quoted && (c == b';' || c == b'#') {
                self.skip_line();
                break;
            }
            if !quoted && matches!(c, b' ' | b'\t' | b'\r' | b'\x0B' | b'\x0C') {
                if !out.is_empty() {
                    spaces += 1;
                }
                continue;
            }
            out.extend(std::iter::repeat_n(b' ', spaces));
            spaces = 0;
            match c {
                b'\\' => match self.bump() {
                    Some(b'\n') => {}
                    Some(b'\r') if self.peek() == Some(b'\n') => {
                        self.bump();
                    }
                    Some(b'n') => out.push(b'\n'),
                    Some(b't') => out.push(b'\t'),
                    Some(b'b') => out.push(0x08),
                    Some(b'\\') => out.push(b'\\'),
                    Some(b'"') => out.push(b'"'),
                    _ => return Err(self.err("a backslash before a character it does not escape")),
                },
                b'"' => quoted = !quoted,
                c => out.push(c),
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

/// A repo's config files read with their includes: every entry in the order git would see them,
/// or why they could not all be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Loaded {
    pub entries: Vec<Entry>,
    /// The first file that could not be read or understood, in words. Anything named in the
    /// files is then unknown: the repo is not read at all.
    pub problem: Option<String>,
    /// How many files were read (the configs and their includes).
    pub files: usize,
    /// The problem is that a file or an include leads elsewhere and was not opened (the command
    /// line's reach, `walk::Reach::Here`, only).
    pub off: Option<crate::discover::Off>,
    /// When `off` came from an include: its key (`include.path`, `includeIf.<condition>.path`).
    pub off_key: Option<&'static str>,
    /// The include files read (as the path that was opened): the command line holds them while
    /// git runs (REPOSP-N-4).
    pub included: Vec<PathBuf>,
}

/// `files` (the repo's `config`, then `config.worktree`) and what they include. A missing
/// top-level file is skipped (a worktree without its own config). `home` resolves `~/`.
pub fn load(files: &[PathBuf], home: Option<&Path>) -> Loaded {
    load_in(files, home, crate::walk::Reach::Ask)
}

/// `load` with a reach: `Here` opens every file without following a link (a junction onto this PC
/// judged by where it leads) and refuses an include that may be on another machine without asking
/// it (`off` says which).
pub fn load_in(files: &[PathBuf], home: Option<&Path>, reach: crate::walk::Reach) -> Loaded {
    let mut out = Loaded::default();
    let mut read = 0u64;
    for f in files {
        if out.problem.is_some() {
            break;
        }
        let mut chain = Vec::new();
        load_file(f, home, 0, reach, &mut chain, &mut read, &mut out);
    }
    out
}

/// Why `read_capped_in` read nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    /// Not opened, under `Reach::Here`: a link (or a device) where a file was expected. In words
    /// beside it.
    Off(crate::discover::Off, String),
    /// Too big, refused, a share's hiccup: unknown, never "not there". In words.
    Failed(String),
}

/// Up to `max` bytes of a file: Ok(None) when it is not there, Err for anything else (too big,
/// refused, a share's hiccup: unknown, never "not there").
pub fn read_capped(path: &Path, max: u64) -> Result<Option<Vec<u8>>, String> {
    read_capped_in(path, max, crate::walk::Reach::Ask).map_err(|e| match e {
        Unread::Off(_, w) | Unread::Failed(w) => w,
    })
}

/// The command line's read of a file in a repo's folders (A-Repos-1): its folder walked from the
/// drive down by the guard (`walk::hold`'s first walk: the path rule with no server, each step
/// opened as itself, a junction onto this PC judged by its target, nothing else followed, no name
/// ending in a dot or a space), and the file opened through that held folder
/// (`cli_guard::read_capped_at`: never a link, never a placeholder, shared every way, the handle
/// let go before this returns). So the bytes judged are the ones at the walked place, the place
/// git is run in (`read::read` holds it with `walk::hold`). Ok(None): not there.
fn read_walked(path: &Path, max: u64) -> Result<Option<Vec<u8>>, Unread> {
    use crate::cli_guard::{self as guard, ReadRefusal, Refusal, WalkRefusal as W, WalkRules};
    use crate::discover::Off;
    let shown = || crate::text::shown_path(path);
    let c = guard::check_path(path, Path::new(""), &crate::walk::NoServers).map_err(|r| match r {
        Refusal::UnknownServer | Refusal::ServerForm | Refusal::VerbatimShare => Unread::Off(Off::OffMachine, format!("{} may be on another machine", shown())),
        Refusal::Device => Unread::Off(Off::Device, format!("{} is a device path", shown())),
        r => Unread::Failed(format!("{}: {}", shown(), r.word())),
    })?;
    let (Some(folder), Some(name)) = (c.parent(), path.file_name()) else { return Err(Unread::Failed(format!("{} is no file's path", shown()))) };
    let w = match guard::walk(&folder, WalkRules { junctions: true, ..WalkRules::default() }) {
        Ok(w) => w,
        // Not there (or a file on the way, as Windows' "path not found"): nothing to read.
        Err(W::Missing { .. } | W::NotAFolder) => return Ok(None),
        Err(W::Network) => return Err(Unread::Off(Off::OffMachine, format!("{} may be on another machine", shown()))),
        Err(W::Device) => return Err(Unread::Off(Off::Device, format!("{} is not on a disk of this PC", shown()))),
        Err(W::OddName) => return Err(Unread::Off(Off::OddName, format!("{} has a name git would read as another", shown()))),
        Err(W::Link | W::TooDeep) => return Err(Unread::Off(Off::Link, format!("{} is reached through a link", shown()))),
        Err(r) => return Err(Unread::Failed(format!("{}: {}", shown(), r.os_error().map_or_else(|| r.word().to_string(), crate::walk::error_text)))),
    };
    let Some(held) = w.folder() else { return Err(Unread::Failed(format!("{}: its folder is not held", shown()))) };
    match guard::read_capped_at(held, name, max) {
        Ok(b) => Ok(Some(b)),
        Err(ReadRefusal::Missing) => Ok(None),
        Err(ReadRefusal::Link) => Err(Unread::Off(Off::Link, format!("{} is a link", shown()))),
        Err(ReadRefusal::Device) => Err(Unread::Off(Off::Device, format!("{} is not a file on a disk", shown()))),
        Err(ReadRefusal::Elsewhere) => Err(Unread::Off(Off::OffMachine, format!("{} leads elsewhere", shown()))),
        Err(ReadRefusal::NotAFile) => Err(Unread::Failed(format!("{} is not a file (a folder, or online-only)", shown()))),
        Err(ReadRefusal::TooBig) => Err(Unread::Failed(format!("{} is larger than {} KiB", shown(), max / 1024))),
        Err(ReadRefusal::Io(e)) => Err(Unread::Failed(format!("{}: {}", shown(), crate::walk::error_words(&e)))),
    }
}

/// `read_capped` with a reach: `Here` reads the file through the guard's walk of its folder
/// (`read_walked`: nothing followed but a junction judged onto this PC, the file never through a
/// link); `Ask` opens it as the window always has.
pub fn read_capped_in(path: &Path, max: u64, reach: crate::walk::Reach) -> Result<Option<Vec<u8>>, Unread> {
    use std::io::Read;
    if reach == crate::walk::Reach::Here {
        return read_walked(path, max);
    }
    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if matches!(e.raw_os_error(), Some(2 | 3)) => return Ok(None),
        Err(e) => return Err(Unread::Failed(format!("{}: {}", crate::text::shown_path(path), crate::walk::error_words(&e)))),
    };
    let fail = |e: std::io::Error| Unread::Failed(format!("{}: {}", crate::text::shown_path(path), crate::walk::error_words(&e)));
    let mut buf = Vec::new();
    f.take(max + 1).read_to_end(&mut buf).map_err(fail)?;
    if buf.len() as u64 > max {
        return Err(Unread::Failed(format!("{} is larger than {} KiB", crate::text::shown_path(path), max / 1024)));
    }
    Ok(Some(buf))
}

fn same_file_key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}

fn load_file(path: &Path, home: Option<&Path>, depth: usize, reach: crate::walk::Reach, chain: &mut Vec<String>, read: &mut u64, out: &mut Loaded) {
    if depth > MAX_DEPTH {
        out.problem = Some(format!("includes nested more than {MAX_DEPTH} deep at {}", crate::text::shown_path(path)));
        return;
    }
    let key = same_file_key(path);
    if chain.contains(&key) {
        // A cycle: git refuses it ("exceeded maximum include depth"), and so does VibeRepos.
        out.problem = Some(format!("{} includes itself", crate::text::shown_path(path)));
        return;
    }
    if out.files >= MAX_FILES {
        out.problem = Some(format!("includes read more than {MAX_FILES} files at {}", crate::text::shown_path(path)));
        return;
    }
    let bytes = match read_capped_in(path, MAX_FILE, reach) {
        Ok(Some(b)) => b,
        Ok(None) => return,
        Err(Unread::Off(off, w)) => {
            out.problem = Some(w);
            out.off = Some(off);
            return;
        }
        Err(Unread::Failed(e)) => {
            out.problem = Some(e);
            return;
        }
    };
    out.files += 1;
    if depth > 0 {
        out.included.push(path.to_path_buf());
    }
    *read += bytes.len() as u64;
    if *read > MAX_TOTAL {
        out.problem = Some(format!("includes read more than {} KiB in all at {}", MAX_TOTAL / 1024, crate::text::shown_path(path)));
        return;
    }
    let entries = match parse(&bytes) {
        Ok(e) => e,
        Err(e) => {
            out.problem = Some(format!("{}, {e}", crate::text::shown_path(path)));
            return;
        }
    };
    if out.entries.len() + entries.len() > MAX_ENTRIES {
        out.problem = Some(format!("includes hold more than {MAX_ENTRIES} entries at {}", crate::text::shown_path(path)));
        return;
    }
    chain.push(key);
    for e in entries {
        let include = e.key == "path" && (e.section == "include" && e.sub.is_none() || e.section == "includeif" && e.sub.is_some());
        let target = if include { e.value.clone() } else { None };
        // Checked at each entry too: a parent's entries after an include come on top of the
        // child's, so the check above alone is not a total (RIN4-2).
        if out.entries.len() >= MAX_ENTRIES {
            out.problem = Some(format!("includes hold more than {MAX_ENTRIES} entries at {}", crate::text::shown_path(path)));
            break;
        }
        let key = if e.section == "include" { "include.path" } else { "includeIf.<condition>.path" };
        out.entries.push(e);
        // An include git reads from the folder IT runs in (window round 2, H2: `C:evil.cfg`, a
        // drive with no folder, and `/x`, a root with no drive; measured, git 2.53): VibeRepos
        // cannot be sure which file that is, so the repo is not read.
        if let Some(t) = target.as_deref()
            && let Some(why) = include_from_cwd(t)
        {
            out.problem = Some(format!("an include {why}"));
            break;
        }
        if let Some(t) = target
            && let Some(p) = include_path(&t, path, home)
        {
            // An include that may be on another machine (by where it leads: a share, a
            // mapped drive, a link on the way) is asked the way a gitdir is; a device path
            // is never opened (IN-VibeRepos-2, RIN4-1). The command line's reach follows one on
            // this PC (a junction on the way judged by where it leads, the file read through the
            // guard's walk) and never asks one elsewhere: the repo is then not opened, the
            // include's key named as data.
            if let Err(e) = crate::walk::answers(&p, reach) {
                if let crate::walk::NotNow::Off(off) = e {
                    out.off = Some(off);
                    out.off_key = Some(key);
                }
                out.problem = Some(format!("an include: {e}"));
                break;
            }
            load_file(&p, home, depth + 1, reach, chain, read, out);
            if out.problem.is_some() {
                break;
            }
        }
    }
    chain.pop();
}

/// Why git would read an include's path from the folder it runs in (a drive with no folder after
/// it, `C:x`; a root with no drive, `/x` or `\x`), in words; None otherwise. Pure.
pub fn include_from_cwd(value: &str) -> Option<&'static str> {
    let b = value.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && !matches!(b.get(2), Some(b'\\' | b'/')) {
        return Some("names a drive without a folder, which git reads from the folder it runs in");
    }
    let rooted = matches!(b.first(), Some(b'\\' | b'/')) && !matches!(b.get(1), Some(b'\\' | b'/'));
    rooted.then_some("names a folder without its drive, which git reads from the drive it runs on")
}

/// Where an include points: `~/x` under `home`, a relative path beside the including file, an
/// absolute one as it is. Empty or `%(prefix)/` ones lead nowhere VibeRepos reads (None).
pub fn include_path(value: &str, from: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let v = value.replace('/', "\\");
    if v.is_empty() || v.starts_with("%(prefix)") {
        return None;
    }
    if let Some(rest) = v.strip_prefix("~\\") {
        return home.map(|h| h.join(rest));
    }
    let p = PathBuf::from(&v);
    if p.is_absolute() || v.starts_with("\\\\") { Some(p) } else { Some(from.parent()?.join(p)) }
}

impl Loaded {
    /// The last value of `section.key` (no subsection), as git takes the last one.
    pub fn get(&self, section: &str, key: &str) -> Option<&Entry> {
        self.entries.iter().rev().find(|e| e.section == section && e.sub.is_none() && e.key == key)
    }

    /// A boolean the way git reads one (a bare key is true); None when absent or not a boolean.
    pub fn boolean(&self, section: &str, key: &str) -> Option<bool> {
        let e = self.get(section, key)?;
        parse_bool(e.value.as_deref())
    }

    /// The filter drivers the files define a program for (`filter.<driver>.clean`, `.smudge`,
    /// `.process`), each once, in the order first seen.
    pub fn filters(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in &self.entries {
            if e.section == "filter"
                && matches!(e.key.as_str(), "clean" | "smudge" | "process")
                && let Some(d) = &e.sub
                && !out.contains(d)
            {
                out.push(d.clone());
            }
        }
        out
    }

    /// The settings that name a program git would run on fetch (SPEC section 3, and a few more:
    /// DECISIONS.md): `core.sshCommand`, `core.gitProxy`, `core.askPass`,
    /// `core.alternateRefsCommand`, `credential.helper` (also per URL), `remote.<name>.uploadpack`
    /// and `remote.<name>.vcs` (a remote helper by name). An empty value names none.
    pub fn fetch_commands(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in &self.entries {
            if e.value.as_deref().is_some_and(|v| v.trim().is_empty()) {
                continue;
            }
            let name = match (e.section.as_str(), e.sub.is_some(), e.key.as_str()) {
                ("core", false, "sshcommand") => "core.sshCommand",
                ("core", false, "gitproxy") => "core.gitProxy",
                ("core", false, "askpass") => "core.askPass",
                ("core", false, "alternaterefscommand") => "core.alternateRefsCommand",
                // Git for Windows: the variables removed before git starts a child; naming the
                // ones that carry the overrides would hand the children the repo's own programs
                // (REPOSP-N-1; every call pins it too: `run::UNSETENVVARS`).
                ("core", false, "unsetenvvars") => "core.unsetenvvars",
                ("credential", _, "helper") => "credential.helper",
                ("remote", true, "uploadpack") => "remote.<name>.uploadpack",
                ("remote", true, "vcs") => "remote.<name>.vcs",
                _ => continue,
            };
            if !out.iter().any(|o| o == name) {
                out.push(name.to_string());
            }
        }
        out
    }

    /// The settings that change where or how a fetch reaches the network, or what it writes
    /// (VibeRepos.adv must 3 and 4): a fetch keeps the user's own credential helper, so a repo's
    /// config must not be able to send that stored sign-in through a proxy of its choosing, to a
    /// host it rewrites a URL to, over plain http, with certificate checks off, or to another
    /// machine as a file share, nor make the fetch overwrite local branches or delete local tags.
    /// Generic names only (a remote's or URL's own name never appears): `http.*` (any http
    /// setting, per URL too), `url.*` (insteadOf rewrites), `credential.*` (beyond the helper,
    /// which `fetch_commands` names), `remote.<name>.proxy`, `remote.<name>.proxyAuthMethod`,
    /// `fetch.bundleURI`, `transfer.bundleURI`, `remote.<name>.url` that names a program or another
    /// machine as a file share (`url_form`: `Refused`; plain http and git:// are the caller's to
    /// judge by its reach), `remote.<name>.fetch` writing outside `refs/remotes/` (`refspec_ok`:
    /// a forced tag refspec overwrites local tags, and with prune deletes them, REPOS-N-3),
    /// `remote.<name>.pruneTags` / `fetch.pruneTags` set true (deletes local tags), any
    /// `remotes.<group>` (a remote group: a fetch by that name fetches members nothing judged,
    /// `REMOTE_GROUP`), and a remote
    /// section without a `url` (git would take its URL from a legacy file or its name,
    /// REPOS-N-8). A local path remote is judged by where it leads by the caller
    /// (`read::check_config_in`), which this pure reader cannot.
    pub fn fetch_settings(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in &self.entries {
            let v = e.value.as_deref();
            let sub = e.sub.is_some();
            let name = match (e.section.as_str(), sub, e.key.as_str()) {
                ("http", _, _) => "http.*",
                ("url", _, _) => "url.*",
                ("credential", _, k) if k != "helper" => "credential.*",
                ("remote", true, "proxy") => "remote.<name>.proxy",
                ("remote", true, "proxyauthmethod") => "remote.<name>.proxyAuthMethod",
                ("fetch", false, "bundleuri") => "fetch.bundleURI",
                ("transfer", false, "bundleuri") if parse_bool(v) != Some(false) => "transfer.bundleURI",
                ("remote", true, "url") if matches!(url_form(v.unwrap_or("")), UrlForm::Refused) => "remote.<name>.url",
                ("remote", true, "fetch") if !refspec_ok(v.unwrap_or("")) => "remote.<name>.fetch",
                ("remote", true, "prunetags") if parse_bool(v) != Some(false) => "remote.<name>.pruneTags",
                ("fetch", false, "prunetags") if parse_bool(v) != Some(false) => "fetch.pruneTags",
                // A remote group (review H2): `git fetch <name>` takes a group of that name FIRST
                // and fetches its members (paths, URLs, other groups, itself: without end), none
                // of which `git remote -v` lists or anything judges.
                ("remotes", _, _) => REMOTE_GROUP,
                _ => continue,
            };
            if !out.iter().any(|o| o == name) {
                out.push(name.to_string());
            }
        }
        // A remote section with keys but no url (`remote.pushDefault` and friends have no name).
        let mut named: Vec<&str> = Vec::new();
        for e in self.entries.iter().filter(|e| e.section == "remote") {
            if let Some(n) = e.sub.as_deref()
                && !named.contains(&n)
            {
                named.push(n);
            }
        }
        if named.iter().any(|n| !self.entries.iter().any(|e| e.section == "remote" && e.sub.as_deref() == Some(n) && e.key == "url" && e.value.as_deref().is_some_and(|v| !v.trim().is_empty()))) {
            out.push("remote.<name> without url".into());
        }
        out
    }

    /// A partial clone (`extensions.partialClone`, or any `remote.<name>.promisor` true): a read
    /// may fetch the objects it lacks from that remote, through the programs its config names,
    /// unless git honours `GIT_NO_LAZY_FETCH` (2.44 and newer; REPOS-N-2).
    pub fn promisor(&self) -> bool {
        self.entries.iter().any(|e| (e.section == "extensions" && e.sub.is_none() && e.key == "partialclone" && e.value.as_deref().is_some_and(|v| !v.trim().is_empty())) || (e.section == "remote" && e.sub.is_some() && e.key == "promisor" && parse_bool(e.value.as_deref()) == Some(true)))
    }

    /// Every `remote.<name>.url` value, each once, at most 64 (the command line judges a local
    /// path among them by where it leads).
    pub fn remote_urls(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in &self.entries {
            if e.section == "remote"
                && e.sub.is_some()
                && matches!(e.key.as_str(), "url" | "pushurl")
                && let Some(v) = &e.value
                && !out.contains(v)
            {
                out.push(v.clone());
                if out.len() >= 64 {
                    break;
                }
            }
        }
        out
    }

    /// Each remote's `url` values (the ones a fetch uses: no `pushurl`), by remote name, in the
    /// order written; at most 64 in all.
    pub fn fetch_urls(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for e in &self.entries {
            if e.section == "remote"
                && e.key == "url"
                && let (Some(name), Some(v)) = (&e.sub, &e.value)
            {
                out.push((name.clone(), v.clone()));
                if out.len() >= 64 {
                    break;
                }
            }
        }
        out
    }

    /// The remotes whose `remote.<name>.skipFetchAll` (or its old synonym `skipDefaultUpdate`) is
    /// true, the last occurrence of either as git takes it: `fetch --all` passes them over.
    pub fn skip_fetch_all(&self) -> Vec<String> {
        let mut last: Vec<(String, bool)> = Vec::new();
        for e in self.entries.iter().filter(|e| e.section == "remote" && matches!(e.key.as_str(), "skipfetchall" | "skipdefaultupdate")) {
            let Some(name) = &e.sub else { continue };
            let on = parse_bool(e.value.as_deref()) == Some(true);
            match last.iter_mut().find(|(n, _)| n == name) {
                Some(x) => x.1 = on,
                None => last.push((name.clone(), on)),
            }
        }
        last.into_iter().filter(|(_, on)| *on).map(|(n, _)| n).collect()
    }

    /// Each remote's `pushurl` values, by remote name, in the order written; at most 64 in all.
    pub fn push_urls(&self) -> Vec<(String, String)> {
        self.entries.iter().filter(|e| e.section == "remote" && e.key == "pushurl").filter_map(|e| Some((e.sub.clone()?, e.value.clone()?))).take(64).collect()
    }

    /// The paths the config names that git itself opens on a read (`core.worktree`,
    /// `core.excludesFile`, `core.attributesFile`), each with its key: the command line opens
    /// no repo whose config names one off this machine.
    pub fn read_paths(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        for (key, name) in [("worktree", "core.worktree"), ("excludesfile", "core.excludesFile"), ("attributesfile", "core.attributesFile")] {
            for e in self.entries.iter().filter(|e| e.section == "core" && e.sub.is_none() && e.key == key) {
                if let Some(v) = e.value.as_deref().filter(|v| !v.trim().is_empty()) {
                    out.push((name, v.to_string()));
                }
            }
        }
        out
    }
}

/// What a remote URL is to a fetch that carries the user's stored sign-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UrlForm {
    /// https, or ssh (`ssh://`, `user@host:path`) to a named host.
    Network,
    /// Plain http or git:// to a named host: no certificate, so a sign-in could be read on the
    /// way. Fetched all the same, by the window and the command line alike (help says so).
    Plain,
    /// A plain path or `file:///X:/...` with no host: fine only where it leads to this machine
    /// (judged by the caller with `walk::place`); the path as git would take it.
    Local(String),
    /// Anything else: a remote helper (`x::y`, `ext::`), `file://host/...`,
    /// a share (`\\host\...`, `//host/...`), a host or user that starts with `-`, a control
    /// character or a space in it.
    Refused,
}

/// A remote URL's form (`UrlForm`), by its text alone.
pub fn url_form(raw: &str) -> UrlForm {
    let s = raw.trim();
    if s.is_empty() || s.chars().any(|c| c.is_control() || c == ' ') {
        return UrlForm::Refused;
    }
    // A drive letter is a path to git for Windows (`C:x` is no host `C`): judged as one.
    let b = s.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return if matches!(b.get(2), Some(b'\\' | b'/')) { UrlForm::Local(s.replace('/', "\\")) } else { UrlForm::Refused };
    }
    let u = crate::remote::parse(s);
    let host_ok = |h: &Option<String>| h.as_deref().is_some_and(|h| !h.is_empty() && !h.starts_with('-'));
    // The user part of an ssh URL is handed to ssh as an argument too: never an option.
    let user_dash = s.split("://").last().unwrap_or(s).starts_with('-');
    match u.kind {
        crate::remote::Kind::Https | crate::remote::Kind::Ssh | crate::remote::Kind::Scp if host_ok(&u.host) && !user_dash => UrlForm::Network,
        crate::remote::Kind::Http | crate::remote::Kind::Git if host_ok(&u.host) => UrlForm::Plain,
        crate::remote::Kind::Local => {
            let p = &u.path;
            if let Some(rest) = s.get(..7).filter(|x| x.eq_ignore_ascii_case("file://")).map(|_| &s[7..]) {
                // git URL-decodes a `file://` URL before it opens it (`%6A` is `j`, `j%2E` is
                // `j.`, which Windows opens as `j`): judged as git will open it (window round 1),
                // never by the escaped text. Not text, or a control character once decoded: refused.
                let Some(decoded) = percent_decoded(rest) else { return UrlForm::Refused };
                if decoded.chars().any(|c| c.is_control()) {
                    return UrlForm::Refused;
                }
                let rest = decoded.as_str();
                // `file:///C:/x` (no host) is a local path; `file://host/x` (or `localhost`, which
                // git does not take either) is another machine's or nothing.
                let drive = |p: &str| p.len() >= 3 && p.as_bytes()[0].is_ascii_alphabetic() && p.as_bytes()[1] == b':' && matches!(p.as_bytes()[2], b'/' | b'\\');
                return match rest.strip_prefix('/') {
                    Some(path) if drive(path) => UrlForm::Local(path.replace('/', "\\")),
                    _ => UrlForm::Refused,
                };
            }
            let p = p.replace('/', "\\");
            let b = p.as_bytes();
            // A share, a path on the current drive's root (`\x`) or a drive's current folder
            // (`C:x`): either another machine's or a place that depends on who asks.
            let drive_relative = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && b.get(2) != Some(&b'\\');
            if p.starts_with('\\') || drive_relative {
                return UrlForm::Refused;
            }
            UrlForm::Local(p)
        }
        _ => UrlForm::Refused,
    }
}

/// `s` with every `%` and two hex digits decoded to that byte, as git's `url_decode` does (a `%`
/// not followed by two hex digits stays as it is); None when the bytes are not UTF-8.
fn percent_decoded(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c)))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// What the command line makes of a remote URL that names a place on this PC (REPOS3-N-1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HereLocal {
    /// Not a local spelling: https, ssh, plain http, git:// (judged by `url_form`).
    NotLocal,
    /// A spelling git opens exactly as written, as the absolute path it opens (`X:\a\b`).
    Path(PathBuf),
    /// Any other spelling of a local or share place: refused, never fetched.
    Refused,
}

/// The command line's local-remote rule (REPOS3-N-1, default deny): of the spellings git takes for
/// a repository on this PC, only those whose text git opens exactly as written, so the folder
/// judged is the folder git fetches from. Measured with git 2.53:
/// - accepted: an absolute drive path (`X:\a\b`, `X:/a/b`, mixed) and `file:///X:/a/b`, each part a
///   plain name (`walk::odd_name`: no `.`/`..`, no trailing dot or space), no empty part, no
///   trailing separator, no `%` (git URL-decodes a `file://` URL: `%74` is `t`; a plain path keeps
///   it, refused all the same), no last part `.git` (git's upload-pack tries `<p>\.git`, `<p>`,
///   `<p>.git\.git`, `<p>.git`: the caller requires a repo AT `<p>`, which wins first);
/// - refused: `file://X:/...` and `file://host/...` (`localhost` too: a share), a share or verbatim
///   path (`\\...`, `//...`), `FILE:///...` in any other case than lower (a remote helper to git), a part
///   that is a device name (`CON`, `nul.x`, `COM1`, `CONIN$`: `reserved_name`), an MSYS path (`/c/x`: git takes it as `C:\x`), a relative path (git
///   takes it from its current folder), `~`, a drive-relative `X:x`, `..`/`.` parts and a trailing
///   `/` or `/.git` (git takes them), a trailing dot or space (git takes `X:/a/b.` for an ssh host
///   `X`), a `%` escape, a bundle (a file: the caller's hold needs a folder), and anything else.
pub fn here_local(raw: &str) -> HereLocal {
    // A value with spaces around it was quoted (the parser trims the rest): refused, never trimmed.
    let s = raw;
    if s.trim() != s {
        return HereLocal::Refused;
    }
    match url_form(s) {
        UrlForm::Network | UrlForm::Plain => return HereLocal::NotLocal,
        // A space or a control character, a helper, a share: refused as before.
        UrlForm::Refused => return HereLocal::Refused,
        UrlForm::Local(_) => {}
    }
    // Only the exact lower-case scheme (REPOS3-N-7): git takes `FILE://...` as the remote helper
    // `FILE` (`git-remote-FILE`).
    let path = match s.strip_prefix("file:///") {
        Some(rest) => rest,
        None if s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) => return HereLocal::Refused,
        None => s,
    };
    let b = path.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    if !drive || path.contains('%') {
        return HereLocal::Refused;
    }
    let parts: Vec<&str> = path[3..].split(['\\', '/']).collect();
    let plain = |p: &str| !p.is_empty() && !crate::walk::odd_name(&p.encode_utf16().collect::<Vec<u16>>()) && !reserved_name(p);
    if parts.iter().any(|p| !plain(p)) || parts.last().is_some_and(|p| p.eq_ignore_ascii_case(".git")) {
        return HereLocal::Refused;
    }
    HereLocal::Path(PathBuf::from(format!("{}:\\{}", &path[..1], parts.join("\\"))))
}

/// The one transport git may use for a remote URL the command line took (REPOS3-N-5, the net):
/// `file` for a local path it took (`here_local`), `https` or `ssh` for a network URL
/// (`UrlForm::Network`), `http` or `git` for plain http and git:// to a host (`UrlForm::Plain`,
/// fetched as the window fetches them); None for anything the command line never fetches. Handed
/// to git as `GIT_ALLOW_PROTOCOL`, so a text git reads otherwise cannot switch transports.
pub fn here_protocol(raw: &str) -> Option<&'static str> {
    match here_local(raw) {
        HereLocal::Path(_) => Some("file"),
        HereLocal::Refused => None,
        HereLocal::NotLocal => match (url_form(raw), crate::remote::parse(raw.trim()).kind) {
            (UrlForm::Network, crate::remote::Kind::Https) => Some("https"),
            (UrlForm::Network, crate::remote::Kind::Ssh | crate::remote::Kind::Scp) => Some("ssh"),
            (UrlForm::Plain, crate::remote::Kind::Http) => Some("http"),
            (UrlForm::Plain, crate::remote::Kind::Git) => Some("git"),
            _ => None,
        },
    }
}

/// A path part Windows reads as a device (REPOS3-N-5): `CON`, `PRN`, `AUX`, `NUL`, `COM0`-`COM9`,
/// `LPT0`-`LPT9` (and `COM¹²³`/`LPT¹²³`), `CONIN$`, `CONOUT$`, in any case, alone or with an
/// extension, with any spaces before the extension (`nul .txt`). Git for Windows'
/// `is_valid_win32_path` rejects such a part, and then takes a drive path for an ssh host (the
/// drive letter), so a remote holding one is refused.
pub fn reserved_name(part: &str) -> bool {
    let base = part.split('.').next().unwrap_or("").trim_end_matches(' ').to_lowercase();
    let numbered = |p: &str| base.strip_prefix(p).is_some_and(|n| n.len() <= 2 && (n.chars().count() == 1) && n.chars().all(|c| c.is_ascii_digit() || matches!(c, '\u{00B9}' | '\u{00B2}' | '\u{00B3}')));
    matches!(base.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$") || numbered("com") || numbered("lpt")
}

/// A fetch refspec that writes only remote-tracking refs: `[+]src[:dst]` whose `dst` is empty or
/// absent (FETCH_HEAD only) or under `refs/remotes/`, without `..`, `@{`, a control character or a
/// space; a negative refspec (`^...`) writes nothing. Tags still arrive by git's auto-follow,
/// which never overwrites one (REPOS-N-3: a `refs/tags/` destination could).
pub fn refspec_ok(spec: &str) -> bool {
    let s = spec.trim();
    if s.chars().any(|c| c.is_control() || c == ' ') {
        return false;
    }
    if s.starts_with('^') {
        return true;
    }
    let s = s.strip_prefix('+').unwrap_or(s);
    let Some((_, dst)) = s.split_once(':') else { return true };
    if dst.is_empty() {
        return true;
    }
    dst.starts_with("refs/remotes/") && !dst.contains("..") && !dst.contains("@{") && !dst.contains(':')
}

/// git's booleans: true, yes, on, 1 (and a bare key); false, no, off, 0 and the empty string.
pub fn parse_bool(v: Option<&str>) -> Option<bool> {
    let Some(v) = v else { return Some(true) };
    match v.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" | "" => Some(false),
        n => n.parse::<i64>().ok().map(|n| n != 0),
    }
}

/// The `-c` arguments that switch a repo's filter drivers off for one git call. None when a
/// driver's name cannot be written as a `-c` key (it holds `=`, which git splits at, or a line
/// break): such a repo is not read with status at all.
pub fn filter_overrides(drivers: &[String]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for d in drivers {
        if d.contains(['=', '\n', '\r', '\0']) {
            return None;
        }
        for (k, v) in [("clean", ""), ("smudge", ""), ("process", ""), ("required", "false")] {
            out.push("-c".to_string());
            out.push(format!("filter.{d}.{k}={v}"));
        }
    }
    Some(out)
}
