//! What a project may do outside itself (spec/system.md §7): the
//! `[permissions]` table of `prom.toml`, or what `prom run --allow` grants a
//! single file for one run. The checker written in prom finds which
//! operations each flow uses and reports a path written out that no grant
//! covers (E0420); while running, each operation checks the actual path
//! again ([`Permissions::may_read`]).
//!
//! Without a grant a program may read the files of its own project, as
//! `read file` always could, and write none. `read` and `write` grant
//! folders (steps S4 and S5, spec/system.md §17), `environment` the
//! variables a program may read (S6), `run` the programs it may run (S7,
//! `runtime::process::may_run`), `tasks` the phrases of tasks (S8) and
//! `network` the addresses a program may listen on and connect to (S9,
//! `runtime::sockets::granted`); `unsafe` is read and checked here so
//! that a `prom.toml` written for a later step is accepted now.

use std::path::{Component, Path, PathBuf, Prefix};

/// The kinds of `[permissions]`, in the order the design lists them.
pub const KINDS: [&str; 7] = [
    "read",
    "write",
    "environment",
    "run",
    "network",
    "tasks",
    "unsafe",
];

/// What `[permissions]` grants, as written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Permissions {
    /// Folders the program may read: relative to the project root, `~`
    /// for the home folder, absolute, or `*` for every folder.
    pub read: Vec<String>,
    /// Folders it may write, make and delete in (and so read).
    pub write: Vec<String>,
    /// Environment variables it may read; `*` at the end only.
    pub environment: Vec<String>,
    /// Programs it may run, by name or path.
    pub run: Vec<String>,
    /// `listen <address>` and `connect <address>` lines.
    pub network: Vec<String>,
    /// Whether it may start tasks and make channels.
    pub tasks: bool,
    /// Modules that may hold `unsafe` code.
    pub unsafe_modules: Vec<String>,
}

/// What `prom run --allow` granted for this run, if it was given: a
/// project loaded without `prom.toml` takes it (spec/system.md §7.2, §18
/// Q6). Never read from an environment variable.
static ALLOWED: std::sync::OnceLock<Permissions> = std::sync::OnceLock::new();

/// Grant `p` to every project loaded without `prom.toml` in this process
/// (`prom run --allow`). Only the first call counts.
pub fn allow_for_run(p: Permissions) {
    let _ = ALLOWED.set(p);
}

/// What `prom run --allow` granted, or nothing.
pub fn allowed() -> Permissions {
    ALLOWED.get().cloned().unwrap_or_default()
}

impl Permissions {
    /// The grants as the trace of a run shows them: each kind given, in
    /// the order of [`KINDS`].
    pub fn to_json(&self) -> serde_json::Value {
        let mut out = serde_json::Map::new();
        let lists = [
            ("read", &self.read),
            ("write", &self.write),
            ("environment", &self.environment),
            ("run", &self.run),
            ("network", &self.network),
        ];
        for (k, v) in lists {
            if !v.is_empty() {
                out.insert(k.into(), serde_json::json!(v));
            }
        }
        if self.tasks {
            out.insert("tasks".into(), serde_json::json!(true));
        }
        if !self.unsafe_modules.is_empty() {
            out.insert("unsafe".into(), serde_json::json!(self.unsafe_modules));
        }
        serde_json::Value::Object(out)
    }

    /// Whether nothing is granted beyond the defaults.
    pub fn is_empty(&self) -> bool {
        *self == Permissions::default()
    }

    /// The folders the program may read outside its project (`read` and
    /// `write`), each made whole: `~` is the home folder, a relative one
    /// starts at `root`, and `.` and `..` are taken away; written as
    /// [`slashed`] writes them. `*` stays `*`.
    pub fn reads(&self, root: &Path) -> Vec<String> {
        let home = home();
        self.read
            .iter()
            .chain(&self.write)
            .map(|f| {
                if f == "*" {
                    return "*".to_string();
                }
                slashed(&whole(f, root, home.as_deref()))
            })
            .collect()
    }

    /// Whether `path` (whole, its links followed) is in a folder the
    /// program may read outside the project. Each granted folder is
    /// compared with its links followed too, so a link that leads out of
    /// one is refused (spec/system.md §7.2).
    pub fn may_read(&self, root: &Path, path: &Path) -> bool {
        in_any(self.read.iter().chain(&self.write), root, path)
    }

    /// Whether `path` (whole, its links followed) is in a folder the
    /// program may write, make and delete in (`write`, spec/system.md
    /// §7.2): nothing may be written without one, not even in the project.
    pub fn may_write(&self, root: &Path, path: &Path) -> bool {
        in_any(self.write.iter(), root, path)
    }

    /// The folders the program may write in, each made whole as
    /// [`Permissions::reads`] makes them.
    pub fn writes(&self, root: &Path) -> Vec<String> {
        let home = home();
        self.write
            .iter()
            .map(|f| {
                if f == "*" {
                    return "*".to_string();
                }
                slashed(&whole(f, root, home.as_deref()))
            })
            .collect()
    }

    /// Adds what `--allow read=data,write=out` grants (spec/system.md §18
    /// Q6), or says what is wrong with it.
    pub fn allow(&mut self, given: &str) -> Result<(), String> {
        for part in given.split(',').filter(|p| !p.is_empty()) {
            let (kind, what) = part.split_once('=').unwrap_or((part, ""));
            let list = match kind {
                "read" => &mut self.read,
                "write" => &mut self.write,
                "environment" => &mut self.environment,
                "run" => &mut self.run,
                "network" => &mut self.network,
                "tasks" => {
                    self.tasks = true;
                    continue;
                }
                _ => {
                    return Err(format!(
                        "--allow: `{kind}` is not a permission; the kinds are read, write, environment, run, network and tasks (unsafe only in prom.toml)"
                    ));
                }
            };
            if what.is_empty() {
                return Err(format!(
                    "--allow: write what `{kind}` grants, like `--allow {kind}=data`"
                ));
            }
            if kind == "environment" && !is_variable_pattern(what) {
                return Err(format!(
                    "--allow: `{what}` is not a variable's name; `*` may come only at its end, like `--allow environment=INVOICE_*`"
                ));
            }
            if kind == "network" && !is_network_line(what) {
                return Err(format!(
                    "--allow: `{what}` must be `listen <address>` or `connect <address>`, like `--allow \"network=connect api.example.com:443\"`"
                ));
            }
            list.push(what.to_string());
        }
        Ok(())
    }
}

/// Whether `line` grants listening or connecting: `listen <address>` or
/// `connect <address>`.
fn is_network_line(line: &str) -> bool {
    matches!(line.split_once(' '), Some(("listen" | "connect", a)) if !a.trim().is_empty())
}

/// Whether `path` is in one of the granted `folders`, each as written
/// (relative to `root`, `~` the home folder) or with its links followed.
fn in_any<'a>(folders: impl Iterator<Item = &'a String>, root: &Path, path: &Path) -> bool {
    let home = home();
    folders.into_iter().any(|f| {
        if f == "*" {
            return true;
        }
        let folder = plain(&whole(f, root, home.as_deref()));
        if within(path, &folder) {
            return true;
        }
        folder.canonicalize().is_ok_and(|real| within(path, &real))
    })
}

/// The home folder, when it is known.
pub fn home() -> Option<PathBuf> {
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Windows keeps it in USERPROFILE; HOME, where set, comes first.
        let names: &[&str] = if cfg!(windows) {
            &["HOME", "USERPROFILE"]
        } else {
            &["HOME"]
        };
        names
            .iter()
            .filter_map(std::env::var_os)
            .find(|h| !h.is_empty())
            .map(PathBuf::from)
    }
}

/// `f` as a whole path: `~` the home folder, relative to `root`.
pub fn whole(f: &str, root: &Path, home: Option<&Path>) -> PathBuf {
    if f == "~" || f.starts_with("~/") {
        let rest = f.get(2..).unwrap_or("");
        return match home {
            Some(h) => h.join(rest),
            // No home folder: nothing granted under it.
            None => PathBuf::from("/nonexistent-home").join(rest),
        };
    }
    let p = Path::new(f);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}

/// A whole path as prom compares paths on every system (spec/system.md,
/// *As built (S4)*): `/`, then its parts joined by `/`, without `.` and
/// `..`. On Windows the drive or share is its first part (`C:\Users\x` is
/// `/c:/users/x`, a share its server and name: `\\srv\share\a` is
/// `/srv/share/a`), whatever `\\?\` [`Path::canonicalize`] put before it,
/// and the whole is in lower case, as Windows names that differ only by
/// case the same file. The checker written in prom gets the project's
/// folder, the home folder and the grants written so
/// (`checker.permissions`), and makes each path it finds the same way.
pub fn slashed(p: &Path) -> String {
    let mut parts: Vec<String> = vec![];
    for c in p.components() {
        match c {
            Component::Prefix(pre) => match pre.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    parts.push(format!("{}:", char::from(d)));
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    parts.push(server.to_string_lossy().into_owned());
                    parts.push(share.to_string_lossy().into_owned());
                }
                Prefix::Verbatim(s) | Prefix::DeviceNS(s) => {
                    parts.push(s.to_string_lossy().into_owned());
                }
            },
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
        }
    }
    let out = format!("/{}", parts.join("/"));
    if cfg!(windows) {
        out.to_lowercase()
    } else {
        out
    }
}

/// On Windows, the drive a path written from `/` is on, as [`slashed`]
/// writes it (`/c:`): that of the project's folder `root`. Empty
/// elsewhere, and where `root` has none.
pub fn drive(root: &Path) -> String {
    match root.components().next() {
        Some(Component::Prefix(pre)) => slashed(Path::new(pre.as_os_str())),
        _ => String::new(),
    }
}

/// Whether `path` is `folder` or in it, both made [`slashed`].
pub fn within(path: &Path, folder: &Path) -> bool {
    let (p, f) = (slashed(path), slashed(folder));
    let f = f.trim_end_matches('/');
    p == f || p.starts_with(&format!("{f}/"))
}

/// `p` without `.` and `..`, each `..` taking the folder before it away.
pub fn plain(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// Reads `[permissions]` of a `prom.toml` (`v`), or says what is wrong
/// with it (E0209).
pub fn parse(v: &toml::Value) -> Result<Permissions, String> {
    let Some(t) = v.as_table() else {
        return Err("`permissions` in prom.toml must be a table like [permissions]".into());
    };
    let mut out = Permissions::default();
    for (key, value) in t {
        let list = |what: &str| -> Result<Vec<String>, String> {
            let bad = || {
                format!("[permissions] {key} must be a list of texts, like `{key} = [\"{what}\"]`")
            };
            let items = value.as_array().ok_or_else(bad)?;
            items
                .iter()
                .map(|i| i.as_str().map(String::from).ok_or_else(bad))
                .collect()
        };
        match key.as_str() {
            "read" | "write" => {
                let folders = list("data")?;
                if let Some(f) = folders.iter().find(|f| f.is_empty()) {
                    return Err(format!(
                        "[permissions] {key}: `{f}` is not a folder; write a folder like \"data\", \"~/notes\" or \"/srv/data\", or \"*\" for every folder"
                    ));
                }
                if key == "read" {
                    out.read = folders;
                } else {
                    out.write = folders;
                }
            }
            "environment" => {
                let names = list("HOME")?;
                if let Some(n) = names.iter().find(|n| !is_variable_pattern(n)) {
                    return Err(format!(
                        "[permissions] environment: `{n}` is not a variable's name; `*` may come only at its end, like \"INVOICE_*\""
                    ));
                }
                out.environment = names;
            }
            "run" => {
                let programs = list("git")?;
                if programs.iter().any(String::is_empty) {
                    return Err(
                        "[permissions] run: a program is written by its name or its path, like \"git\""
                            .into(),
                    );
                }
                out.run = programs;
            }
            "network" => {
                let lines = list("connect api.example.com:443")?;
                if let Some(l) = lines.iter().find(|l| !is_network_line(l)) {
                    return Err(format!(
                        "[permissions] network: `{l}` must be `listen <address>` or `connect <address>`, like \"connect api.example.com:443\""
                    ));
                }
                out.network = lines;
            }
            "tasks" => {
                out.tasks = value.as_bool().ok_or_else(|| {
                    "[permissions] tasks must be yes or no: `tasks = true`".to_string()
                })?;
            }
            "unsafe" => {
                let modules = list("/kernel")?;
                if let Some(m) = modules.iter().find(|m| !m.starts_with('/')) {
                    return Err(format!(
                        "[permissions] unsafe: `{m}` is not a module; write its path from the project root, like \"/kernel\""
                    ));
                }
                out.unsafe_modules = modules;
            }
            _ => {
                return Err(format!(
                    "[permissions] has no `{key}`: it takes {}",
                    words(&KINDS)
                ));
            }
        }
    }
    Ok(out)
}

/// Whether `n` is a variable's name, or the start of one followed by `*`
/// (`[permissions] environment`).
fn is_variable_pattern(n: &str) -> bool {
    !n.is_empty()
        && !n.trim_end_matches('*').contains('*')
        && n.matches('*').count() <= 1
        && !n.contains('=')
}

/// `a, b and c`.
fn words(w: &[&str]) -> String {
    match w {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Permissions, String> {
        let t: toml::Table = text.parse().expect("toml");
        parse(t.get("permissions").expect("permissions"))
    }

    #[test]
    fn reads_every_kind() {
        let p = read(
            "[permissions]\nread = [\"data\", \"~/x\"]\nwrite = [\"out\"]\nenvironment = [\"HOME\", \"INVOICE_*\"]\nrun = [\"git\"]\nnetwork = [\"listen 127.0.0.1\", \"connect a:443\"]\ntasks = true\nunsafe = [\"/kernel\"]\n",
        )
        .expect("valid");
        assert_eq!(p.read, ["data", "~/x"]);
        assert_eq!(p.write, ["out"]);
        assert!(p.tasks);
        assert_eq!(p.unsafe_modules, ["/kernel"]);
        assert!(!p.is_empty());
    }

    #[test]
    fn refuses_what_is_wrong() {
        for (text, want) in [
            ("[permissions]\nreed = []\n", "has no `reed`"),
            (
                "[permissions]\nread = \"data\"\n",
                "must be a list of texts",
            ),
            ("[permissions]\nread = [1]\n", "must be a list of texts"),
            ("[permissions]\nenvironment = [\"A*B\"]\n", "at its end"),
            (
                "[permissions]\nnetwork = [\"open x\"]\n",
                "listen <address>",
            ),
            ("[permissions]\ntasks = 1\n", "yes or no"),
            ("[permissions]\nunsafe = [\"kernel\"]\n", "is not a module"),
            ("permissions = 3\n", "must be a table"),
        ] {
            let t: toml::Table = text.parse().expect("toml");
            let e = parse(t.get("permissions").expect("permissions")).expect_err(text);
            assert!(e.contains(want), "{text}: {e}");
        }
    }

    #[test]
    fn allow_and_folders() {
        let mut p = Permissions::default();
        p.allow("read=data,write=/tmp/out").expect("valid");
        assert!(p.allow("fly=x").is_err());
        assert!(p.allow("read=").is_err());
        let root = Path::new("/p/proj");
        if cfg!(windows) {
            // A path written from `/` is on the project's drive; none here.
            assert_eq!(p.reads(root), ["/p/proj/data", "/tmp/out"]);
            let root = Path::new(r"C:\P\Proj");
            assert_eq!(p.reads(root), ["/c:/p/proj/data", "/c:/tmp/out"]);
            assert_eq!(drive(root), "/c:");
            assert_eq!(slashed(Path::new(r"\\?\C:\P\x")), "/c:/p/x");
            assert_eq!(slashed(Path::new(r"\\srv\share\a")), "/srv/share/a");
            assert_eq!(drive(Path::new(r"\\srv\share\p")), "/srv/share");
            assert!(within(Path::new(r"\\?\C:\P\Proj\a"), root));
        } else {
            assert_eq!(p.reads(root), ["/p/proj/data", "/tmp/out"]);
            assert_eq!(drive(root), "");
        }
        assert_eq!(plain(Path::new("/a/b/../c/./d")), Path::new("/a/c/d"));
        assert_eq!(slashed(Path::new("/a/b/../c/./d/")), "/a/c/d");
        assert!(within(Path::new("/a/b/c"), Path::new("/a/b")));
        assert!(within(Path::new("/a/b"), Path::new("/a/b/")));
        assert!(!within(Path::new("/a/bc"), Path::new("/a/b")));
        assert!(within(Path::new("/a"), Path::new("/")));
    }
}
