//! What the controller asks of the outside world: find git, find the roots on a first start,
//! walk, read a repo, fetch one. `System` is the real thing;
//! `fake::World` scripts it for the window tests (they run without git).

use crate::fetch::Outcome;
use crate::gitexe::{self, Git};
use crate::read::{Ctx, Info};
use crate::walk::{Found, Progress, Walked};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub trait Backend: Send + Sync {
    /// git.exe: a chosen one first (still a file named git.exe), then PATH and the usual folders.
    /// `picked`: chosen just now with Choose git.exe…, so its own answer is given even when it
    /// fails (a kept one that fails gives way to the search).
    fn find_git(&self, chosen: Option<&Path>, picked: bool) -> gitexe::Found;
    /// A first start's roots: the usual folders that exist and hold a repo within three levels.
    fn first_roots(&self) -> Vec<PathBuf>;
    fn walk(&self, roots: &[PathBuf], cancel: &AtomicBool, progress: &dyn Fn(&Progress)) -> Walked;
    fn read(&self, git: &Git, found: &Found) -> Info;
    fn fetch(&self, git: &Git, found: &Found) -> Outcome;
}

/// The usual places, in order.
pub fn candidates(profile: Option<&Path>) -> Vec<PathBuf> {
    // The drive letter is put in at run time, so that a search of the exe for the build PC's own
    // paths finds none (two plain texts can end up side by side in the exe).
    let mut v = vec![PathBuf::from(format!("{}:\\Projects", 'C'))];
    if let Some(p) = profile {
        for rel in ["source\\repos", "Documents\\GitHub", "Projects", "repos", "src", "dev", "code"] {
            v.push(p.join(rel));
        }
    }
    v.extend(["C:\\src", "C:\\dev", "C:\\repos", "C:\\code"].map(PathBuf::from));
    v
}

pub struct System {
    /// %LOCALAPPDATA%\com.tedkj.viberepos (or the portable data folder): where the hooks folder
    /// that does not exist is named.
    pub local_data: PathBuf,
    /// Added to git's environment (tests only).
    pub extra_env: Vec<(OsString, OsString)>,
}

impl System {
    pub fn ctx(&self, git: &Git) -> Ctx {
        let mut c = Ctx::new(git.clone(), &self.local_data);
        c.extra_env = self.extra_env.clone();
        c
    }
}

impl Backend for System {
    fn find_git(&self, chosen: Option<&Path>, picked: bool) -> gitexe::Found {
        gitexe::find(chosen, picked).0
    }

    fn first_roots(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for c in candidates(crate::host::profile().as_deref()) {
            if out.iter().any(|o| o.as_os_str().eq_ignore_ascii_case(c.as_os_str())) {
                continue;
            }
            if matches!(crate::walk::attributes(&c), Ok(Some(a)) if a & crate::walk::ATTR_DIRECTORY != 0) && crate::walk::holds_a_repo(&c, 3) {
                out.push(c);
            }
        }
        out
    }

    fn walk(&self, roots: &[PathBuf], cancel: &AtomicBool, progress: &dyn Fn(&Progress)) -> Walked {
        crate::walk::walk(roots, cancel, progress)
    }

    fn read(&self, git: &Git, found: &Found) -> Info {
        crate::read::read(&self.ctx(git), found)
    }

    fn fetch(&self, git: &Git, found: &Found) -> Outcome {
        crate::fetch::fetch(&self.ctx(git), found)
    }
}
