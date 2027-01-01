//! A prom project: its root, optional `prom.toml`, and every module in it.
//!
//! Loading reads the *structure* of every `.prom` file so names can be found
//! without imports. Prompt bodies are kept as text and never interpreted here.

use crate::cache::ParseCache;
use crate::decls::ModuleDecls;
use crate::diag::Diagnostic;
use crate::span::{FileId, SourceMap, Span};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const CONFIG_FILE: &str = "prom.toml";
const ALWAYS_SKIPPED: [&str; 3] = ["target", "node_modules", "dist"];

#[derive(Clone, Debug)]
pub struct Model {
    pub provider: String,
    pub model: String,
    /// Environment variable holding the API key; the provider has its own default.
    pub api_key_env: Option<String>,
}

#[derive(Debug)]
pub struct Config {
    pub name: Option<String>,
    pub models: BTreeMap<String, Model>,
    pub exclude: Vec<PathBuf>,
    /// How many times one `repeat while` loop may run before the run stops
    /// (`[run] max_repeat`).
    pub max_repeat: u64,
    /// What the program may do outside its project (`[permissions]`,
    /// spec/system.md §7), or what `prom run --allow` grants a single file.
    pub permissions: crate::permissions::Permissions,
    /// The entry flow of a program (`[program] main`, spec/system.md §9.1):
    /// its module (`/cli/main`) and its name (`main`).
    pub program: Option<(String, String)>,
}

/// The default for `[run] max_repeat`.
pub const MAX_REPEAT: u64 = 1_000_000;

impl Default for Config {
    /// Used when there is no `prom.toml`: a single file just runs.
    fn default() -> Self {
        let m = |model: &str| Model {
            provider: crate::provider::AUTO.into(),
            model: model.into(),
            api_key_env: None,
        };
        let mut models = BTreeMap::new();
        models.insert("default".to_string(), m("claude-opus-5-5"));
        models.insert("fast".to_string(), m("claude-haiku-5-5"));
        Config {
            name: None,
            models,
            exclude: vec![],
            max_repeat: MAX_REPEAT,
            permissions: Default::default(),
            program: None,
        }
    }
}

pub struct Module {
    pub file: FileId,
    pub path: PathBuf,
    /// `/support/billing`
    pub rel: String,
    /// `billing` (with `-` written as `_`, so it can be used as a name)
    pub short: String,
    /// Its declarations ([`Module::decls`]), shared with the parse cache
    /// (`crate::cache`), which may give the same ones to the next load of
    /// an unchanged file.
    pub declared: Declared,
}

impl Module {
    /// The module's declarations as run time reads them
    /// ([`crate::decls`]): read from the prom parser's tree, or made the
    /// first time they are read.
    #[inline]
    pub fn decls(&self) -> &ModuleDecls {
        self.declared.get()
    }
}

/// The declarations of a module ([`Module::decls`]): read from the tree
/// the prom parser gives (`crate::decls_read`) when the project is, or
/// decoded the first time something reads them: those of the selfhost
/// programs linked into prom, of an executable made by `prom build`
/// (spec/typed.md §6.79), or kept in a cache. A module has no syntax tree
/// (§6.97).
pub struct Declared {
    decls: std::sync::OnceLock<Arc<ModuleDecls>>,
    make: Option<Box<dyn Fn() -> ModuleDecls + Send + Sync>>,
}

impl Declared {
    /// The declarations `make` gives, made the first time they are read.
    pub fn lazy(make: impl Fn() -> ModuleDecls + Send + Sync + 'static) -> Declared {
        Declared {
            decls: std::sync::OnceLock::new(),
            make: Some(Box::new(make)),
        }
    }

    /// The declarations, made now if they were not.
    #[inline]
    pub fn get(&self) -> &ModuleDecls {
        self.decls.get_or_init(|| {
            Arc::new(match &self.make {
                Some(make) => make(),
                None => ModuleDecls::default(),
            })
        })
    }
}

impl From<Arc<ModuleDecls>> for Declared {
    fn from(decls: Arc<ModuleDecls>) -> Declared {
        Declared {
            decls: std::sync::OnceLock::from(decls),
            make: None,
        }
    }
}

impl From<ModuleDecls> for Declared {
    fn from(decls: ModuleDecls) -> Declared {
        Arc::new(decls).into()
    }
}

pub struct KnowledgeFile {
    /// File stem with `-` written as `_`: `refund_policy`.
    pub key: String,
    /// Path relative to the root, with `/` separators.
    pub rel: String,
}

pub struct Project {
    pub root: PathBuf,
    pub config: Config,
    pub has_config: bool,
    pub sources: SourceMap,
    pub modules: Vec<Module>,
    pub knowledge: Vec<KnowledgeFile>,
    /// The module for the file the user pointed at, if it was a file.
    pub entry: Option<usize>,
    /// Built by [`from_memory`]: every file is in `sources`, none on disk.
    pub in_memory: bool,
    /// The folder on disk the operations of the system layer start from
    /// (spec/system.md §8.1, `project folder`): the root of a project read
    /// from disk; the folder an executable made by `prom build` was started
    /// in; none in the browser playground, which has no disk.
    pub folder: Option<PathBuf>,
    /// Checked for the browser playground (spec/system.md §16.3): what it
    /// cannot do is an error of the check (E0421).
    pub browser: bool,
    /// Which modules a run lowers, by number, when not all of them: a file
    /// given alone without `prom.toml` whose check reported no error, in a
    /// folder where files it does not use have errors. Only the modules the
    /// check reported on are lowered then (spec/typed.md §6.64).
    pub lowers: Option<Vec<bool>>,
    /// Small flows run in place where they are run (spec/typed.md §4.8):
    /// always, but in the selfhost programs linked into the browser
    /// playground, which are smaller without and no slower there (§6.96).
    pub(crate) in_place: bool,
    /// The shapes of its record types, built by the runtime the first time
    /// a flow needs one, and shared by every run of the project.
    pub(crate) shapes: crate::runtime::Shapes,
}

impl Project {
    /// Whether a run lowers the flows of module `m` ([`Project::lowers`]).
    pub fn lowers(&self, m: usize) -> bool {
        self.lowers
            .as_ref()
            .is_none_or(|l| l.get(m).copied().unwrap_or(false))
    }

    /// Limits the modules a run lowers to those `doc`, the check's report
    /// (spec/diagnostics.md §2), reported on, when it has no error but the
    /// modules it did not report on have some (`errors_elsewhere`): their
    /// flows are never run, and may not be sound (spec/typed.md §6.64).
    pub fn lower_reported(&mut self, doc: &serde_json::Value) {
        let quiet = |k: &str| doc[k].as_u64().unwrap_or(0) == 0;
        if !quiet("errors") || quiet("errors_elsewhere") {
            return;
        }
        let reported: std::collections::HashSet<&str> = doc["modules"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["name"].as_str())
            .collect();
        self.lowers = Some(
            self.modules
                .iter()
                .map(|m| reported.contains(m.rel.as_str()))
                .collect(),
        );
    }
}

/// Normalize a file or folder name so it can be compared with a prom name.
pub fn name_key(s: &str) -> String {
    s.replace('-', "_")
}

pub fn load(target: &Path) -> (Project, Vec<Diagnostic>) {
    load_with(target, &|_| None)
}

/// Like [`load`], with the problems found loading the project (a file that
/// cannot be read, a file name that is not a module path, `prom.toml`) apart
/// from the syntax errors of the lexer and the parser, in that order.
pub fn load_apart(target: &Path) -> (Project, Vec<Diagnostic>, Vec<Diagnostic>) {
    load_parts(target, &|_| None, &ParseCache::off(), None, None)
}

/// [`load_apart`], with the declarations of files taken from `cache` when it has
/// them (see `crate::cache`). The project is the same either way.
pub fn load_apart_cached(
    target: &Path,
    cache: &ParseCache,
) -> (Project, Vec<Diagnostic>, Vec<Diagnostic>) {
    load_parts(target, &|_| None, cache, None, None)
}

/// What is told, as a project is read ([`load_apart_listing`]): the
/// target made canonical and the project's root, once they are found and
/// before any file is read, then the text of each module as it is read.
pub(crate) trait Tell {
    fn root(&self, target: &Path, root: &Path);
    fn text(&self, root: &Path, text: &str);
}

/// What [`load_apart_listing`] tells ([`Tell`]).
pub(crate) type Told<'a> = &'a dyn Tell;

/// [`load_apart_cached`], and every file under the project's root, as
/// [`files_under`] lists them, found in the same walk of its folders
/// (spec/typed.md §6.52): what `prom check --selfhost` gives the prom
/// checker for `knowledge` lines. `read` is told the target and the root
/// once they are found, before any file is read (§6.54), then the text of
/// each module as soon as it is read, in the order of the modules
/// (§6.53).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn load_apart_listing(
    target: &Path,
    cache: &ParseCache,
    read: Option<Told>,
) -> (Project, Vec<Diagnostic>, Vec<PathBuf>) {
    let mut all = vec![];
    let (p, diags, _) = load_parts(target, &|_| None, cache, Some(&mut all), read);
    (p, diags, all)
}

/// Every file under `dir` (none hidden, `.prom-cache` or `.git`), in the
/// order the file system lists them, depth first, appended to `out`; a
/// link is followed.
pub(crate) fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        listed(&entry, out);
    }
}

/// [`files_under`] for one entry of a folder that is not hidden.
fn listed(entry: &std::fs::DirEntry, out: &mut Vec<PathBuf>) {
    let path = entry.path();
    // The type the listing of the folder gives, without asking the file
    // system again; a link is followed, as `Path::is_dir` does.
    let is_dir = match entry.file_type() {
        Ok(t) if !t.is_symlink() => t.is_dir(),
        _ => path.is_dir(),
    };
    if is_dir {
        files_under(&path, out);
    } else {
        out.push(path);
    }
}

/// Like [`load`], but `overlay` gives the text of a file instead of the disk
/// when it returns `Some` (an editor's unsaved buffer, for `prom lsp`). A file
/// given by `overlay` counts as existing even if it is not on disk yet.
pub fn load_with(
    target: &Path,
    overlay: &dyn Fn(&Path) -> Option<String>,
) -> (Project, Vec<Diagnostic>) {
    load_cached(target, overlay, &ParseCache::off())
}

/// [`load_with`], with the declarations of files taken from `cache` when it has
/// them (see `crate::cache`). The project is the same either way.
pub fn load_cached(
    target: &Path,
    overlay: &dyn Fn(&Path) -> Option<String>,
    cache: &ParseCache,
) -> (Project, Vec<Diagnostic>) {
    let (project, mut diags, mut syntax) = load_parts(target, overlay, cache, None, None);
    diags.append(&mut syntax);
    (project, diags)
}

/// `std::fs::canonicalize`, without the `\\?\` prefix Windows puts on
/// such paths when the path means the same without it, so paths of a project
/// compare equal to (and start with) the current folder and print as users
/// write them.
pub fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    let p = std::fs::canonicalize(path)?;
    if cfg!(windows) {
        let s = p.to_string_lossy();
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{unc}")));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\")
            && rest.as_bytes().get(1) == Some(&b':')
            && rest.len() < 260
        {
            return Ok(PathBuf::from(rest));
        }
    }
    Ok(p)
}

/// With `all`, every file under the project's root is listed there too
/// ([`files_under`]), in the walk that finds its modules; `told` is told
/// the target and the root once found, then the text of each module once
/// it is read, in order.
/// Whether `target` (a file or folder) is in a project with `prom.toml`,
/// found as loading finds it.
pub fn has_config(target: &Path) -> bool {
    let target = canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let start = match target.is_dir() {
        true => target.as_path(),
        false => target.parent().unwrap_or(Path::new(".")),
    };
    start.ancestors().any(|d| d.join(CONFIG_FILE).is_file())
}

fn load_parts(
    target: &Path,
    overlay: &dyn Fn(&Path) -> Option<String>,
    cache: &ParseCache,
    all: Option<&mut Vec<PathBuf>>,
    told: Option<Told>,
) -> (Project, Vec<Diagnostic>, Vec<Diagnostic>) {
    let read = |p: &Path| overlay(p).or_else(|| std::fs::read_to_string(p).ok());
    let mut diags = vec![];
    let mut syntax = vec![];
    let target = canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let start_dir = if target.is_dir() {
        target.clone()
    } else {
        target.parent().unwrap_or(Path::new(".")).to_path_buf()
    };

    let mut sources = SourceMap::default();
    let config_dir = start_dir
        .ancestors()
        .find(|d| d.join(CONFIG_FILE).is_file() || overlay(&d.join(CONFIG_FILE)).is_some())
        .map(Path::to_path_buf);
    let (root, config, has_config) = match config_dir {
        Some(dir) => {
            let path = dir.join(CONFIG_FILE);
            let text = read(&path).unwrap_or_default();
            let fid = sources.add(path, text);
            let cfg = parse_config(fid, sources.get(fid).text(), &mut diags);
            (dir, cfg, true)
        }
        // A single file: the defaults, and what `prom run --allow` granted.
        None => {
            let cfg = Config {
                permissions: crate::permissions::allowed(),
                ..Config::default()
            };
            (start_dir.clone(), cfg, false)
        }
    };
    if let Some(told) = told {
        told.root(&target, &root);
    }

    let mut files = vec![];
    let mut knowledge = vec![];
    // Without prom.toml the project is just the file's folder (not its
    // subfolders): its siblings and documents, like a .php file on a host.
    let recursive = has_config || target.is_dir();
    let mut found = Found {
        files: &mut files,
        knowledge: &mut knowledge,
        all,
    };
    scan(&root, &root, &config.exclude, recursive, &mut found);
    if (target.is_file() || overlay(&target).is_some()) && !files.contains(&target) {
        files.push(target.clone());
    }
    files.sort();
    // The documents in the order of their paths, as the modules are, not in
    // the order the file system lists them: what is said of two documents
    // of one name (E0206) is the same on every machine (spec/typed.md
    // §6.60).
    knowledge.sort_by(|a, b| Path::new(&a.rel).cmp(Path::new(&b.rel)));

    // Every file read first, then their declarations found or made together
    // (from one entry of the cache when none changed).
    let mut read_files = vec![];
    for path in files {
        let Some(text) = read(&path) else {
            diags.push(Diagnostic::error(
                "E0200",
                Span::new(FileId(u32::MAX), 0, 0),
                format!("cannot read {}", path.display()),
            ));
            continue;
        };
        let rel_path = path.strip_prefix(&root).unwrap_or(&path).to_path_buf();
        if let Some(told) = told {
            told.text(&root, &text);
        }
        let file = sources.add(path.clone(), text);
        check_file_name(file, &rel_path, &mut diags);
        read_files.push((path, rel_path, file));
    }
    let texts: Vec<(FileId, &str)> = read_files
        .iter()
        .map(|&(_, _, f)| (f, sources.get(f).text()))
        .collect();
    let parsed = cache.parse_all(&root, &texts);

    let mut modules = vec![];
    let mut entry = None;
    for ((path, rel_path, file), (decls, mut sd)) in read_files.into_iter().zip(parsed) {
        syntax.append(&mut sd);

        let stemmed = rel_path.with_extension("");
        let rel: String = stemmed
            .components()
            .map(|c| format!("/{}", c.as_os_str().to_string_lossy()))
            .collect();
        let short = name_key(
            &stemmed
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_default(),
        );
        if path == target {
            entry = Some(modules.len());
        }
        modules.push(Module {
            file,
            path,
            rel,
            short,
            declared: decls.into(),
        });
    }

    (
        Project {
            folder: Some(root.clone()),
            root,
            config,
            has_config,
            sources,
            modules,
            knowledge,
            entry,
            in_memory: false,
            browser: false,
            lowers: None,
            in_place: true,
            shapes: Default::default(),
        },
        diags,
        syntax,
    )
}

/// What [`scan`] finds: the modules' files, the documents, and, when
/// asked for, every file ([`files_under`]).
struct Found<'a> {
    files: &'a mut Vec<PathBuf>,
    knowledge: &'a mut Vec<KnowledgeFile>,
    all: Option<&'a mut Vec<PathBuf>>,
}

fn scan(root: &Path, dir: &Path, exclude: &[PathBuf], recursive: bool, found: &mut Found) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        let ft = entry.file_type();
        // Every file is listed in the order `files_under` lists them: here,
        // or, under a folder the walk leaves, by `files_under`.
        let walked = match &ft {
            Ok(t) if t.is_dir() => recursive && !ALWAYS_SKIPPED.contains(&name.as_str()),
            Ok(t) => !t.is_symlink(),
            Err(_) => false,
        };
        let excluded = exclude.iter().any(|e| rel.starts_with(e));
        if let Some(all) = found.all.as_deref_mut() {
            match (&ft, walked && !excluded) {
                (Ok(t), true) if !t.is_dir() => all.push(path.clone()),
                (_, true) => {}
                (_, false) => listed(&entry, all),
            }
        }
        if excluded {
            continue;
        }
        let Ok(ft) = ft else { continue };
        if ft.is_dir() {
            if walked {
                scan(root, &path, exclude, recursive, found);
            }
        } else if ft.is_file() {
            match path.extension().and_then(|e| e.to_str()) {
                Some("prom") => found.files.push(path),
                Some("md" | "txt") => {
                    let stem = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let rel_s = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().to_string())
                        .collect::<Vec<_>>()
                        .join("/");
                    found.knowledge.push(KnowledgeFile {
                        key: name_key(&stem),
                        rel: rel_s,
                    });
                }
                _ => {}
            }
        }
    }
}

/// File and folder names of modules must be lowercase ASCII (spec §2.2).
fn check_file_name(file: FileId, rel: &Path, diags: &mut Vec<Diagnostic>) {
    let stemmed = rel.with_extension("");
    for comp in stemmed.components() {
        let part = comp.as_os_str().to_string_lossy();
        let ok = !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if !ok {
            diags.push(
                Diagnostic::error("E0205", Span::new(file, 0, 0), format!("`{}` is not a valid module path", rel.display()))
                    .with_note(format!(
                        "file and folder names may only use lowercase a-z, 0-9, `_` and `-`; rename `{part}` (names with accents break across git, operating systems and URLs)"
                    )),
            );
            return;
        }
    }
}

fn parse_config(file: FileId, text: &str, diags: &mut Vec<Diagnostic>) -> Config {
    let mut cfg = Config::default();
    let whole = Span::new(file, 0, 0);
    let table: toml::Table = match text.parse() {
        Ok(t) => t,
        Err(e) => {
            let span = e
                .span()
                .map(|r| Span::new(file, r.start, r.end.max(r.start + 1)))
                .unwrap_or(whole);
            diags.push(Diagnostic::error(
                "E0209",
                span,
                format!("prom.toml is not valid TOML: {}", e.message()),
            ));
            return cfg;
        }
    };
    let err = |diags: &mut Vec<Diagnostic>, msg: String| {
        diags.push(Diagnostic::error("E0209", whole, msg))
    };

    if let Some(p) = table.get("project").and_then(|v| v.as_table()) {
        cfg.name = p.get("name").and_then(|v| v.as_str()).map(String::from);
    }
    if let Some(models) = table.get("models") {
        let Some(models) = models.as_table() else {
            err(
                diags,
                "`models` in prom.toml must be a table like [models.default]".into(),
            );
            return cfg;
        };
        for (name, v) in models {
            let Some(m) = v.as_table() else {
                err(diags, format!("[models.{name}] must be a table"));
                continue;
            };
            let provider = m
                .get("provider")
                .and_then(|v| v.as_str())
                .unwrap_or(crate::provider::AUTO)
                .to_string();
            if provider.is_empty()
                || !provider
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                err(
                    diags,
                    format!(
                        "[models.{name}]: a provider name is lowercase letters, digits and `-`, like \"anthropic\""
                    ),
                );
            }
            let Some(model) = m.get("model").and_then(|v| v.as_str()) else {
                err(diags, format!("[models.{name}] needs `model = \"...\"`"));
                continue;
            };
            let api_key_env = match m.get("api_key") {
                None => None,
                Some(v) => match v
                    .as_table()
                    .and_then(|t| t.get("env"))
                    .and_then(|e| e.as_str())
                {
                    Some(env) => Some(env.to_string()),
                    None => {
                        err(
                            diags,
                            format!(
                                "[models.{name}]: write the key as `api_key = {{ env = \"VARIABLE\" }}` so it is never stored in the file"
                            ),
                        );
                        None
                    }
                },
            };
            cfg.models.insert(
                name.clone(),
                Model {
                    provider,
                    model: model.to_string(),
                    api_key_env,
                },
            );
        }
    }
    if let Some(run) = table.get("run") {
        match run.as_table().map(|t| t.get("max_repeat")) {
            None => err(
                diags,
                "`run` in prom.toml must be a table like [run]".into(),
            ),
            Some(None) => {}
            Some(Some(v)) => match v.as_integer() {
                Some(n) if n > 0 => cfg.max_repeat = n as u64,
                _ => err(
                    diags,
                    "[run] max_repeat must be a whole number above 0, like `max_repeat = 5000000`"
                        .into(),
                ),
            },
        }
    }
    if let Some(p) = table.get("permissions") {
        match crate::permissions::parse(p) {
            Ok(p) => cfg.permissions = p,
            Err(e) => err(diags, e),
        }
    }
    if let Some(p) = table.get("program") {
        match parse_program(p) {
            Ok(entry) => cfg.program = Some(entry),
            Err(e) => err(diags, e),
        }
    }
    if let Some(scan) = table.get("scan").and_then(|v| v.as_table())
        && let Some(ex) = scan.get("exclude").and_then(|v| v.as_array())
    {
        cfg.exclude = ex
            .iter()
            .filter_map(|v| v.as_str())
            .map(PathBuf::from)
            .collect();
    }
    cfg
}

/// `[program]` of a `prom.toml` (spec/system.md §9.1): `main = "/cli/main.main"`,
/// the module of the entry flow and its name; or what is wrong (E0209).
fn parse_program(v: &toml::Value) -> Result<(String, String), String> {
    let example = "like `main = \"/cli/main.main\"` (the module, then `.` and the flow)";
    let Some(t) = v.as_table() else {
        return Err(format!(
            "`program` in prom.toml must be a table like [program], with {example}"
        ));
    };
    if let Some(k) = t.keys().find(|k| *k != "main") {
        return Err(format!(
            "[program] has no `{k}`: it takes `main`, {example}"
        ));
    }
    let Some(main) = t.get("main") else {
        return Err(format!("[program] needs the entry flow, {example}"));
    };
    let Some(main) = main.as_str() else {
        return Err(format!("[program] main must be a text, {example}"));
    };
    let entry = main.rsplit_once('.').filter(|(m, f)| {
        m.len() > 1
            && m.starts_with('/')
            && !m.ends_with('/')
            && !f.is_empty()
            && !f.contains('/')
            && !m.contains("//")
    });
    match entry {
        Some((m, f)) => Ok((m.to_string(), f.to_string())),
        None => Err(format!(
            "[program] main: `{main}` is not a flow of a module, {example}"
        )),
    }
}

impl Project {
    /// Whether the project has a file at `rel` (relative to its root).
    pub fn has_file(&self, rel: &str) -> bool {
        let path = self.root.join(rel);
        if self.in_memory {
            self.sources.find(&path).is_some()
        } else {
            path.is_file()
        }
    }
}

/// A project held in memory instead of a folder, for hosts without a file
/// system (the browser playground). `files` are `(path, text)` pairs with
/// `/`-separated paths relative to the project root: `.prom` modules, an
/// optional `prom.toml`, and `.md` or `.txt` documents. The first `.prom`
/// file is the entry. Nothing is read from disk, then or later.
pub fn from_memory(files: &[(&str, &str)]) -> (Project, Vec<Diagnostic>) {
    from_memory_cached(files, &ParseCache::off(), Path::new(""))
}

/// [`from_memory`], with the declarations of files taken from `cache` when it has
/// them, as if the project's folder were `cache_root` (used only to find a
/// cache on disk). The project is the same either way.
pub fn from_memory_cached(
    files: &[(&str, &str)],
    cache: &ParseCache,
    cache_root: &Path,
) -> (Project, Vec<Diagnostic>) {
    from_memory_parts(files, cache, cache_root, None, None, owned, None)
}

/// A text of a project in memory, copied into it.
fn owned(text: &str) -> Cow<'static, str> {
    Cow::Owned(text.to_string())
}

/// The `prom.toml` of a project in memory as [`from_memory_decls`] reads
/// it, file id 0, and the problems found in it: read ahead
/// ([`config_of`]).
pub type ConfigRead = (Config, Vec<Diagnostic>);

/// The `prom.toml` `text` of a project in memory, read as
/// [`from_memory_decls`] reads it (the first file of the project).
pub fn config_of(text: &str) -> ConfigRead {
    let mut diags = vec![];
    let config = parse_config(FileId(0), text, &mut diags);
    (config, diags)
}

/// The declarations and syntax errors of a `.prom` file of a project in
/// memory, by its path, given the id the file gets ([`from_memory_decls`]).
pub type Decls<'t> = &'t (dyn Fn(&str, FileId) -> Option<(Declared, Vec<Diagnostic>)> + Sync);

/// [`from_memory`], with the declarations of each `.prom` file `decls`
/// gives instead of reading it (a file it gives none for is read), on this
/// thread (the selfhost programs' declarations, `crate::selfhost`).
///
/// The files' texts are the project's as they are, not copied (the
/// selfhost programs' are in the binary), and its `prom.toml` is `config`
/// when it was read ahead ([`config_of`]).
pub fn from_memory_decls(
    files: &'static [(&'static str, &'static str)],
    decls: Decls,
    config: Option<ConfigRead>,
) -> (Project, Vec<Diagnostic>) {
    from_memory_parts(
        files,
        &ParseCache::off(),
        Path::new(""),
        None,
        Some(decls),
        Cow::Borrowed,
        config,
    )
}

/// [`from_memory`], with `entry` (one of the `.prom` files) as the entry
/// instead of the first: the project of an executable made by
/// `prom build`, whose files were copied into it.
pub fn from_memory_with_entry(files: &[(&str, &str)], entry: &str) -> (Project, Vec<Diagnostic>) {
    from_memory_parts(
        files,
        &ParseCache::off(),
        Path::new(""),
        Some(entry),
        None,
        owned,
        None,
    )
}

/// [`from_memory_with_entry`], with the declarations of each `.prom` file
/// `decls` gives instead of reading it (a file it gives none for is read):
/// the project of an executable made by `prom build`, which carries them
/// (spec/typed.md §6.79).
pub fn from_memory_with_entry_decls(
    files: &[(&str, &str)],
    entry: &str,
    decls: Decls,
) -> (Project, Vec<Diagnostic>) {
    from_memory_parts(
        files,
        &ParseCache::off(),
        Path::new(""),
        Some(entry),
        Some(decls),
        owned,
        None,
    )
}

/// The declarations and syntax errors of each of `files` (its id and its
/// text), in order, from `cache`; and what `meanwhile` gives, run on this
/// thread while the files are read. When they are several and long (more
/// than 64 KB in all), where there are threads, they are read on up to 8
/// threads, the longest first.
fn parse_all<R>(
    cache: &ParseCache,
    root: &Path,
    files: &[(FileId, &str)],
    meanwhile: impl FnOnce() -> R,
) -> (Vec<crate::cache::Parsed>, R) {
    let long = files.iter().map(|(_, t)| t.len()).sum::<usize>() > 64 << 10;
    if cfg!(target_arch = "wasm32") || files.len() < 2 || !long {
        let r = meanwhile();
        let parsed = files
            .iter()
            .map(|&(f, t)| cache.parse(root, f, t))
            .collect();
        return (parsed, r);
    }
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let done: Vec<OnceLock<crate::cache::Parsed>> = files.iter().map(|_| OnceLock::new()).collect();
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(files[i].1.len()));
    let next = AtomicUsize::new(0);
    let run = || {
        while let Some(&i) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
            let (f, text) = files[i];
            let _ = done[i].set(cache.parse(root, f, text));
        }
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(files.len());
    let r = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                std::thread::Builder::new()
                    .name("prom-parse".into())
                    // Reading recurses as deep as the tree.
                    .stack_size(64 << 20)
                    .spawn_scoped(scope, run)
            })
            .collect();
        let r = meanwhile();
        // A thread that could not be started: its work is done by the
        // others, or below.
        for w in workers.into_iter().flatten() {
            if let Err(e) = w.join() {
                std::panic::resume_unwind(e);
            }
        }
        r
    });
    // What no thread did (none could be started) is done here.
    run();
    let parsed = done
        .into_iter()
        .map(|d| d.into_inner().expect("every file is read"))
        .collect();
    (parsed, r)
}

/// A project in memory: see [`from_memory`]. Each text is kept as
/// `keep` makes it; `config` is the `prom.toml` read ahead, if it was.
fn from_memory_parts<'f>(
    files: &[(&'f str, &'f str)],
    cache: &ParseCache,
    cache_root: &Path,
    entry_file: Option<&str>,
    given: Option<Decls>,
    keep: fn(&'f str) -> Cow<'static, str>,
    config: Option<ConfigRead>,
) -> (Project, Vec<Diagnostic>) {
    let mut diags = vec![];
    let mut sources = SourceMap::default();
    let root = PathBuf::new();
    let (config, has_config) = match files.iter().find(|(p, _)| *p == CONFIG_FILE) {
        Some((path, text)) => {
            let fid = sources.add(PathBuf::from(path), keep(text));
            let config = match config {
                Some((config, mut found)) if fid == FileId(0) => {
                    diags.append(&mut found);
                    config
                }
                _ => parse_config(fid, sources.get(fid).text(), &mut diags),
            };
            (config, true)
        }
        None => (Config::default(), false),
    };
    let mut sorted: Vec<&(&str, &str)> = files.iter().collect();
    sorted.sort_by_key(|(p, _)| *p);
    let first = entry_file.or_else(|| {
        files
            .iter()
            .find(|(p, _)| p.ends_with(".prom"))
            .map(|(p, _)| *p)
    });

    // Each file gets its id in order; the `.prom` files are read (on
    // threads when they are many and long) while the files are added,
    // with those ids.
    let mut next = sources.files().count() as u32;
    type Listed<'f> = (&'f str, PathBuf, Option<(FileId, &'f str)>);
    let files: Vec<Listed> = sorted
        .into_iter()
        .map(|(path, text)| {
            let rel_path = PathBuf::from(path);
            let file = match rel_path.extension().and_then(|e| e.to_str()) {
                Some("prom" | "md" | "txt") => {
                    next += 1;
                    Some((FileId(next - 1), *text))
                }
                _ => None,
            };
            (*path, rel_path, file)
        })
        .collect();
    let prom: Vec<(FileId, &str)> = files
        .iter()
        .filter(|(_, p, _)| p.extension().is_some_and(|e| e == "prom"))
        .filter_map(|(.., f)| *f)
        .collect();
    let mut add = || {
        for (_, rel_path, file) in &files {
            if let Some((id, text)) = file {
                let added = sources.add(rel_path.clone(), keep(text));
                debug_assert_eq!(added, *id, "files are added in order");
            }
        }
    };
    let parsed = match given {
        Some(given) => {
            add();
            files
                .iter()
                .filter(|(_, p, _)| p.extension().is_some_and(|e| e == "prom"))
                .filter_map(|(path, _, f)| Some((*path, (*f)?)))
                .map(|(path, (id, text))| {
                    given(path, id).unwrap_or_else(|| {
                        let (decls, diags) = cache.parse(cache_root, id, text);
                        (decls.into(), diags)
                    })
                })
                .collect::<Vec<(Declared, Vec<Diagnostic>)>>()
        }
        None => parse_all(cache, cache_root, &prom, add)
            .0
            .into_iter()
            .map(|(decls, diags)| (decls.into(), diags))
            .collect(),
    };
    let mut parsed = parsed.into_iter();
    let (mut modules, mut knowledge, mut entry) = (vec![], vec![], None);
    for (path, rel_path, file) in files {
        let Some((file, _)) = file else { continue };
        match rel_path.extension().and_then(|e| e.to_str()) {
            Some("prom") => {
                check_file_name(file, &rel_path, &mut diags);
                let (declared, mut sd) = parsed.next().expect("each `.prom` file is read");
                diags.append(&mut sd);
                let stemmed = rel_path.with_extension("");
                let rel: String = stemmed
                    .components()
                    .map(|c| format!("/{}", c.as_os_str().to_string_lossy()))
                    .collect();
                let short = name_key(
                    &stemmed
                        .file_name()
                        .map(|f| f.to_string_lossy().to_string())
                        .unwrap_or_default(),
                );
                if Some(path) == first {
                    entry = Some(modules.len());
                }
                modules.push(Module {
                    file,
                    path: rel_path,
                    rel,
                    short,
                    declared,
                });
            }
            Some("md" | "txt") => {
                let stem = rel_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                knowledge.push(KnowledgeFile {
                    key: name_key(&stem),
                    rel: path.to_string(),
                });
            }
            _ => {}
        }
    }
    (
        Project {
            root,
            config,
            has_config,
            sources,
            modules,
            knowledge,
            entry,
            in_memory: true,
            folder: None,
            browser: false,
            lowers: None,
            in_place: true,
            shapes: Default::default(),
        },
        diags,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files listed in the walk that finds the modules are the files
    /// [`files_under`] lists, in its order: under folders the walk leaves
    /// (excluded, always skipped, not walked without `prom.toml`, links)
    /// too, hidden ones never (spec/typed.md §6.52).
    #[test]
    fn the_files_listed_with_the_modules_are_the_files_under_the_root() {
        let dir = std::env::temp_dir().join(format!("prom-listing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let write = |rel: &str| {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder made");
            std::fs::write(path, "flow main gives text:\n  finish with \"x\"\n").expect("written");
        };
        for rel in [
            "with/prom.toml",
            "with/main.prom",
            "with/docs/policy.md",
            "with/sub/b.prom",
            "with/sub/deeper/c.txt",
            "with/node_modules/pkg/index.js",
            "with/dist/out.prom",
            "with/gen/made.prom",
            "with/gen/more/notes.md",
            "with/.hidden/secret.prom",
            "with/.prom-cache/entry",
            "without/one.prom",
            "without/two.prom",
            "without/sub/three.prom",
            "without/sub/four.md",
        ] {
            write(rel);
        }
        std::fs::write(dir.join("with/prom.toml"), "[scan]\nexclude = [\"gen\"]\n")
            .expect("written");
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(dir.join("with/sub"), dir.join("with/linked"));
            let _ =
                std::os::unix::fs::symlink(dir.join("with/main.prom"), dir.join("with/also.prom"));
        }
        for target in [
            dir.join("with"),
            dir.join("with/sub"),
            dir.join("without"),
            dir.join("without/one.prom"),
        ] {
            let (p, _, all) = load_apart_listing(&target, &ParseCache::off(), None);
            let mut want = vec![];
            files_under(&p.root, &mut want);
            assert_eq!(all, want, "{}", target.display());
            assert!(!all.is_empty());
            let hidden = all.iter().any(|f| {
                let rel = f.strip_prefix(&dir).unwrap_or(f);
                rel.components()
                    .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
            });
            assert!(!hidden, "hidden files listed");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
