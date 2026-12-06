//! Folders of a test's own under the system's temporary folder, removed
//! when the test is done with them, even when it fails (panics): a test
//! run leaves nothing behind there. Shared by the tests under `tests/` and
//! the unit tests under `src/` (`src/lib.rs`).
//!
//! Set `PROM_KEEP_TEST_DIRS=1` to keep them, to look at what a failing
//! test left.

use std::ffi::OsStr;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A new, empty folder `<temp>/<name>-<process>-<n>`, unique to the test,
/// removed with what is in it when this is dropped. It stands for its path
/// (or, after [`TempDir::at`], for a path in it).
pub struct TempDir {
    root: PathBuf,
    path: PathBuf,
}

impl TempDir {
    pub fn new(name: &str) -> TempDir {
        TempDir::new_in(&std::env::temp_dir(), name)
    }

    /// [`TempDir::new`], in the folder `parent` (made if missing).
    pub fn new_in(parent: &Path, name: &str) -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let root = parent.join(format!(
            "{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)
            .unwrap_or_else(|e| panic!("cannot make {}: {e}", root.display()));
        TempDir {
            path: root.clone(),
            root,
        }
    }

    /// The same folder (still removed when this is dropped), standing for
    /// `path` now: a file in it, or the folder as `canonicalize` names it.
    pub fn at(mut self, path: impl Into<PathBuf>) -> TempDir {
        TempDir {
            root: std::mem::take(&mut self.root),
            path: path.into(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if self.root.as_os_str().is_empty()
            || std::env::var_os("PROM_KEEP_TEST_DIRS").is_some_and(|v| v == "1")
        {
            return;
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<OsStr> for TempDir {
    fn as_ref(&self) -> &OsStr {
        self.path.as_os_str()
    }
}
