//! `prom fmt`: rewrites the forms prom 0.16 retired into the ones that
//! replace them (spec/core.md §5.8 and §5.6), and the symbols into their
//! words, leaving every other byte of the file as it was.
//!
//! The rewriting is written in prom (`selfhost/fmt.prom`, built into prom
//! with the rest of the front end, spec/typed.md §6.65): its two passes, a
//! `run` inside a value moved to a line of its own, and the old calls and
//! the symbols written as phrases and words, work on what the lexer and the
//! parser written in prom read of each file, as they read it. What stays
//! here is what prom has no words for yet: finding the files of a target,
//! reading them, running the files on threads of their own, and asking the
//! checker for the types of the project, which a file's second pass needs
//! when it rewrites `part(...)`, `item(...)` or `l[i]` on a value that is
//! not a list written out (only the checker's types tell a list from text
//! there).
//!
//! A file is formatted by `fmt.format_of`, both passes at once; one whose
//! second pass needs types waits after its first (`waiting`), until the
//! project, as the first pass left every file of it, is checked, and then
//! has its second pass with the types the checker gave its own flows
//! (`fmt.phrased_of`). Lowering's types (`selfhost/lower.prom`) fill in a
//! few the checker left `unknown`; a file whose second pass asks about such
//! a value waits once more, for those ([`list_places`],
//! `fmt.phrased_with`).

use crate::cache::ParseCache;
use crate::value::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// What `prom fmt` did to the files of a target.
pub struct Outcome {
    /// Each file that changed, with its new text.
    pub changed: Vec<(PathBuf, String)>,
    /// What was left for a person: `file:line: why`.
    pub left: Vec<String>,
}

/// What `fmt.format_of` (or `fmt.phrased_of`) made of a file
/// (`fmt.formatted` in `selfhost/fmt.prom`).
struct Formatted {
    /// The file after both passes; while `waiting`, after the first.
    text: String,
    /// The file after the first pass.
    first: String,
    /// What the first pass left for a person.
    first_left: Vec<String>,
    /// What the second pass left for a person.
    left: Vec<String>,
    /// The second pass needs the project's types.
    waiting: bool,
    /// How many flows the file declares after the first pass.
    flows: usize,
}

impl Formatted {
    /// What a file the selfhost programs failed to format (never, but for
    /// a bug, or a file nested deeper than they go) is left as: as it is,
    /// as a file with syntax errors is.
    fn failed(text: &str) -> Formatted {
        Formatted {
            text: text.to_string(),
            first: text.to_string(),
            first_left: vec![" has syntax errors: fix them, then run `prom fmt` again".to_string()],
            left: vec![],
            waiting: false,
            flows: 0,
        }
    }

    fn read(v: &Value) -> Option<Formatted> {
        let Value::Record(r) = v else { return None };
        let text = |name: &str| match r.get(name) {
            Some(Value::Text(t)) => Some(t.to_string()),
            _ => None,
        };
        let texts = |name: &str| match r.get(name) {
            Some(Value::List(l)) => l
                .iter()
                .map(|v| match v {
                    Value::Text(t) => Some(t.to_string()),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>(),
            _ => None,
        };
        Some(Formatted {
            text: text("text")?,
            first: text("first")?,
            first_left: texts("first_left")?,
            left: texts("left")?,
            waiting: matches!(r.get("waiting"), Some(Value::Bool(true))),
            flows: match r.get("flows") {
                Some(Value::Int(n)) => usize::try_from(*n).ok()?,
                _ => return None,
            },
        })
    }
}

/// Both passes on `text` (`fmt.format_of`). With `typed`, a text whose
/// second pass needs the project's types is left `waiting` after its first.
fn format_one(text: &str, typed: bool) -> Formatted {
    let out = crate::selfhost::fmt_run(
        "format_of",
        vec![("source", Value::text(text)), ("typed", Value::Bool(typed))],
    );
    out.ok()
        .as_ref()
        .and_then(Formatted::read)
        .unwrap_or_else(|| Formatted::failed(text))
}

/// The second pass on `first`, a text the first pass left, with `flows`,
/// what the checker typed of the flows it declares (`fmt.phrased_of`).
fn phrase_one(first: &str, flows: Vec<Value>) -> Formatted {
    let out = crate::selfhost::fmt_run(
        "phrased_of",
        vec![
            ("source", Value::text(first)),
            ("flows", Value::list(flows)),
        ],
    );
    out.ok()
        .as_ref()
        .and_then(Formatted::read)
        .unwrap_or_else(|| Formatted::failed(first))
}

/// How many flows `text` declares (`fmt.flows_in`); `None` when it cannot
/// be read.
fn flows_in(text: &str) -> Option<usize> {
    match crate::selfhost::fmt_run("flows_in", vec![("source", Value::text(text))]) {
        Ok(Value::Int(n)) => usize::try_from(n).ok(),
        _ => None,
    }
}

/// What the checker written in prom gives of the types of `p`'s values
/// (`checked.typing`); `None` where it gives none.
fn typing(p: &crate::project::Project) -> Option<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    return crate::selfhost::typing_of(p);
    #[cfg(target_arch = "wasm32")]
    {
        let _ = p;
        None
    }
}

/// What the checker typed of every flow of every module, in order (the
/// `flows` of `typing`).
fn flows_of(typing: &Value) -> Option<Vec<Value>> {
    let Value::Record(typing) = typing else {
        return None;
    };
    match typing.get("flows") {
        Some(Value::List(l)) => Some(l.iter().cloned().collect()),
        _ => None,
    }
}

/// The second pass on `first`, where the values that are lists are those
/// `lists` names (`fmt.phrased_with`, [`list_places`]).
fn phrase_with(first: &str, lists: Vec<Value>) -> Formatted {
    let out = crate::selfhost::fmt_run(
        "phrased_with",
        vec![
            ("source", Value::text(first)),
            ("lists", Value::list(lists)),
        ],
    );
    out.ok()
        .as_ref()
        .and_then(Formatted::read)
        .unwrap_or_else(|| Formatted::failed(first))
}

/// The types of `p`'s values as lowering takes them, worked out by
/// `selfhost/lower.prom` ([`crate::prom_types::from_prom_values`]): the
/// checker's (`typing`), and those worked out where it said `unknown`. Read
/// for this when a file's second pass asks about a value whose type the
/// checker left `unknown` (`fmt.doubtful`), which is rare.
fn refined(p: &crate::project::Project, typing: Option<&Value>) -> Option<crate::types::Types> {
    crate::prom_types::from_prom_values(p, typing?).ok()
}

/// Where each value of a flow of module `m` of `p` whose type is a list
/// (an optional one too) starts and ends, and its kind, as `fmt.is_list`
/// looks them up: `<line>:<col>:<end line>:<end col>:<kind>`. The values
/// are those of the tree the prom parser gives for the module's text,
/// numbered as lowering numbers them ([`numbered`]).
fn list_places(
    p: &crate::project::Project,
    m: usize,
    types: Option<&crate::types::Types>,
) -> Vec<Value> {
    use crate::types::Type;
    let Some(types) = types else { return vec![] };
    let Ok(read) = crate::selfhost::read_once(p.sources.get(p.modules[m].file).text()) else {
        return vec![];
    };
    let mut out = vec![];
    for (d, decl) in nodes(&read, &["tree", "declarations"]).iter().enumerate() {
        if text_of(decl, "kind") != Some("flow") {
            continue;
        }
        let typed = types.values((m, d));
        if typed.is_empty() {
            continue;
        }
        let mut places = vec![];
        numbered(nodes(decl, &["body"]), &mut places);
        for &(at, t) in typed {
            let mut t = types.get(t);
            while let Type::Optional(inner) = t {
                t = types.get(*inner);
            }
            if matches!(t, Type::List(_))
                && let Some(place) = places.get(at as usize)
            {
                out.push(Value::text(place.as_str()));
            }
        }
    }
    out
}

/// The field `path` of `v`, field after field, as a list: empty when it
/// is none.
fn nodes<'v>(v: &'v Value, path: &[&str]) -> &'v [Value] {
    let mut at = v;
    for name in path {
        match at {
            Value::Record(r) => match r.get(name) {
                Some(next) => at = next,
                None => return &[],
            },
            _ => return &[],
        }
    }
    match at {
        Value::List(items) => &items[..],
        _ => &[],
    }
}

/// The field `name` of `v`, a node of the prom parser's tree.
fn field<'v>(v: &'v Value, name: &str) -> Option<&'v Value> {
    match v {
        Value::Record(r) => r.get(name),
        _ => None,
    }
}

fn text_of<'v>(v: &'v Value, name: &str) -> Option<&'v str> {
    match field(v, name)? {
        Value::Text(t) | Value::Choice(t) => Some(t.as_str()),
        _ => None,
    }
}

/// The place and kind of every value of the lines `body` (a flow's, in
/// the prom parser's tree), in the order lowering numbers them
/// (spec/tir-codec.md §9, `number_stmt` in `selfhost/lower.prom`): a
/// line, then its values, then the lines in it; a value before the values
/// in it.
fn numbered(body: &[Value], out: &mut Vec<String>) {
    for s in body {
        let value = |name: &str, out: &mut Vec<String>| {
            if let Some(e) = field(s, name).filter(|e| !matches!(e, Value::Missing)) {
                numbered_value(e, out);
            }
        };
        let values = |name: &str, out: &mut Vec<String>| {
            nodes(s, &[name])
                .iter()
                .for_each(|e| numbered_value(e, out));
        };
        let block = |name: &str, out: &mut Vec<String>| numbered(nodes(s, &[name]), out);
        match text_of(s, "kind").unwrap_or_default() {
            "set" | "expression" | "finish" | "add" => value("value", out),
            "if" => {
                value("condition", out);
                block("body", out);
                block("else_body", out);
            }
            "for_each" => {
                value("in", out);
                block("body", out);
            }
            "when" => {
                value("subject", out);
                for arm in nodes(s, &["arms"]) {
                    nodes(arm, &["values"])
                        .iter()
                        .for_each(|v| numbered_value(v, out));
                    numbered(nodes(arm, &["body"]), out);
                }
                block("otherwise_body", out);
            }
            "set_entry" => {
                value("key", out);
                value("value", out);
            }
            "remove" => value("key", out),
            "for_range" => {
                value("from", out);
                value("to", out);
                block("body", out);
            }
            "repeat_while" => {
                value("condition", out);
                block("body", out);
            }
            "stop" => value("message", out),
            "hand_over" => {
                for a in nodes(s, &["arguments"]) {
                    if let Some(v) = field(a, "value") {
                        numbered_value(v, out);
                    }
                }
            }
            "together" => block("branches", out),
            "ask" => values("about", out),
            _ => {}
        }
    }
}

/// [`numbered`] of the value `e` and the values in it.
fn numbered_value(e: &Value, out: &mut Vec<String>) {
    let kind = text_of(e, "kind").unwrap_or_default();
    // `values.kind_code`.
    let code = match kind {
        "integer" => 1,
        "number" => 2,
        "text" => 3,
        "yes_no" => 4,
        "missing" => 5,
        "name" => 6,
        "field" => 7,
        "index" => 8,
        "call" => 9,
        "run" => 10,
        "unary" => 11,
        "binary" => 12,
        "one_of" => 13,
        "list" => 14,
        "new_table" => 15,
        "has" => 16,
        "record" => 17,
        "update" => 18,
        // Every kind of value is above.
        _ => return,
    };
    let int = |name: &str| match field(e, name) {
        Some(Value::Int(n)) => *n,
        _ => 0,
    };
    out.push(format!(
        "{}:{}:{}:{}:{code}",
        int("line"),
        int("col"),
        int("end_line"),
        int("end_col")
    ));
    let one = |name: &str, out: &mut Vec<String>| {
        if let Some(v) = field(e, name) {
            numbered_value(v, out);
        }
    };
    let each = |name: &str, out: &mut Vec<String>| {
        nodes(e, &[name])
            .iter()
            .for_each(|v| numbered_value(v, out));
    };
    let each_named = |name: &str, out: &mut Vec<String>| {
        for f in nodes(e, &[name]) {
            if let Some(v) = field(f, "value") {
                numbered_value(v, out);
            }
        }
    };
    match kind {
        "field" | "unary" => one("value", out),
        "call" => {
            one("function", out);
            each("arguments", out);
        }
        "binary" => {
            one("left", out);
            one("right", out);
        }
        "run" => each_named("arguments", out),
        "index" => {
            one("value", out);
            one("index", out);
        }
        "has" => {
            one("value", out);
            one("key", out);
        }
        "one_of" => {
            one("value", out);
            each("items", out);
        }
        "list" => each("items", out),
        "record" => each_named("fields", out),
        "update" => {
            one("value", out);
            each_named("fields", out);
        }
        _ => {}
    }
}

/// Whether the checker's types can be had where prom runs: not in the
/// browser playground.
const TYPED: bool = cfg!(not(target_arch = "wasm32"));

/// The flows of each module of a project, as [`flows_of`] gives them,
/// each module's taken by how many flows it declares (`counts`, in the
/// order of the modules): `None` when the counts are not the checker's.
fn by_module(flows: Option<Vec<Value>>, counts: &[Option<usize>]) -> Option<Vec<Vec<Value>>> {
    let flows = flows?;
    let counts: Vec<usize> = counts.iter().copied().collect::<Option<_>>()?;
    if counts.iter().sum::<usize>() != flows.len() {
        return None;
    }
    let mut rest = flows.into_iter();
    Some(
        counts
            .iter()
            .map(|&n| rest.by_ref().take(n).collect())
            .collect(),
    )
}

/// Rewrite the `.prom` files of `target` (a file, or a project's folder) in
/// memory. Nothing is written to disk.
///
/// Each file is read and formatted on a thread of its own. The files whose
/// second pass needs types wait for them: the project, as the first pass
/// left its files, is checked once (a file given alone brings the other
/// files of its project, read as they are on disk), and each of them has
/// its second pass with the types of its own flows.
pub fn format_target(target: &Path) -> Result<Outcome, String> {
    if !target.exists() {
        return Err(format!("{} does not exist", target.display()));
    }
    // The files of the target, and whether each is a module of its project
    // (its types can be known): no file is read here.
    let (project, _) = crate::project::load_cached(target, &|_| None, &ParseCache::unread());
    let files: Vec<(PathBuf, bool)> = if target.is_file() {
        let key = canonical(target);
        let module = project.modules.iter().any(|m| canonical(&m.path) == key);
        vec![(target.to_path_buf(), module)]
    } else {
        project
            .modules
            .iter()
            .map(|m| (m.path.clone(), true))
            .collect()
    };
    let mut olds = vec![];
    for (path, _) in &files {
        let old = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        olds.push(old);
    }
    let work: Vec<(&str, bool)> = olds
        .iter()
        .zip(&files)
        .map(|(old, (_, module))| (old.as_str(), *module && TYPED))
        .collect();
    let mut done = on_threads(&work, |w| w.0.len(), |&(old, typed)| format_one(old, typed));
    let mut left = vec![];
    for ((path, _), one) in files.iter().zip(&done) {
        for w in &one.first_left {
            left.push(format!("{}:{w}", path.display()));
        }
    }
    if done.iter().any(|d| d.waiting) {
        // The project as the first pass left it, and the types of its
        // flows, by module.
        let firsts: HashMap<PathBuf, usize> = files
            .iter()
            .enumerate()
            .map(|(i, (path, _))| (canonical(path), i))
            .collect();
        let texts: Vec<String> = done.iter().map(|d| d.first.clone()).collect();
        let overlay = |p: &Path| firsts.get(&canonical(p)).map(|&i| texts[i].clone());
        let (project, _) = crate::project::load_cached(target, &overlay, &ParseCache::unread());
        let at: Vec<Option<usize>> = project
            .modules
            .iter()
            .map(|m| firsts.get(&canonical(&m.path)).copied())
            .collect();
        // How many flows each module declares: the files of the target
        // said so; the others (a file given alone) are counted.
        let others: Vec<&str> = project
            .modules
            .iter()
            .zip(&at)
            .filter(|(_, i)| i.is_none())
            .map(|(m, _)| project.sources.get(m.file).text())
            .collect();
        let mut counted = on_threads(&others, |t| t.len(), |t| flows_in(t)).into_iter();
        let counts: Vec<Option<usize>> = at
            .iter()
            .map(|i| match i {
                Some(i) => Some(done[*i].flows),
                None => counted.next().flatten(),
            })
            .collect();
        let typing = typing(&project);
        let mut flows = by_module(typing.as_ref().and_then(flows_of), &counts);
        // Each waiting file, with its module's flows (none without types).
        let mut given: Vec<Vec<Value>> = vec![vec![]; files.len()];
        if let Some(by) = &mut flows {
            for (m, i) in at.iter().enumerate() {
                if let Some(i) = i {
                    given[*i] = std::mem::take(&mut by[m]);
                }
            }
        }
        let waiting: Vec<(usize, Vec<Value>)> = (0..files.len())
            .filter(|&i| done[i].waiting)
            .map(|i| (i, std::mem::take(&mut given[i])))
            .collect();
        let phrased = on_threads(
            &waiting,
            |(i, _)| texts[*i].len(),
            |(i, flows)| phrase_one(&texts[*i], flows.clone()),
        );
        let mut doubtful = vec![];
        for ((i, _), p) in waiting.iter().zip(phrased) {
            if p.waiting {
                doubtful.push(*i);
            }
            done[*i].text = p.text;
            done[*i].left = p.left;
        }
        if !doubtful.is_empty() {
            // The types as lowering takes them.
            let (project, _) = crate::project::load_cached(target, &overlay, &ParseCache::memory());
            let types = refined(&project, typing.as_ref());
            let modules: HashMap<PathBuf, usize> = project
                .modules
                .iter()
                .enumerate()
                .map(|(k, m)| (canonical(&m.path), k))
                .collect();
            let work: Vec<(usize, Vec<Value>)> = doubtful
                .iter()
                .map(|&i| {
                    let lists = match modules.get(&canonical(&files[i].0)) {
                        Some(&k) => list_places(&project, k, types.as_ref()),
                        None => vec![],
                    };
                    (i, lists)
                })
                .collect();
            let phrased = on_threads(
                &work,
                |(i, _)| texts[*i].len(),
                |(i, lists)| phrase_with(&texts[*i], lists.clone()),
            );
            for ((i, _), p) in work.iter().zip(phrased) {
                done[*i].text = p.text;
                done[*i].left = p.left;
            }
        }
    }
    let mut changed = vec![];
    for (((path, _), old), one) in files.iter().zip(&olds).zip(done) {
        for w in &one.left {
            left.push(format!("{}:{w}", path.display()));
        }
        if &one.text != old {
            changed.push((path.clone(), one.text));
        }
    }
    Ok(Outcome { changed, left })
}

/// `f` of each of `work`, in order: on up to 8 threads where there are
/// threads and more than one piece of work, the largest first (by `size`),
/// as a project's files are read (`project::parse_all`).
fn on_threads<W: Sync, T: Send>(
    work: &[W],
    size: impl Fn(&W) -> usize,
    f: impl Fn(&W) -> T + Sync,
) -> Vec<T> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(work.len());
    if cfg!(target_arch = "wasm32") || threads < 2 {
        return work.iter().map(f).collect();
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut order: Vec<usize> = (0..work.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(size(&work[i])));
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

/// Both passes on one text alone, without types (`part` becomes
/// `characters` unless the value is plainly a list). For tests and for a
/// file that is in no project.
pub fn format_text(text: &str) -> (String, Vec<String>) {
    let one = format_one(text, false);
    let mut why = one.first_left;
    why.extend(one.left);
    (one.text, why)
}

/// [`format_text`], with the types of the checker written in prom for the
/// text as a project of its own (`prom fmt -`, spec/typed.md §6.58): `part`
/// and `l[i]` on a list are told from text as in a project's file. Where no
/// types can be worked out, as [`format_text`].
pub fn format_text_typed(text: &str) -> (String, Vec<String>) {
    let mut one = format_one(text, TYPED);
    if one.waiting {
        let files = [("main.prom", one.first.as_str())];
        let (project, _) =
            crate::project::from_memory_cached(&files, &ParseCache::unread(), Path::new(""));
        let typing = typing(&project);
        let flows = by_module(typing.as_ref().and_then(flows_of), &[Some(one.flows)])
            .and_then(|mut by| by.pop())
            .unwrap_or_default();
        let mut p = phrase_one(&one.first, flows);
        if p.waiting {
            // The types as lowering takes them.
            let (project, _) =
                crate::project::from_memory_cached(&files, &ParseCache::memory(), Path::new(""));
            let types = refined(&project, typing.as_ref());
            let lists = list_places(&project, 0, types.as_ref());
            p = phrase_with(&one.first, lists);
        }
        one.text = p.text;
        one.left = p.left;
    }
    let mut why = one.first_left;
    why.extend(one.left);
    (one.text, why)
}

#[cfg(test)]
mod tests {
    use super::format_text;

    /// `src` formatted, with nothing left for a person.
    fn fmt(src: &str) -> String {
        let (out, left) = format_text(src);
        assert!(left.is_empty(), "{left:?}");
        out
    }

    /// The name `fmt.noun_of` gives the result of the flow `flow`.
    fn noun_of(flow: &str) -> String {
        let out =
            crate::selfhost::fmt_run("noun_of", vec![("name", crate::value::Value::text(flow))]);
        match out {
            Ok(crate::value::Value::Text(t)) => t.to_string(),
            other => panic!("noun_of gave {other:?}"),
        }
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
            assert_eq!(noun_of(flow), want, "{flow}");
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
