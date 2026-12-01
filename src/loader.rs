//! Loads a module and everything it imports.
//!
//! Loading reads and parses whole files, but only the *structure* ends up in
//! the tree: prompt bodies are stored as text and never interpreted here.

use crate::ast::{Decl, Module, UseDecl};
use crate::diag::Diagnostic;
use crate::span::{FileId, SourceMap, Span};
use crate::{lexer, parser};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct LoadedModule {
    pub file: FileId,
    pub path: PathBuf,
    pub ast: Module,
    /// Local import alias -> index into [`Program::modules`].
    pub imports: HashMap<String, usize>,
}

pub struct Program {
    pub sources: SourceMap,
    pub modules: Vec<LoadedModule>,
    /// Index of the module the user asked for, if it parsed.
    pub entry: Option<usize>,
}

pub fn load(entry: &Path) -> (Program, Vec<Diagnostic>) {
    let mut l = Loader {
        sources: SourceMap::default(),
        modules: vec![],
        by_path: HashMap::new(),
        diags: vec![],
    };
    let entry_idx = match std::fs::canonicalize(entry) {
        Ok(p) => l.load(p, None).ok(),
        Err(e) => {
            l.diags.push(Diagnostic::error(
                "E0200",
                Span::new(FileId(u32::MAX), 0, 0),
                format!("cannot open {}: {e}", entry.display()),
            ));
            None
        }
    };
    (
        Program {
            sources: l.sources,
            modules: l.modules,
            entry: entry_idx,
        },
        l.diags,
    )
}

enum State {
    Loading,
    Done(usize),
    Failed,
}

struct Loader {
    sources: SourceMap,
    modules: Vec<LoadedModule>,
    by_path: HashMap<PathBuf, State>,
    diags: Vec<Diagnostic>,
}

impl Loader {
    /// Returns the module index, or `Err(())` if the file could not be loaded
    /// (an error has been reported).
    fn load(&mut self, path: PathBuf, from: Option<Span>) -> Result<usize, ()> {
        match self.by_path.get(&path) {
            Some(State::Done(i)) => return Ok(*i),
            Some(State::Failed) => return Err(()),
            Some(State::Loading) => {
                let span = from.expect("the entry module cannot be loading already");
                self.diags.push(
                    Diagnostic::error("E0202", span, "import cycle")
                        .with_label(format!("{} is already being imported higher up", path.display()))
                        .with_note("move the shared types or providers into a separate module that both files import"),
                );
                return Err(());
            }
            None => {}
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                let span = from.unwrap_or(Span::new(FileId(u32::MAX), 0, 0));
                self.diags.push(Diagnostic::error(
                    "E0201",
                    span,
                    format!("cannot read {}: {e}", path.display()),
                ));
                self.by_path.insert(path, State::Failed);
                return Err(());
            }
        };
        self.by_path.insert(path.clone(), State::Loading);
        let file = self.sources.add(path.clone(), text);
        let (tokens, mut diags) = lexer::lex(file, &self.sources.get(file).text);
        let (ast, mut pdiags) = parser::parse(tokens);
        self.diags.append(&mut diags);
        self.diags.append(&mut pdiags);
        let Some(ast) = ast else {
            self.by_path.insert(path, State::Failed);
            return Err(());
        };

        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let mut imports = HashMap::new();
        for d in &ast.decls {
            let Decl::Use(UseDecl::Local {
                alias,
                path: rel,
                path_span,
            }) = d
            else {
                continue;
            };
            let target = dir.join(rel);
            let target = match std::fs::canonicalize(&target) {
                Ok(p) => p,
                Err(_) => {
                    self.diags.push(
                        Diagnostic::error(
                            "E0201",
                            *path_span,
                            format!("module file not found: {rel}"),
                        )
                        .with_note(format!("looked for {}", target.display())),
                    );
                    continue;
                }
            };
            if imports.contains_key(&alias.name) {
                self.diags.push(Diagnostic::error(
                    "E0204",
                    alias.span,
                    format!("`{}` is imported twice", alias.name),
                ));
                continue;
            }
            if let Ok(i) = self.load(target, Some(*path_span)) {
                imports.insert(alias.name.clone(), i);
            }
        }

        self.modules.push(LoadedModule {
            file,
            path: path.clone(),
            ast,
            imports,
        });
        let idx = self.modules.len() - 1;
        self.by_path.insert(path, State::Done(idx));
        Ok(idx)
    }
}
