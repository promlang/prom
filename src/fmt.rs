//! `prom fmt`: rewrites the forms prom 0.16 retired into the ones that
//! replace them (spec/core.md §5.8 and §5.6), and the symbols into their
//! words, leaving every other byte of the file as it was.
//!
//! It works in two passes over each file:
//!
//! 1. **`run` inside a value.** A `run` that is part of a larger value
//!    (`if (run check with x: y) and z:`) moves to a line of its own above
//!    the statement, `set total to run total_of with x: y` (named with the
//!    noun of the flow's name, [`noun_of`]), and the value uses the name. A
//!    `run` on the right of `and` or `or` runs only when the left side lets
//!    it, as before: in an `if` with no `else`, `if a and (run g) > 1:`
//!    becomes `if a:`, the `run`, then `if g > 1:` around the block, one
//!    level deeper; elsewhere the two sides go through a yes/no name,
//!    `set ok to z`, `if ok:` + the `run`. In `repeat while`, the lines
//!    above the loop are repeated at the end of its body, so the condition
//!    is worked out again before each round. Three cases are left for a
//!    person, and reported: a `run` in an `else if` condition, on the right
//!    of `otherwise`, and inside `together`.
//! 2. **Old calls.** Each call of a built-in, `count(x)`, becomes its
//!    phrase, `count of x`, with parentheses only where the phrase would
//!    otherwise be read differently. `part` becomes `characters a to b of t`
//!    on text and `items a to b of l` on a list: the checker's types (of the
//!    whole project, after pass 1) tell which. The same pass writes the
//!    symbols in words (PROM-114): `a.b` as `b of a`, `l[i]` as `item i of
//!    l` (on a list), `[]` as `an empty list`, `[a, b]` as `a, b` where it is
//!    the whole value of a line, and `> < >= <= == !=` as `is more than`,
//!    ... A field named like a phrase word, a module path, a table's key and
//!    the fields of a test keep their symbols.
//!
//! Neither pass changes what a program does: a word form is the same tree.

use crate::ast::*;
use crate::cache::ParseCache;
use crate::diag::{Diagnostic, Severity};
use crate::span::{FileId, Span};
use crate::token::{Tok, Token};
use crate::types::{Type, Types};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What `prom fmt` did to the files of a target.
pub struct Outcome {
    /// Each file that changed, with its new text.
    pub changed: Vec<(PathBuf, String)>,
    /// What was left for a person: `file:line: why`.
    pub left: Vec<String>,
}

/// The front end `prom fmt` reads files with, and whose checker gives the
/// types of pass 2 (`part` on a list or on text, `l[i]` on a list).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Front {
    /// The lexer, parser and checker written in prom (spec/typed.md §6.61):
    /// the default. The Rust ones are never reached.
    Prom,
    /// The Rust lexer, parser and checker: `prom fmt --rust-frontend`, kept
    /// for one release, and what the tests compare the default with.
    Rust,
}

/// What a front end read of a text: its tokens, its tree, and its errors
/// and warnings (the lexer's, then the parser's).
struct Read {
    tokens: Vec<Token>,
    tree: File,
    diags: Vec<Diagnostic>,
}

impl Front {
    /// `text`, the file `id`, read by this front end. With `lenient`, a
    /// `run` inside a larger value is read without an error (E0117), as it
    /// was before prom 0.16 (`parser.lenient_read_of`, the Rust
    /// `parse_lenient`); a text without such a `run` reads the same either
    /// way.
    fn read(self, id: FileId, text: &str, lenient: bool) -> Read {
        let (tokens, tree, diags) = match self {
            Front::Prom => crate::selfhost::fmt_read(id, text, lenient),
            Front::Rust => {
                let (tokens, mut diags) = crate::lexer::lex(id, text);
                let (tree, mut more) = match lenient {
                    true => crate::parser::parse_lenient(tokens.clone()),
                    false => crate::parser::parse(tokens.clone()),
                };
                diags.append(&mut more);
                (tokens, tree, diags)
            }
        };
        Read {
            tokens,
            tree,
            diags,
        }
    }

    /// A cache in memory that reads files with this front end: a project
    /// takes from it the trees [`ParseCache::keep`] put there.
    fn cache(self) -> ParseCache {
        match self {
            Front::Prom => ParseCache::memory(),
            Front::Rust => ParseCache::memory().rust(),
        }
    }

    /// The types of a project's values from this front end's checker;
    /// `None` where they cannot be worked out, and pass 2 then treats the
    /// file as [`format_text`] does.
    fn types(self, p: &crate::project::Project) -> Option<Types> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Front::Prom => crate::selfhost::types_of(p),
            #[cfg(target_arch = "wasm32")]
            Front::Prom => None,
            Front::Rust => Some(crate::check::types(p)),
        }
    }
}

/// What pass 1 made of a text: the new text, what was left for a person,
/// and the strict reading of the new text (its tokens, and its tree and
/// errors, which a project then takes).
struct Pass1 {
    text: String,
    left: Vec<String>,
    tokens: Vec<Token>,
    parsed: crate::cache::Parsed,
}

/// Pass 1 on `old`, the file `id`, read by `front`. The text is read
/// strictly first, as a project reads it; only when that finds a `run`
/// inside a larger value (E0117) is it read again, leniently, for pass 1
/// (without one, both readings are the same). When pass 1 changes the
/// text, the new text is read strictly.
fn pass1(front: Front, id: FileId, old: &str) -> Pass1 {
    let strict = front.read(id, old, false);
    let lenient = strict.diags.iter().any(|d| d.code == "E0117");
    let (text, left) = match lenient {
        true => {
            let l = front.read(id, old, true);
            hoist_runs(old, &l.tokens, &l.tree, &l.diags)
        }
        false => hoist_runs(old, &strict.tokens, &strict.tree, &strict.diags),
    };
    let strict = match text == old {
        true => strict,
        false => front.read(id, &text, false),
    };
    Pass1 {
        text,
        left,
        tokens: strict.tokens,
        parsed: (Arc::new(strict.tree), strict.diags),
    }
}

/// Rewrite the `.prom` files of `target` (a file, or a project's folder) in
/// memory, read with `front`. Nothing is written to disk.
///
/// Each file is read once, strictly, by `front` (and again, leniently, when
/// it has a `run` inside a larger value, and once more if pass 1 changes
/// it): pass 2 takes those tokens, and the project whose types pass 2 asks
/// for takes those trees ([`ParseCache::keep`]). Only the other files of
/// that project (the folder of a file without `prom.toml`) are read when it
/// is loaded.
pub fn format_target(target: &Path, front: Front) -> Result<Outcome, String> {
    if !target.exists() {
        return Err(format!("{} does not exist", target.display()));
    }
    // The files and their ids: no file is read here.
    let (project, _) = crate::project::load_cached(target, &|_| None, &ParseCache::unread());
    let files: Vec<(PathBuf, FileId)> = if target.is_file() {
        let key = canonical(target);
        let id = project
            .modules
            .iter()
            .find(|m| canonical(&m.path) == key)
            .map_or(FileId(0), |m| m.file);
        vec![(target.to_path_buf(), id)]
    } else {
        project
            .modules
            .iter()
            .map(|m| (m.path.clone(), m.file))
            .collect()
    };
    let cache = front.cache();
    let mut olds = vec![];
    for (path, _) in &files {
        let old = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        olds.push(old);
    }
    // Pass 1, the files on threads of their own.
    let work: Vec<(FileId, &str)> = files
        .iter()
        .zip(&olds)
        .map(|((_, id), old)| (*id, old.as_str()))
        .collect();
    let done = on_threads(&work, |&(id, old)| pass1(front, id, old));
    let mut left = vec![];
    let mut texts: BTreeMap<PathBuf, (String, Pass1)> = BTreeMap::new();
    for (((path, id), old), one) in files.iter().zip(olds).zip(done) {
        for w in &one.left {
            left.push(format!("{}:{w}", path.display()));
        }
        cache.keep(*id, &one.text, (one.parsed.0.clone(), one.parsed.1.clone()));
        texts.insert(canonical(path), (old, one));
    }
    // Pass 2, with the types of the whole project as pass 1 left it.
    let overlay = |p: &Path| texts.get(&canonical(p)).map(|(_, one)| one.text.clone());
    let (project, _) = crate::project::load_cached(target, &overlay, &cache);
    // Worked out the first time a value's type is needed (`part`, `l[i]`):
    // most projects have neither, and pay nothing for them.
    let types = std::cell::OnceCell::new();
    let lazy = || types.get_or_init(|| front.types(&project)).as_ref();
    // Each module by its path, found once rather than for each file.
    let modules: HashMap<PathBuf, usize> = project
        .modules
        .iter()
        .enumerate()
        .map(|(i, m)| (canonical(&m.path), i))
        .collect();
    let mut changed = vec![];
    for (path, _) in &files {
        let key = canonical(path);
        let (old, one) = &texts[&key];
        let module = modules.get(&key).map(|&i| &project.modules[i]);
        let (text, why) = match module {
            Some(m) => rewrite_calls(&one.text, &one.tokens, &m.ast, Some(&lazy)),
            None => rewrite_calls(&one.text, &one.tokens, &one.parsed.0, None),
        };
        for w in why {
            left.push(format!("{}:{w}", path.display()));
        }
        if &text != old {
            changed.push((path.clone(), text));
        }
    }
    Ok(Outcome { changed, left })
}

/// `f` of each of `work` (each a file and its text), in order: on up to 8
/// threads where there are threads and more than one file, the longest
/// text first, as a project's files are read (`project::parse_all`).
fn on_threads<T: Send>(work: &[(FileId, &str)], f: impl Fn(&(FileId, &str)) -> T + Sync) -> Vec<T> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(work.len());
    if cfg!(target_arch = "wasm32") || threads < 2 {
        return work.iter().map(f).collect();
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut order: Vec<usize> = (0..work.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(work[i].1.len()));
    let out: Vec<std::sync::Mutex<Option<T>>> = work.iter().map(|_| Default::default()).collect();
    let next = AtomicUsize::new(0);
    let run = || {
        while let Some(&i) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
            let done = f(&work[i]);
            *out[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(done);
        }
    };
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                std::thread::Builder::new()
                    .name("prom-fmt".into())
                    // The Rust parser recurses as deep as the tree.
                    .stack_size(64 << 20)
                    .spawn_scoped(scope, run)
            })
            .collect();
        for w in workers.into_iter().flatten() {
            if let Err(e) = w.join() {
                std::panic::resume_unwind(e);
            }
        }
    });
    // What no thread did (none could be started) is done here.
    run();
    out.into_iter()
        .zip(work)
        .map(|(o, w)| {
            let done = o.into_inner().unwrap_or_else(|e| e.into_inner());
            done.unwrap_or_else(|| f(w))
        })
        .collect()
}

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Pass 2 on one text alone, without types (`part` becomes `characters`
/// unless the value is plainly a list), read with `front`. For tests and
/// for a file that is in no project.
pub fn format_text(text: &str, front: Front) -> (String, Vec<String>) {
    let one = pass1(front, FileId(0), text);
    let (text2, more) = rewrite_calls(&one.text, &one.tokens, &one.parsed.0, None);
    let mut why = one.left;
    why.extend(more);
    (text2, why)
}

/// [`format_text`], with the types of `front`'s checker for the text as a
/// project of its own (`prom fmt -`, spec/typed.md §6.58): `part` and
/// `l[i]` on a list are told from text as in a project's file. Where no
/// types can be worked out, as [`format_text`].
pub fn format_text_typed(text: &str, front: Front) -> (String, Vec<String>) {
    // The one file of a project in memory is the file 0.
    let one = pass1(front, FileId(0), text);
    let cache = front.cache();
    cache.keep(
        FileId(0),
        &one.text,
        (one.parsed.0.clone(), one.parsed.1.clone()),
    );
    let (project, _) = crate::project::from_memory_cached(
        &[("main.prom", one.text.as_str())],
        &cache,
        Path::new(""),
    );
    let types = std::cell::OnceCell::new();
    let lazy = || types.get_or_init(|| front.types(&project)).as_ref();
    let m = &project.modules[0];
    let (text2, more) = rewrite_calls(&one.text, &one.tokens, &m.ast, Some(&lazy));
    let mut why = one.left;
    why.extend(more);
    (text2, why)
}

// ---------- shared ----------

struct Edit {
    start: usize,
    end: usize,
    text: String,
}

/// `text` with `edits` made; they do not overlap. Insertions at one place
/// keep their order.
fn apply(text: &str, base: usize, edits: &mut [Edit]) -> String {
    edits.sort_by_key(|e| (e.start, e.end));
    let mut out = String::with_capacity(text.len());
    let mut at = base;
    for e in edits.iter() {
        if e.start < at {
            continue;
        }
        out.push_str(&text[at - base..e.start - base]);
        out.push_str(&e.text);
        at = e.end;
    }
    out.push_str(&text[at - base..]);
    out
}

/// The tokens of a text, to find the parentheses around a value: the
/// parser keeps none (a value in parentheses has the span of what is
/// inside them).
struct Toks {
    /// (start, end, kind) of each token that holds text.
    toks: Vec<(usize, usize, char)>,
}

impl Toks {
    fn new(tokens: &[Token]) -> Toks {
        let toks = tokens
            .iter()
            .filter(|t| !matches!(t.tok, Tok::Newline | Tok::Indent | Tok::Dedent | Tok::Eof))
            .map(|t| {
                let k = match &t.tok {
                    Tok::LParen => '(',
                    Tok::RParen => ')',
                    Tok::RBracket => ']',
                    // A name a call can follow (not `with`, `to`, ...).
                    Tok::Ident(w) if !crate::words::continues_a_value(w) => 'i',
                    _ => '.',
                };
                (t.span.start as usize, t.span.end as usize, k)
            })
            .collect();
        Toks { toks }
    }

    fn first_at(&self, offset: usize) -> usize {
        self.toks.partition_point(|t| t.0 < offset)
    }

    /// The bytes of a value: its span, widened over the parentheses that
    /// the span cuts through (`(a) + (b)` has the span `a) + (b`).
    fn balanced(&self, span: Span) -> (usize, usize) {
        let (s, e) = (span.start as usize, span.end as usize);
        let i = self.first_at(s);
        let j = self.first_at(e);
        let mut depth = 0i32;
        let mut lowest = 0i32;
        for t in &self.toks[i..j] {
            match t.2 {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    lowest = lowest.min(depth);
                }
                _ => {}
            }
        }
        let mut start = s;
        let mut k = i;
        for _ in 0..(-lowest) {
            if k == 0 {
                break;
            }
            k -= 1;
            start = self.toks[k].0;
        }
        let mut end = e;
        for k in (j..self.toks.len()).take((depth - lowest) as usize) {
            end = self.toks[k].1;
        }
        (start, end)
    }

    /// Whether `(start, end)` is right inside a pair of parentheses.
    fn wrapped(&self, start: usize, end: usize) -> bool {
        let i = self.first_at(start);
        let j = self.first_at(end);
        i > 0
            && self.toks[i - 1].2 == '('
            && j < self.toks.len()
            && self.toks[j].2 == ')'
            // Not the parentheses of a call: `count(x)`.
            && !(i > 1 && matches!(self.toks[i - 2].2, 'i' | ')' | ']'))
    }

    /// Whether `(start, end)` is right inside a pair of parentheses, those
    /// of a call too.
    fn in_parens(&self, start: usize, end: usize) -> bool {
        let i = self.first_at(start);
        let j = self.first_at(end);
        i > 0 && self.toks[i - 1].2 == '(' && j < self.toks.len() && self.toks[j].2 == ')'
    }

    /// [`Toks::balanced`], with the parentheses around the value too.
    fn grouped(&self, span: Span) -> (usize, usize) {
        let (mut s, mut t) = self.balanced(span);
        while self.wrapped(s, t) {
            let i = self.first_at(s);
            let j = self.first_at(t);
            s = self.toks[i - 1].0;
            t = self.toks[j].1;
        }
        (s, t)
    }
}

/// The values right inside a value, in the order they are worked out.
fn children(e: &Expr) -> Vec<&Expr> {
    match &e.kind {
        ExprKind::Field(b, _) => vec![b],
        ExprKind::Index(b, i) => vec![b, i],
        ExprKind::Call(f, args) => std::iter::once(&**f).chain(args.iter()).collect(),
        ExprKind::Run(r) => r.args.iter().map(|(_, v)| v).collect(),
        ExprKind::Unary(_, v) => vec![v],
        ExprKind::Binary(_, l, r) => vec![l, r],
        ExprKind::OneOf { value, items, .. } => {
            std::iter::once(&**value).chain(items.iter()).collect()
        }
        ExprKind::List(items) => items.iter().collect(),
        ExprKind::Has(a, b) => vec![a, b],
        ExprKind::Update(b, fields) => std::iter::once(&**b)
            .chain(fields.iter().map(|(_, v)| v))
            .collect(),
        ExprKind::Record { fields, .. } => fields.iter().map(|(_, v)| v).collect(),
        _ => vec![],
    }
}

fn any(e: &Expr, f: &dyn Fn(&Expr) -> bool) -> bool {
    f(e) || children(e).into_iter().any(|c| any(c, f))
}

fn has_run(e: &Expr) -> bool {
    any(e, &|x| matches!(x.kind, ExprKind::Run(_)))
}

/// The line (1-based) of a byte offset.
fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].bytes().filter(|&b| b == b'\n').count() + 1
}

fn line_start(text: &str, offset: usize) -> usize {
    text[..offset].rfind('\n').map_or(0, |i| i + 1)
}

// ---------- pass 1: `run` inside a value ----------

/// Pass 1 on one file: each `run` inside a larger value moves to a line of
/// its own. Gives the new text and what was left for a person.
/// `tokens`, `ast` and `diags` are what a front end read of `text`,
/// leniently (a `run` inside a larger value read without an error).
fn hoist_runs(
    text: &str,
    tokens: &[Token],
    ast: &File,
    diags: &[Diagnostic],
) -> (String, Vec<String>) {
    let toks = Toks::new(tokens);
    if diags.iter().any(|d| d.severity == Severity::Error) {
        return (
            text.to_string(),
            vec![" has syntax errors: fix them, then run `prom fmt` again".to_string()],
        );
    }
    let unit = indent_unit(text);
    let mut h = Hoister {
        text,
        toks: &toks,
        unit,
        edits: vec![],
        left: vec![],
        names: HashSet::new(),
        temps: HashMap::new(),
        in_use: HashSet::new(),
    };
    for d in &ast.decls {
        if let Decl::Flow(f) = d {
            h.names = flow_names(f);
            h.temps.clear();
            h.block(&f.body, false);
        }
    }
    let Hoister {
        mut edits, left, ..
    } = h;
    (apply(text, 0, &mut edits), left)
}

/// The indentation of one level: that of the first indented line, or 4.
fn indent_unit(text: &str) -> String {
    for line in text.lines() {
        let n = line.len() - line.trim_start_matches(' ').len();
        if n > 0 && !line.trim().is_empty() && !line.trim_start().starts_with('#') {
            return " ".repeat(n);
        }
    }
    "    ".to_string()
}

/// Every name written in a flow: a new name must be none of them.
fn flow_names(f: &FlowDecl) -> HashSet<String> {
    let mut names: HashSet<String> = f.inputs.iter().map(|i| i.name.name.clone()).collect();
    fn expr(e: &Expr, names: &mut HashSet<String>) {
        if let ExprKind::Var(n) = &e.kind {
            names.insert(n.clone());
        }
        for c in children(e) {
            expr(c, names);
        }
    }
    fn block(b: &[Stmt], names: &mut HashSet<String>) {
        for s in b {
            match s {
                Stmt::Ask(a) => {
                    names.insert(a.name.name.clone());
                }
                Stmt::Set { name, value } => {
                    names.insert(name.name.clone());
                    expr(value, names);
                }
                Stmt::Add { value, list, .. } => {
                    names.insert(list.name.clone());
                    expr(value, names);
                }
                Stmt::SetEntry { key, value, .. } => {
                    expr(key, names);
                    expr(value, names);
                }
                Stmt::Remove { key, .. } => expr(key, names),
                Stmt::If {
                    cond,
                    then,
                    otherwise,
                    ..
                } => {
                    expr(cond, names);
                    block(then, names);
                    if let Some(o) = otherwise {
                        block(o, names);
                    }
                }
                Stmt::When(w) => {
                    for a in &w.arms {
                        block(&a.body, names);
                    }
                    if let Some(o) = &w.otherwise {
                        block(o, names);
                    }
                }
                Stmt::ForEach {
                    var, iter, body, ..
                } => {
                    names.insert(var.name.clone());
                    expr(iter, names);
                    block(body, names);
                }
                Stmt::ForRange {
                    var,
                    from,
                    to,
                    body,
                    ..
                } => {
                    names.insert(var.name.clone());
                    expr(from, names);
                    expr(to, names);
                    block(body, names);
                }
                Stmt::RepeatWhile { cond, body, .. } => {
                    expr(cond, names);
                    block(body, names);
                }
                Stmt::Finish { value, .. } => {
                    if let Some(v) = value {
                        expr(v, names);
                    }
                }
                Stmt::Stop { message, .. } => expr(message, names),
                Stmt::HandOver { run, .. } => {
                    for (_, v) in &run.args {
                        expr(v, names);
                    }
                }
                Stmt::Together { branches, .. } => block(branches, names),
                Stmt::Expr(e) => expr(e, names),
            }
        }
    }
    block(&f.body, &mut names);
    names
}

struct Hoister<'a> {
    text: &'a str,
    toks: &'a Toks,
    unit: String,
    edits: Vec<Edit>,
    left: Vec<String>,
    /// The names written in the current flow.
    names: HashSet<String>,
    /// The names this pass made in the current flow, each with the flow
    /// whose result it holds (`""` for a yes/no name).
    temps: HashMap<String, String>,
    /// The names made for the statement at hand: each holds a value until
    /// the statement reads it, so none is used twice.
    in_use: HashSet<String>,
}

/// The lines to put above a statement: (levels deeper than it, text).
type Lines = Vec<(usize, String)>;

impl Hoister<'_> {
    fn block(&mut self, body: &[Stmt], in_together: bool) {
        for s in body {
            self.stmt(s, in_together);
        }
    }

    fn stmt(&mut self, s: &Stmt, in_together: bool) {
        // The blocks inside, first.
        match s {
            Stmt::If {
                then, otherwise, ..
            } => {
                self.block(then, in_together);
                if let Some(o) = otherwise {
                    self.block(o, in_together);
                }
            }
            Stmt::When(w) => {
                for a in &w.arms {
                    self.block(&a.body, in_together);
                }
                if let Some(o) = &w.otherwise {
                    self.block(o, in_together);
                }
            }
            Stmt::ForEach { body, .. }
            | Stmt::ForRange { body, .. }
            | Stmt::RepeatWhile { body, .. } => self.block(body, in_together),
            Stmt::Together { branches, .. } => self.block(branches, true),
            _ => {}
        }
        let start = self.stmt_start(s);
        self.in_use.clear();
        if !in_together && self.nested_if(s, start) {
            return;
        }
        // `set going to c is "_" or (run is_digit with c: c)`: `going` is
        // worked out in place, by the lines of `lazy`.
        if let Stmt::Set { name, value } = s
            && let ExprKind::Binary(op @ (BinOp::And | BinOp::Or), l, r) = &value.kind
            && has_run(r)
            && !in_together
            && !any(
                value,
                &|x| matches!(&x.kind, ExprKind::Var(n) if *n == name.name),
            )
            && self.text[line_start(self.text, start)..start]
                .trim()
                .is_empty()
        {
            let mut pre = Lines::new();
            match self.lazy(*op, l, r, &mut pre, 0, Some(&name.name)) {
                Ok(_) => {
                    let indent = self.text[line_start(self.text, start)..start].to_string();
                    let lines = self.lines(&pre, &indent);
                    let end = self.toks.grouped(value.span).1;
                    self.edits.push(Edit {
                        start,
                        end,
                        text: lines
                            .trim_start_matches(' ')
                            .trim_end_matches('\n')
                            .to_string(),
                    });
                }
                Err(why) => {
                    let line = line_of(self.text, start);
                    self.left.push(format!("{line}: {why}"));
                }
            }
            return;
        }
        let mut pre = Lines::new();
        let mut edits = vec![];
        let ok = (|| -> Result<(), String> {
            match s {
                Stmt::Set { value, .. } | Stmt::Expr(value) => {
                    self.whole(value, &mut pre, &mut edits)
                }
                Stmt::Add { value, .. } => self.whole(value, &mut pre, &mut edits),
                Stmt::Finish { value: Some(v), .. } => self.whole(v, &mut pre, &mut edits),
                Stmt::Stop { message, .. } => self.whole(message, &mut pre, &mut edits),
                Stmt::SetEntry { key, value, .. } => {
                    self.collect(key, &mut pre, 0, &mut edits)?;
                    self.whole(value, &mut pre, &mut edits)
                }
                Stmt::Remove { key, .. } => self.collect(key, &mut pre, 0, &mut edits),
                Stmt::If { cond, .. } | Stmt::RepeatWhile { cond, .. } => {
                    self.whole(cond, &mut pre, &mut edits)
                }
                Stmt::ForEach { iter, .. } => self.whole(iter, &mut pre, &mut edits),
                Stmt::ForRange { from, to, .. } => {
                    self.collect(from, &mut pre, 0, &mut edits)?;
                    self.collect(to, &mut pre, 0, &mut edits)
                }
                Stmt::HandOver { run, .. } => {
                    for (_, v) in &run.args {
                        self.collect(v, &mut pre, 0, &mut edits)?;
                    }
                    Ok(())
                }
                _ => Ok(()),
            }
        })();
        // Counted only where it is said: counting it for every statement
        // took most of the time of this pass on a long file (PROM-140).
        if let Err(why) = ok {
            let line = line_of(self.text, start);
            self.left.push(format!("{line}: {why}"));
            return;
        }
        if pre.is_empty() {
            self.edits.extend(edits);
            return;
        }
        let line = line_of(self.text, start);
        let ls = line_start(self.text, start);
        let prefix = &self.text[ls..start];
        let keyword_only = prefix.trim().is_empty();
        if in_together {
            self.left.push(format!(
                "{line}: a `run` inside a value in `together`: give its result a name in a flow of its own"
            ));
            return;
        }
        if prefix.trim() == "else" {
            self.left.push(format!(
                "{line}: a `run` inside the condition of `else if`: write `else:`, then the `run` on a line of its own, then `if`"
            ));
            return;
        }
        let (indent, at, lead) = if keyword_only {
            (prefix.to_string(), start, String::new())
        } else if prefix.trim_end().ends_with(':') {
            // A one-line body (`when c is "(": set ...`) becomes a block.
            let header_indent: String = prefix.chars().take_while(|c| *c == ' ').collect();
            let colon = ls + prefix.trim_end().len();
            let indent = format!("{header_indent}{}", self.unit);
            self.edits.push(Edit {
                start: colon,
                end: start,
                text: String::new(),
            });
            (indent.clone(), start, format!("\n{indent}"))
        } else {
            self.left.push(format!(
                "{line}: a `run` inside a value here: give its result a name on a line of its own"
            ));
            return;
        };
        let lines = self.lines(&pre, &indent);
        if lead.is_empty() {
            self.edits.push(Edit {
                start: at,
                end: at,
                text: format!("{}{indent}", lines.trim_start_matches(' ')),
            });
        } else {
            self.edits.push(Edit {
                start: at,
                end: at,
                text: format!("{lead}{}{indent}", lines.trim_start_matches(' ')),
            });
        }
        self.edits.extend(edits);
        // `repeat while`: the same lines at the end of the body, so the
        // condition is worked out again before the next round.
        if let Stmt::RepeatWhile { body, end, .. } = s {
            let ends = matches!(
                body.last(),
                Some(Stmt::Finish { .. } | Stmt::Stop { .. } | Stmt::HandOver { .. })
            );
            if !ends && let Some(first) = body.first() {
                let fs = self.stmt_start(first);
                let body_indent = self.text[line_start(self.text, fs)..fs].to_string();
                if !body_indent.trim().is_empty() {
                    self.left.push(format!(
                        "{line}: `repeat while` with its body on the same line: write the body as a block"
                    ));
                    return;
                }
                let end_of_line = self.text[end.end as usize..]
                    .find('\n')
                    .map_or(self.text.len(), |i| end.end as usize + i);
                let lines = self.lines(&pre, &body_indent);
                self.edits.push(Edit {
                    start: end_of_line,
                    end: end_of_line,
                    text: format!("\n{}", lines.trim_end_matches('\n')),
                });
            }
        }
    }

    /// `if a and (run g) > 1:` with no `else`, its block on the lines
    /// below: the `run` goes inside an `if a:`, and the block one level
    /// deeper, under `if g > 1:`. This keeps the right side from running
    /// when the left one is `no`, as `and` does, without a yes/no name.
    /// Gives `false`, changing nothing, when the statement is not such an
    /// `if`, or when a line of its block changes too.
    fn nested_if(&mut self, s: &Stmt, start: usize) -> bool {
        let Stmt::If {
            cond,
            then,
            otherwise: None,
            end,
            ..
        } = s
        else {
            return false;
        };
        let ExprKind::Binary(BinOp::And, l, r) = &cond.kind else {
            return false;
        };
        let ls = line_start(self.text, start);
        let indent = &self.text[ls..start];
        if !has_run(r) || has_run(l) || !indent.trim().is_empty() {
            return false;
        }
        let (cs, ce) = self.toks.grouped(cond.span);
        // The `:` right after the condition, then the end of the line.
        let rest = &self.text[ce..];
        let colon = ce + rest.len() - rest.trim_start_matches(' ').len();
        if !self.text[colon..].starts_with(':')
            || !self.text[colon + 1..]
                .trim_start_matches(' ')
                .starts_with(['\n', '\r', '#'])
        {
            return false;
        }
        if then.is_empty() {
            return false;
        }
        let body_start = self.text[colon..]
            .find('\n')
            .map_or(self.text.len(), |i| colon + i + 1);
        let body_end = end.end as usize;
        if body_start >= body_end
            || self
                .edits
                .iter()
                .any(|e| e.end > body_start && e.start < body_end)
        {
            return false;
        }
        let mut pre = Lines::new();
        let Ok(right) = self.rewrite(r, &mut pre, 0) else {
            return false;
        };
        let (l_start, l_end) = self.toks.grouped(l.span);
        let left = self.text[l_start..l_end].to_string();
        let inner = format!("{indent}{}", self.unit);
        let mut lines = String::new();
        for (depth, l) in &pre {
            lines.push('\n');
            lines.push_str(&inner);
            for _ in 0..*depth {
                lines.push_str(&self.unit);
            }
            lines.push_str(l);
        }
        lines.push_str(&format!("\n{inner}if {right}:"));
        self.edits.push(Edit {
            start: cs,
            end: ce,
            text: left,
        });
        self.edits.push(Edit {
            start: colon + 1,
            end: colon + 1,
            text: lines,
        });
        // The block, one level deeper.
        let mut at = body_start;
        while at < body_end {
            let line_end = self.text[at..]
                .find('\n')
                .map_or(self.text.len(), |i| at + i);
            if !self.text[at..line_end].trim().is_empty() {
                self.edits.push(Edit {
                    start: at,
                    end: at,
                    text: self.unit.clone(),
                });
            }
            at = line_end + 1;
        }
        true
    }

    /// The lines of `pre`, at `indent`, each ending with a new line.
    fn lines(&self, pre: &Lines, indent: &str) -> String {
        let mut out = String::new();
        for (depth, l) in pre {
            out.push_str(indent);
            for _ in 0..*depth {
                out.push_str(&self.unit);
            }
            out.push_str(l);
            out.push('\n');
        }
        out
    }

    /// Where a statement starts: its first word.
    fn stmt_start(&self, s: &Stmt) -> usize {
        match s {
            Stmt::Set { name, .. } => self.word_before(name.span.start as usize),
            Stmt::Ask(a) => self.word_before(a.name.span.start as usize),
            Stmt::Expr(e) => self.toks.balanced(e.span).0,
            other => other.span().start as usize,
        }
    }

    fn word_before(&self, offset: usize) -> usize {
        let i = self.toks.first_at(offset);
        if i == 0 {
            offset
        } else {
            self.toks.toks[i - 1].0
        }
    }

    /// A value that fills a whole position: a `run` that is all of it
    /// stays (without parentheses); the values given to it are looked at.
    fn whole(&mut self, e: &Expr, pre: &mut Lines, edits: &mut Vec<Edit>) -> Result<(), String> {
        if let ExprKind::Run(run) = &e.kind {
            for (_, v) in &run.args {
                self.collect(v, pre, 0, edits)?;
            }
            // `set x to (run f)`: the parentheses go.
            let (s, t) = self.toks.balanced(e.span);
            let (mut s2, mut t2) = (s, t);
            while self.toks.wrapped(s2, t2) {
                let i = self.toks.first_at(s2);
                let j = self.toks.first_at(t2);
                s2 = self.toks.toks[i - 1].0;
                t2 = self.toks.toks[j].1;
            }
            if (s2, t2) != (s, t) {
                let inner = self.patched(s, t, edits);
                edits.push(Edit {
                    start: s2,
                    end: t2,
                    text: inner,
                });
            }
            return Ok(());
        }
        self.collect(e, pre, 0, edits)
    }

    /// The text of `[s, t)` with the edits inside it made; those edits are
    /// taken out of `edits`.
    fn patched(&self, s: usize, t: usize, edits: &mut Vec<Edit>) -> String {
        let mut inside: Vec<Edit> = vec![];
        let mut rest = vec![];
        for e in edits.drain(..) {
            if e.start >= s && e.end <= t {
                inside.push(e);
            } else {
                rest.push(e);
            }
        }
        *edits = rest;
        apply(&self.text[s..t], s, &mut inside)
    }

    /// The text of a value with its `run`s replaced, their lines added to
    /// `pre` at `depth`.
    fn rewrite(&mut self, e: &Expr, pre: &mut Lines, depth: usize) -> Result<String, String> {
        let mut edits = vec![];
        self.collect(e, pre, depth, &mut edits)?;
        let (s, t) = self.toks.grouped(e.span);
        Ok(self.patched(s, t, &mut edits))
    }

    fn collect(
        &mut self,
        e: &Expr,
        pre: &mut Lines,
        depth: usize,
        edits: &mut Vec<Edit>,
    ) -> Result<(), String> {
        match &e.kind {
            ExprKind::Run(run) => {
                let mut args = vec![];
                for (n, v) in &run.args {
                    let v = self.rewrite(v, pre, depth)?;
                    args.push(format!("{}: {v}", n.name));
                }
                let target = run.target.text();
                let name = self.temp(&target);
                let with = if args.is_empty() {
                    String::new()
                } else {
                    format!(" with {}", args.join(", "))
                };
                pre.push((depth, format!("set {name} to run {target}{with}")));
                let (s, t) = self.toks.grouped(e.span);
                edits.push(Edit {
                    start: s,
                    end: t,
                    text: name,
                });
                Ok(())
            }
            ExprKind::Binary(op @ (BinOp::And | BinOp::Or), l, r) if has_run(r) => {
                let flag = self.lazy(*op, l, r, pre, depth, None)?;
                let (s, t) = self.toks.grouped(e.span);
                edits.push(Edit {
                    start: s,
                    end: t,
                    text: flag,
                });
                Ok(())
            }
            ExprKind::Call(f, args)
                if matches!(&f.kind, ExprKind::Var(n) if n == "value_or")
                    && args.len() == 2
                    && has_run(&args[1]) =>
            {
                Err("a `run` on the right of `otherwise` (`value_or`) runs only when the value is missing: write an `if ... is missing:` with the `run` inside it".into())
            }
            _ => {
                for c in children(e) {
                    self.collect(c, pre, depth, edits)?;
                }
                Ok(())
            }
        }
    }

    /// `l and r` or `l or r` where `r` has a `run`: lines that work it out
    /// into a yes/no name (`named`, or a new one), which is given back. The
    /// right side runs only when the left one lets it. The left side is the
    /// condition of an `if`, so what it says about a value (`x is not
    /// missing`, `s is question`) holds for the right side, as in `and` and
    /// `or`.
    fn lazy(
        &mut self,
        op: BinOp,
        l: &Expr,
        r: &Expr,
        pre: &mut Lines,
        depth: usize,
        named: Option<&str>,
    ) -> Result<String, String> {
        let left = self.rewrite(l, pre, depth)?;
        let flag = if named.is_none() && self.temps.get(&left).is_some_and(|t| t.is_empty()) {
            let not = if op == BinOp::Or { "not " } else { "" };
            pre.push((depth, format!("if {not}{left}:")));
            left
        } else {
            let flag = match named {
                Some(n) => n.to_string(),
                None => self.temp(""),
            };
            if op == BinOp::And {
                pre.push((depth, format!("set {flag} to no")));
                pre.push((depth, format!("if {left}:")));
            } else {
                pre.push((depth, format!("set {flag} to yes")));
                pre.push((depth, format!("if not ({left}):")));
            }
            flag
        };
        let right = match &r.kind {
            // `set ok to run f`: the `run` is all of the value.
            ExprKind::Run(run) => {
                let mut args = vec![];
                for (n, v) in &run.args {
                    let v = self.rewrite(v, pre, depth + 1)?;
                    args.push(format!("{}: {v}", n.name));
                }
                let with = if args.is_empty() {
                    String::new()
                } else {
                    format!(" with {}", args.join(", "))
                };
                format!("run {}{with}", run.target.text())
            }
            _ => self.rewrite(r, pre, depth + 1)?,
        };
        pre.push((depth + 1, format!("set {flag} to {right}")));
        Ok(flag)
    }

    /// A new name for the result of `run target` (a noun from the flow's
    /// name, [`noun_of`]), or for a yes/no value (`target` empty: `ok`).
    /// The same name is used again for the same flow; never one written in
    /// the flow.
    fn temp(&mut self, target: &str) -> String {
        let noun;
        let base = if target.is_empty() {
            "ok"
        } else {
            noun = noun_of(target.rsplit('.').next().unwrap_or(target));
            &noun
        };
        let mut n = 1;
        loop {
            let name = if n == 1 {
                base.to_string()
            } else {
                format!("{base}_{n}")
            };
            let free = !self.names.contains(&name)
                && !crate::token::is_keyword(&name)
                && !self.in_use.contains(&name);
            match self.temps.get(&name) {
                // Made before for the same flow, by another statement: its
                // result has the same type.
                Some(t) if t == target && !self.in_use.contains(&name) => {
                    self.in_use.insert(name.clone());
                    return name;
                }
                None if free => {
                    self.temps.insert(name.clone(), target.to_string());
                    self.in_use.insert(name.clone());
                    return name;
                }
                _ => n += 1,
            }
        }
    }
}

/// A name for the result of the flow `flow`: the noun in its name, so
/// that the line reads `set total to run total_of`, `set step to run
/// find_step`. Words before or after it that say what the flow does
/// (`_of`, `check_`, `find_`, ...) are left out; a name that would read
/// as a phrase word (`first`, `count`), a type (`text`) or that is empty
/// keeps the flow's name.
fn noun_of(flow: &str) -> String {
    const AFTER: &[&str] = &["_of", "_at", "_for", "_in", "_from", "_with"];
    const BEFORE: &[&str] = &[
        "get_",
        "make_",
        "find_",
        "read_",
        "check_",
        "parse_",
        "build_",
        "compute_",
        "load_",
        "fetch_",
        "look_up_",
        "work_out_",
        "count_",
        "list_",
    ];
    let mut noun = flow;
    for a in AFTER {
        if let Some(x) = noun.strip_suffix(a) {
            noun = x;
            break;
        }
    }
    for b in BEFORE {
        if let Some(x) = noun.strip_prefix(b) {
            noun = x;
            break;
        }
    }
    let usable = !noun.is_empty()
        && !noun.starts_with(|c: char| c.is_ascii_digit())
        && !crate::token::is_keyword(noun)
        && !crate::words::continues_a_value(noun)
        && !matches!(
            noun,
            "count"
                | "length"
                | "first"
                | "last"
                | "keys"
                | "lines"
                | "characters"
                | "character"
                | "sum"
                | "item"
                | "items"
                | "read"
                | "table"
                | "run"
                | "an"
                | "text"
                | "number"
                | "integer"
                | "list"
        );
    if usable { noun } else { flow }.to_string()
}

// ---------- pass 2: old calls ----------

/// How tightly a value holds together, for parentheses (spec/core.md §5.8):
/// a value of a lower level needs them where a higher one is wanted.
const OR: i32 = 0;
const AND: i32 = 1;
const NOT: i32 = 2;
const OTHERWISE: i32 = 3;
const COMPARISON: i32 = 4;
const ADDITIVE: i32 = 5;
const MULTIPLICATIVE: i32 = 6;
const PHRASE: i32 = 7;
const UNARY: i32 = 8;
const OF: i32 = 9;
const TERM: i32 = 10;
/// `run ... with` and `w with f: v`: only a whole value.
const WHOLE: i32 = -1;
/// A position of `item i of l` or `characters a to b of t`: a value with
/// `+ - * /` where a name before `of` is a name, so a field written in
/// words needs parentheses there (spec/core.md §5.8).
const POSITION: i32 = 11;

fn level(e: &Expr) -> i32 {
    match &e.kind {
        ExprKind::Field(b, f) if f.span.start < b.span.start => OF,
        ExprKind::Index(b, _) if e.span.start < b.span.start => OF,
        ExprKind::Binary(op, _, _) => match op {
            BinOp::Or => OR,
            BinOp::And => AND,
            BinOp::Add | BinOp::Sub => ADDITIVE,
            BinOp::Mul | BinOp::Div => MULTIPLICATIVE,
            _ => COMPARISON,
        },
        ExprKind::Unary(UnOp::Not, _) => NOT,
        ExprKind::Unary(UnOp::Neg, _) => UNARY,
        ExprKind::OneOf { .. } | ExprKind::Has(..) => COMPARISON,
        ExprKind::Update(..) => WHOLE,
        ExprKind::Run(r) if !r.args.is_empty() => WHOLE,
        ExprKind::Call(f, _) => match &f.kind {
            ExprKind::Var(n) => phrase_level(n),
            _ => TERM,
        },
        _ => TERM,
    }
}

/// The level of a built-in's phrase.
fn phrase_level(name: &str) -> i32 {
    match name {
        "value_or" => OTHERWISE,
        "starts_with" | "ends_with" | "contains" | "is_letter" | "is_numeric" | "is_mark" => {
            COMPARISON
        }
        "text_of" | "number_of" | "integer_of" | "trim" | "lower" | "upper" | "normalize"
        | "decompose" | "sort" | "split" | "join" | "div" | "rem" => PHRASE,
        "count" | "length" | "first" | "last" | "keys" | "lines" | "characters"
        | "character_of" | "sum" | "part" | "read_file" => OF,
        _ => TERM,
    }
}

/// The level each value right inside `e` is read at, in the order of
/// [`children`].
fn wanted(e: &Expr) -> Vec<i32> {
    match &e.kind {
        ExprKind::Binary(op, _, _) => match op {
            BinOp::Or => vec![OR, AND],
            BinOp::And => vec![AND, NOT],
            BinOp::Add | BinOp::Sub => vec![ADDITIVE, MULTIPLICATIVE],
            BinOp::Mul | BinOp::Div => vec![MULTIPLICATIVE, PHRASE],
            _ => vec![ADDITIVE, ADDITIVE],
        },
        ExprKind::Unary(UnOp::Not, _) => vec![NOT],
        ExprKind::Unary(UnOp::Neg, _) => vec![UNARY],
        // `name of x`, `item i of l`: in words.
        ExprKind::Field(b, f) if f.span.start < b.span.start => vec![OF],
        ExprKind::Index(b, _) if e.span.start < b.span.start => vec![OF, POSITION],
        ExprKind::Field(..) => vec![TERM],
        ExprKind::Index(..) => vec![TERM, OR],
        ExprKind::Has(..) => vec![ADDITIVE, ADDITIVE],
        ExprKind::OneOf { items, .. } => vec![ADDITIVE; items.len() + 1],
        ExprKind::Update(_, fields) => {
            let mut v = vec![TERM];
            v.extend(std::iter::repeat_n(OR, fields.len()));
            v
        }
        // A list, a record, a call or a `run` reads each of its values whole.
        _ => vec![OR; children(e).len()],
    }
}

struct Phraser<'a> {
    text: &'a str,
    toks: Toks,
    types: Option<Lazy<'a>>,
    left: Vec<String>,
    /// The names the current flow makes values with (inputs, `set`,
    /// `ask`, loops): a field of one of them is written in words, a
    /// dotted name that starts with anything else (`step.done`, an option
    /// of a choice) is not.
    values: HashSet<String>,
    /// In a test: only comparisons and lists are written in words there.
    in_test: bool,
}

/// The types of the project, worked out when first asked for.
type Lazy<'a> = &'a dyn Fn() -> Option<&'a Types>;

/// Pass 2 on one file: each call of a built-in becomes its phrase.
/// `tokens` and `ast` are what a front end read of `text`.
fn rewrite_calls<'a>(
    text: &'a str,
    tokens: &[Token],
    ast: &File,
    types: Option<Lazy<'a>>,
) -> (String, Vec<String>) {
    let mut p = Phraser {
        text,
        toks: Toks::new(tokens),
        types,
        left: vec![],
        values: HashSet::new(),
        in_test: false,
    };
    let mut edits = vec![];
    for d in &ast.decls {
        match d {
            Decl::Flow(f) => {
                p.values = value_names(f);
                p.in_test = false;
                p.block(&f.body, &mut edits);
            }
            Decl::Test(t) => {
                p.values.clear();
                p.in_test = true;
                for (_, v) in &t.inputs {
                    p.line_value(v, &mut edits);
                }
                for pr in &t.pretends {
                    for v in &pr.values {
                        p.patch(v, OR, &mut edits);
                    }
                }
                if let Some(v) = &t.expect_result {
                    p.line_value(v, &mut edits);
                }
            }
            _ => {}
        }
    }
    let Phraser { left, .. } = p;
    (apply(text, 0, &mut edits), left)
}

/// Whether a value is a call of a built-in in the old form.
fn old_call(e: &Expr) -> Option<(&str, &[Expr])> {
    match &e.kind {
        ExprKind::Call(f, args) => match &f.kind {
            ExprKind::Var(n) if crate::words::builtin_phrase(n).is_some() => {
                Some((n.as_str(), args))
            }
            _ => None,
        },
        _ => None,
    }
}

impl Phraser<'_> {
    fn block(&mut self, body: &[Stmt], edits: &mut Vec<Edit>) {
        for s in body {
            self.stmt(s, edits);
        }
    }

    fn stmt(&mut self, s: &Stmt, edits: &mut Vec<Edit>) {
        match s {
            Stmt::Ask(a) => {
                for v in a.about.iter().flatten() {
                    self.patch(v, OF, edits);
                }
            }
            Stmt::Set { value, .. } => self.line_value(value, edits),
            Stmt::Expr(value) => self.whole(value, false, edits),
            Stmt::Add { value, .. } => self.whole(value, false, edits),
            Stmt::SetEntry { key, value, .. } => {
                self.patch(key, OR, edits);
                self.line_value(value, edits);
            }
            Stmt::Remove { key, .. } => self.patch(key, OR, edits),
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                self.whole(cond, true, edits);
                self.block(then, edits);
                if let Some(o) = otherwise {
                    self.block(o, edits);
                }
            }
            Stmt::When(w) => {
                self.patch(&w.subject, ADDITIVE, edits);
                for a in &w.arms {
                    for v in &a.values {
                        self.patch(v, UNARY, edits);
                    }
                    self.block(&a.body, edits);
                }
                if let Some(o) = &w.otherwise {
                    self.block(o, edits);
                }
            }
            Stmt::ForEach { iter, body, .. } => {
                self.line_value(iter, edits);
                self.block(body, edits);
            }
            Stmt::ForRange { from, to, body, .. } => {
                self.patch(from, OR, edits);
                self.patch(to, OR, edits);
                self.block(body, edits);
            }
            Stmt::RepeatWhile { cond, body, .. } => {
                self.whole(cond, true, edits);
                self.block(body, edits);
            }
            Stmt::Finish { value, .. } => {
                if let Some(v) = value {
                    self.line_value(v, edits);
                }
            }
            Stmt::Stop { message, .. } => self.whole(message, false, edits),
            Stmt::HandOver { run, .. } => {
                for (_, v) in &run.args {
                    self.patch(v, OR, edits);
                }
            }
            Stmt::Together { branches, .. } => self.block(branches, edits),
        }
    }

    /// A value that fills a whole position. The values given to a `run`
    /// in a condition end before a comparison, `and`, `or`, `otherwise`.
    fn whole(&mut self, e: &Expr, condition: bool, edits: &mut Vec<Edit>) {
        if let ExprKind::Run(run) = &e.kind {
            let at = if condition { ADDITIVE } else { OR };
            for (_, v) in &run.args {
                self.patch(v, at, edits);
            }
            return;
        }
        self.patch(e, WHOLE, edits);
    }

    /// Whether `e` itself changes, read at level `want`: an old call, or a
    /// form with symbols that has words. A field or an item becomes a
    /// phrase only where no parentheses are needed around it.
    fn rewrites(&self, e: &Expr, want: i32) -> bool {
        old_call(e).is_some()
            || is_not_call(e)
            || self.bracket_empty(e)
            || (want <= OF && (self.dotted_field(e).is_some() || self.bracket_item(e).is_some()))
    }

    /// Whether anything in `e` changes.
    fn changes(&self, e: &Expr) -> bool {
        self.rewrites(e, OF)
            || self.symbol_comparison(e).is_some()
            || self.line_list(e)
            || children(e).into_iter().any(|c| self.changes(c))
    }

    /// Rewrite the old calls and symbols in `e`, read at level `want`.
    fn patch(&mut self, e: &Expr, want: i32, edits: &mut Vec<Edit>) {
        if want == POSITION {
            self.patch_position(e, edits);
            return;
        }
        if !self.changes(e) {
            return;
        }
        if self.rewrites(e, want) {
            let (s, t) = self.toks.balanced(e.span);
            if let Some((text, lvl)) = self.render(e) {
                let text = if lvl < want && !self.toks.wrapped(s, t) {
                    format!("({text})")
                } else {
                    text
                };
                edits.push(Edit {
                    start: s,
                    end: t,
                    text,
                });
                return;
            }
            // Left as it is; the values inside may still change.
            for c in children(e) {
                self.patch(c, OR, edits);
            }
            return;
        }
        self.inside(e, edits);
    }

    /// The changes inside `e`, which itself stays: its comparison symbol,
    /// the values right inside it, the lines of a record block.
    fn inside(&mut self, e: &Expr, edits: &mut Vec<Edit>) {
        if let Some(edit) = self.symbol_comparison(e) {
            edits.push(edit);
        }
        if let ExprKind::Record { fields, .. } = &e.kind
            && let Some((first, _)) = fields.first()
            && !self.text[e.span.start as usize..first.span.start as usize].contains('{')
        {
            // A record written as a block: each field is a line of its own.
            for (_, v) in fields {
                self.line_value(v, edits);
            }
            return;
        }
        let wants = wanted(e);
        for (c, w) in children(e).into_iter().zip(wants) {
            self.patch(c, w, edits);
        }
    }

    /// A position (`item i of l`, `characters a to b of t`): a field
    /// written in words there goes in parentheses.
    fn patch_position(&mut self, e: &Expr, edits: &mut Vec<Edit>) {
        let mut mine = vec![];
        self.patch(e, ADDITIVE, &mut mine);
        let (s, t) = self.toks.balanced(e.span);
        if self.toks.in_parens(s, t) {
            edits.extend(mine);
            return;
        }
        let inner = apply(&self.text[s..t], s, &mut mine);
        if needs_group(&inner) {
            edits.push(Edit {
                start: s,
                end: t,
                text: format!("({inner})"),
            });
        } else {
            edits.extend(mine);
        }
    }

    /// The text of a value with its old calls and symbols rewritten, and
    /// its level, read at level `want`.
    fn text(&mut self, e: &Expr, want: i32) -> (String, i32) {
        if self.rewrites(e, want)
            && let Some(r) = self.render(e)
        {
            return r;
        }
        let (s, t) = self.toks.balanced(e.span);
        let mut edits = vec![];
        self.inside(e, &mut edits);
        (apply(&self.text[s..t], s, &mut edits), level(e))
    }

    /// `text`, in parentheses if its level is below `want`.
    fn at(&mut self, e: &Expr, want: i32) -> String {
        let (t, l) = self.text(e, want);
        if l < want { format!("({t})") } else { t }
    }

    /// The text of a position: in parentheses when it holds an `of` (a
    /// field written in words must, and a phrase reads better so), or when
    /// it does not start like a position.
    fn position(&mut self, e: &Expr, starts: fn(&str) -> bool) -> String {
        let t = self.at(e, ADDITIVE);
        if (needs_group(&t) || !starts(&t)) && !one_group(&t) {
            format!("({t})")
        } else {
            t
        }
    }

    /// A value that fills a line (`set`, `finish with`, `for each ...
    /// in`, a field of a block, a test's input): a list of two values or
    /// more, written on one line in brackets, is written in words there,
    /// `"a", "b" and "c"` (spec/core.md §3.4).
    fn line_value(&mut self, e: &Expr, edits: &mut Vec<Edit>) {
        if self.line_list(e)
            && let ExprKind::List(items) = &e.kind
        {
            let mut parts = vec![];
            for it in items {
                let (t, l) = self.text(it, NOT);
                // `is one of` would take the commas of the list.
                let alone = l >= NOT && !matches!(it.kind, ExprKind::OneOf { .. });
                parts.push(if alone || one_group(&t) {
                    t
                } else {
                    format!("({t})")
                });
            }
            let last = parts.pop().unwrap_or_default();
            let text = if parts.len() == 1 {
                format!("{}, {last}", parts[0])
            } else {
                format!("{} and {last}", parts.join(", "))
            };
            let (s, t) = self.toks.balanced(e.span);
            edits.push(Edit {
                start: s,
                end: t,
                text,
            });
            return;
        }
        self.whole(e, false, edits);
    }

    /// Whether `e` is a list of two values or more in brackets on one
    /// line, which a line can hold in words.
    fn line_list(&self, e: &Expr) -> bool {
        let ExprKind::List(items) = &e.kind else {
            return false;
        };
        let (s, t) = (e.span.start as usize, e.span.end as usize);
        items.len() >= 2 && self.text[s..].starts_with('[') && !self.text[s..t].contains('\n')
    }

    /// `[]`, which is written `an empty list`.
    fn bracket_empty(&self, e: &Expr) -> bool {
        matches!(&e.kind, ExprKind::List(items) if items.is_empty())
            && self.text[e.span.start as usize..].starts_with('[')
    }

    /// `base.name`, a field that can be written in words, `name of base`:
    /// not in a test, not a dotted name that does not start with a value
    /// (`step.done`), and not a field whose name is a word of a phrase
    /// (`order.count`: `count of order` is the built-in).
    fn dotted_field<'e>(&self, e: &'e Expr) -> Option<(&'e Expr, &'e Ident)> {
        let ExprKind::Field(base, f) = &e.kind else {
            return None;
        };
        if self.in_test || f.span.start < base.span.start || !field_in_words(&f.name) {
            return None;
        }
        // `line of from` would not read `from` as a value.
        if let Some(root) = value_root(base)
            && (!self.values.contains(root) || crate::words::continues_a_value(root))
        {
            return None;
        }
        Some((base, f))
    }

    /// `list[i]` on a list, which is written `item i of list`. Keys of a
    /// table keep their brackets: `prices["apple"]`.
    fn bracket_item<'e>(&self, e: &'e Expr) -> Option<(&'e Expr, &'e Expr)> {
        let ExprKind::Index(base, i) = &e.kind else {
            return None;
        };
        if self.in_test || e.span.start < base.span.start || !self.is_list(base) {
            return None;
        }
        Some((base, i))
    }

    /// The edit that writes the symbol of a comparison in words: `>` is
    /// `is more than`, `<=` `is at most`, `==` `is`, `!=` `is not`.
    fn symbol_comparison(&self, e: &Expr) -> Option<Edit> {
        let ExprKind::Binary(op, l, r) = &e.kind else {
            return None;
        };
        let words = match op {
            BinOp::Gt => "is more than",
            BinOp::Lt => "is less than",
            BinOp::Ge => "is at least",
            BinOp::Le => "is at most",
            BinOp::Eq => "is",
            BinOp::Ne => "is not",
            _ => return None,
        };
        let from = self.toks.balanced(l.span).1;
        let to = self.toks.balanced(r.span).0;
        let i = self.toks.first_at(from);
        let j = self.toks.first_at(to);
        self.toks.toks[i..j].iter().find_map(|&(a, b, _)| {
            matches!(&self.text[a..b], ">" | "<" | ">=" | "<=" | "==" | "!=").then(|| Edit {
                start: a,
                end: b,
                text: words.to_string(),
            })
        })
    }

    fn note(&mut self, e: &Expr, why: String) {
        let line = line_of(self.text, e.span.start as usize);
        self.left.push(format!("{line}: {why}"));
    }

    /// The phrase for an old call (or `not is_letter(c)`), and its level;
    /// `None` when `e` is neither, or when the call cannot be rewritten
    /// (it has the wrong number of values: the checker says so).
    fn render(&mut self, e: &Expr) -> Option<(String, i32)> {
        if let Some((base, f)) = self.dotted_field(e) {
            let b = self.at(base, OF);
            return Some((format!("{} of {b}", f.name), OF));
        }
        if let Some((base, i)) = self.bracket_item(e) {
            let at = self.position(i, starts_item);
            let l = self.at(base, OF);
            return Some((format!("item {at} of {l}"), OF));
        }
        if self.bracket_empty(e) {
            return Some(("an empty list".into(), TERM));
        }
        if is_not_call(e)
            && let ExprKind::Unary(_, inner) = &e.kind
            && let Some((name, args)) = old_call(inner)
        {
            let what = match name {
                "is_letter" => "letter",
                "is_numeric" => "digit",
                _ => "mark",
            };
            return Some((
                format!("{} is not a {what}", self.at(&args[0], ADDITIVE)),
                COMPARISON,
            ));
        }
        let (name, args) = old_call(e)?;
        let arity_ok = match name {
            "part" => args.len() == 3,
            "sort" => matches!(args.len(), 1 | 2),
            "sum" | "starts_with" | "ends_with" | "contains" | "split" | "join" | "item"
            | "value_or" | "div" | "rem" => args.len() == 2,
            _ => args.len() == 1,
        };
        if !arity_ok {
            self.note(
                e,
                format!(
                    "`{name}(...)` with {} value(s) is not a call prom knows: rewrite it by hand",
                    args.len()
                ),
            );
            return None;
        }
        let field = |e: &Expr| match &e.kind {
            ExprKind::Var(n) => Some(n.clone()),
            ExprKind::Str(s) if is_name(s) => Some(s.clone()),
            _ => None,
        };
        let lvl = phrase_level(name);
        let text = match name {
            "count" | "length" | "first" | "last" | "keys" | "lines" | "characters" => {
                format!("{name} of {}", self.at(&args[0], OF))
            }
            "character_of" => format!("character of {}", self.at(&args[0], OF)),
            "read_file" => {
                let mut v = self.at(&args[0], OF);
                if !starts_value(&v) {
                    v = format!("({v})");
                }
                format!("read file {v}")
            }
            "sum" => {
                let Some(f) = field(&args[1]) else {
                    self.note(
                        e,
                        "`sum` of a field that is not a name: rewrite it by hand".into(),
                    );
                    return None;
                };
                format!("sum of {f} in {}", self.at(&args[0], OF))
            }
            "part" => {
                let word = if self.is_list(&args[0]) {
                    "items"
                } else {
                    "characters"
                };
                let from = self.position(&args[1], starts_range);
                let to = self.position(&args[2], |_| true);
                format!("{word} {from} to {to} of {}", self.at(&args[0], OF))
            }
            "item" if !self.in_test && self.is_list(&args[0]) => {
                let at = self.position(&args[1], starts_item);
                format!("item {at} of {}", self.at(&args[0], OF))
            }
            "item" => {
                let l = self.at(&args[0], TERM);
                let (i, _) = self.text(&args[1], OR);
                return Some((format!("{l}[{i}]"), TERM));
            }
            "starts_with" | "ends_with" | "contains" => {
                let words = match name {
                    "starts_with" => "starts with",
                    "ends_with" => "ends with",
                    _ => "contains",
                };
                format!(
                    "{} {words} {}",
                    self.at(&args[0], ADDITIVE),
                    self.at(&args[1], ADDITIVE)
                )
            }
            "is_letter" | "is_numeric" | "is_mark" => {
                let what = match name {
                    "is_letter" => "letter",
                    "is_numeric" => "digit",
                    _ => "mark",
                };
                format!("{} is a {what}", self.at(&args[0], ADDITIVE))
            }
            "value_or" => format!(
                "{} otherwise {}",
                self.at(&args[0], COMPARISON),
                self.at(&args[1], OTHERWISE)
            ),
            "sort" => {
                let l = self.at(&args[0], PHRASE);
                match args.get(1) {
                    None => format!("{l} sorted"),
                    Some(a) => {
                        let Some(f) = field(a) else {
                            self.note(
                                e,
                                "`sort` by a field that is not a name: rewrite it by hand".into(),
                            );
                            return None;
                        };
                        format!("{l} sorted by {f}")
                    }
                }
            }
            "split" | "join" | "div" | "rem" => {
                let words = match name {
                    "split" => "split by",
                    "join" => "joined with",
                    "div" => "div",
                    _ => "mod",
                };
                format!(
                    "{} {words} {}",
                    self.at(&args[0], PHRASE),
                    self.at(&args[1], UNARY)
                )
            }
            _ => {
                let words = match name {
                    "text_of" => "as text",
                    "number_of" => "as number",
                    "integer_of" => "as integer",
                    "trim" => "trimmed",
                    "lower" => "lowercased",
                    "upper" => "uppercased",
                    "normalize" => "normalized",
                    _ => "decomposed",
                };
                format!("{} {words}", self.at(&args[0], PHRASE))
            }
        };
        Some((text, lvl))
    }

    /// Whether the checker found a list here (for `part`).
    fn is_list(&self, e: &Expr) -> bool {
        if let ExprKind::List(_) = e.kind {
            return true;
        }
        let Some(types) = self.types.and_then(|t| t()) else {
            return false;
        };
        let Some(id) = types.expr(e) else {
            return false;
        };
        let mut t = types.get(id);
        while let Type::Optional(inner) = t {
            t = types.get(*inner);
        }
        matches!(t, Type::List(_))
    }
}

/// `not is_letter(c)`, which becomes `c is not a letter`.
fn is_not_call(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Unary(UnOp::Not, inner) => matches!(
            old_call(inner),
            Some(("is_letter" | "is_numeric" | "is_mark", [_]))
        ),
        _ => false,
    }
}

fn is_name(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_alphabetic() || c == '_')
        && cs.all(|c| c.is_alphanumeric() || c == '_')
        && !crate::token::is_keyword(s)
}

/// The first word of a text, if it starts with one.
fn first_word(t: &str) -> &str {
    let end = t
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(t.len());
    &t[..end]
}

/// Whether `t`, written after `read file`, is read as its value.
fn starts_value(t: &str) -> bool {
    let c = t.chars().next().unwrap_or(' ');
    if c == '"' || c == '(' || c == '[' || c.is_ascii_digit() {
        return true;
    }
    let w = first_word(t);
    !w.is_empty() && !crate::words::continues_a_value(w)
}

/// Whether `t` is one value in parentheses: `(a + 1)`, not `(a) + (b)`.
fn one_group(t: &str) -> bool {
    if !t.starts_with('(') {
        return false;
    }
    let mut depth = 0i32;
    let mut in_text = false;
    let mut escaped = false;
    for (i, c) in t.char_indices() {
        if in_text {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_text = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_text = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return i == t.len() - 1;
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether `t` has the word `of` outside parentheses, brackets, braces
/// and texts.
fn has_of(t: &str) -> bool {
    let mut depth = 0i32;
    let mut in_text = false;
    let mut escaped = false;
    let b = t.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if in_text {
            match c {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_text = false,
                _ => {}
            }
            continue;
        }
        match c {
            b'"' => in_text = true,
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'o' if depth == 0
                && t[i..].starts_with("of")
                && (i == 0 || b[i - 1] == b' ')
                && b.get(i + 2).is_none_or(|&n| n == b' ') =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Whether a position needs parentheses: it holds an `of`, or it ends
/// with a word that `of` would make a phrase of (`item first of l` reads
/// `first of l`).
fn needs_group(t: &str) -> bool {
    let end = t.trim_end();
    let word = &end[end
        .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
        .map_or(0, |i| i + 1)..];
    has_of(t)
        || matches!(
            word,
            "count"
                | "length"
                | "first"
                | "last"
                | "keys"
                | "lines"
                | "characters"
                | "character"
                | "sum"
        )
}

/// Whether `t`, written after `item`, starts its position.
fn starts_item(t: &str) -> bool {
    t.starts_with('"') || starts_range(t)
}

/// Field names that cannot be written `name of x`: the words of a phrase
/// of one value, which always mean the built-in (`count of order`), and
/// words that end or go on a value.
fn field_in_words(name: &str) -> bool {
    !(crate::words::continues_a_value(name)
        || matches!(
            name,
            "count"
                | "length"
                | "first"
                | "last"
                | "keys"
                | "lines"
                | "characters"
                | "character"
                | "sum"
                | "table"
                | "one"
                | "run"
                | "read"
        ))
}

/// The name a value is read from, through its fields and items (`o` for
/// `o.lines[1].x`); `None` for a value worked out another way.
fn value_root(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Var(n) => Some(n),
        ExprKind::Field(b, _) | ExprKind::Index(b, _) => value_root(b),
        _ => None,
    }
}

/// The names a flow makes values with: its inputs, and the names of
/// `set`, `ask` and loops.
fn value_names(f: &FlowDecl) -> HashSet<String> {
    let mut names: HashSet<String> = f.inputs.iter().map(|i| i.name.name.clone()).collect();
    fn block(b: &[Stmt], names: &mut HashSet<String>) {
        for s in b {
            match s {
                Stmt::Ask(a) => {
                    names.insert(a.name.name.clone());
                }
                Stmt::Set { name, .. } => {
                    names.insert(name.name.clone());
                }
                Stmt::If {
                    then, otherwise, ..
                } => {
                    block(then, names);
                    if let Some(o) = otherwise {
                        block(o, names);
                    }
                }
                Stmt::When(w) => {
                    for a in &w.arms {
                        block(&a.body, names);
                    }
                    if let Some(o) = &w.otherwise {
                        block(o, names);
                    }
                }
                Stmt::ForEach { var, body, .. } | Stmt::ForRange { var, body, .. } => {
                    names.insert(var.name.clone());
                    block(body, names);
                }
                Stmt::RepeatWhile { body, .. } => block(body, names),
                Stmt::Together { branches, .. } => block(branches, names),
                _ => {}
            }
        }
    }
    block(&f.body, &mut names);
    names
}

/// Whether `t`, written after `characters` or `items`, starts the range.
fn starts_range(t: &str) -> bool {
    let c = t.chars().next().unwrap_or(' ');
    if one_group(t) || c.is_ascii_digit() {
        return true;
    }
    let w = first_word(t);
    !w.is_empty()
        && !c.is_ascii_digit()
        && !crate::words::continues_a_value(w)
        && !crate::token::is_keyword(w)
}

#[cfg(test)]
mod tests {
    use super::{Front, format_text};

    /// `src` formatted with the front end written in prom, which the Rust
    /// one formats the same.
    fn fmt(src: &str) -> String {
        let (out, left) = format_text(src, Front::Prom);
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(format_text(src, Front::Rust), (out.clone(), left));
        out
    }

    #[test]
    fn calls_become_phrases() {
        let src = "flow f t as text and l as list of text and n as integer, gives text:\n    set a to count(l) + 1\n    set b to text_of(value_or(number_of(t), 0) + 1)\n    set c to join(split(trim(t), \",\"), \" \")\n    set d to first(l).x\n    if starts_with(t, \"#\") and not is_letter(t):\n        finish with part(t, 2, length(t) - 1)\n    set e to div(n * 2, 3) + rem(n, 2)\n    set g to item(sort(l), 1)\n    finish with value_or(t, \"\") + \"!\"\n";
        let want = "flow f t as text and l as list of text and n as integer, gives text:\n    set a to count of l + 1\n    set b to ((t as number otherwise 0) + 1) as text\n    set c to t trimmed split by \",\" joined with \" \"\n    set d to x of first of l\n    if t starts with \"#\" and t is not a letter:\n        finish with characters 2 to (length of t - 1) of t\n    set e to (n * 2) div 3 + n mod 2\n    set g to (l sorted)[1]\n    finish with (t otherwise \"\") + \"!\"\n";
        assert_eq!(fmt(src), want);
    }

    #[test]
    fn runs_move_to_their_own_lines() {
        let src = "flow f x as integer, gives integer:\n    if x > 1 and (run g with n: x) > 2:\n        finish with 1 + (run g with n: (run g with n: x))\n    repeat while (run g with n: x) < 3:\n        set x to x + 1\n    finish with (run g with n: x)\n\nflow g n as integer, gives integer:\n    finish with n\n";
        let want = "flow f x as integer, gives integer:\n    set ok to no\n    if x is more than 1:\n        set g to run g with n: x\n        set ok to g is more than 2\n    if ok:\n        set g to run g with n: x\n        set g_2 to run g with n: g\n        finish with 1 + g_2\n    set g to run g with n: x\n    repeat while g is less than 3:\n        set x to x + 1\n        set g to run g with n: x\n    finish with run g with n: x\n\nflow g n as integer, gives integer:\n    finish with n\n";
        assert_eq!(fmt(src), want);
    }

    #[test]
    fn a_run_after_and_goes_in_a_nested_if() {
        let src = "flow f x as integer, gives integer:\n    if x > 1 and (run total_of with n: x) > 2:\n        # big\n        set x to 2\n\n        set x to 3\n    finish with x\n\nflow total_of n as integer, gives integer:\n    finish with n\n";
        let want = "flow f x as integer, gives integer:\n    if x is more than 1:\n        set total to run total_of with n: x\n        if total is more than 2:\n            # big\n            set x to 2\n\n            set x to 3\n    finish with x\n\nflow total_of n as integer, gives integer:\n    finish with n\n";
        assert_eq!(fmt(src), want);
        // With `else`, the yes/no name stays: the `else` needs it.
        let src = "flow f x as integer, gives integer:\n    if x > 1 and (run total_of with n: x) > 2:\n        finish with 1\n    else:\n        finish with 2\n\nflow total_of n as integer, gives integer:\n    finish with n\n";
        assert!(fmt(src).contains("set ok to no"));
    }

    #[test]
    fn results_are_named_with_a_noun() {
        for (flow, want) in [
            ("total_of", "total"),
            ("check_declarations", "declarations"),
            ("find_step", "step"),
            ("text_at", "text_at"),
            ("first_of", "first_of"),
            ("peek", "peek"),
            ("of", "of"),
        ] {
            assert_eq!(super::noun_of(flow), want, "{flow}");
        }
    }

    #[test]
    fn symbols_become_words() {
        let src = "flow f o as list of integer and t as table of integer, gives list of integer:\n    set a to []\n    set b to [1, 2, 3]\n    set c to [[1], [2, 3]]\n    set d to [x is one of 1, 2, 3]\n    if o[1] > 2 or o[2] <= 3 and o[1] == o[2] and o[1] != 1:\n        set e to t[\"k\"] otherwise 0\n    for each i in [4, 5]:\n        add i to a\n    finish with [a[1], (a[2] > 1) and yes]\n\ntest \"t\":\n    o: [1, 2]\n    expect result: []\n";
        let want = "flow f o as list of integer and t as table of integer, gives list of integer:\n    set a to an empty list\n    set b to 1, 2 and 3\n    set c to [1], [2, 3]\n    set d to (x is one of 1), 2 and 3\n    if o[1] is more than 2 or o[2] is at most 3 and o[1] is o[2] and o[1] is not 1:\n        set e to t[\"k\"] otherwise 0\n    for each i in 4, 5:\n        add i to a\n    finish with a[1], ((a[2] is more than 1) and yes)\n\ntest \"t\":\n    o: 1, 2\n    expect result: an empty list\n";
        assert_eq!(fmt(src), want);
        assert_eq!(fmt(&fmt(src)), want, "a second run changes nothing");
    }

    #[test]
    fn one_line_bodies_become_blocks() {
        let src = "flow f c as text, gives integer:\n    set d to 0\n    when c is \"(\": set d to d + (run g)\n    otherwise: set d to 1\n    finish with d\n\nflow g, gives integer:\n    finish with 1\n";
        let want = "flow f c as text, gives integer:\n    set d to 0\n    when c is \"(\":\n        set g to run g\n        set d to d + g\n    otherwise: set d to 1\n    finish with d\n\nflow g, gives integer:\n    finish with 1\n";
        assert_eq!(fmt(src), want);
    }
}
