//! Lowering of a module's declarations: the [`ModuleDecls`] run time reads
//! instead of the tree (PROM-156 step 4, spec/typed.md §6.78). Part of
//! lowering, which reads the tree until it is written in prom (step 7).

use crate::ast;
use crate::decls::*;

/// The declarations of `file`, one for each of its declarations, in order.
pub(crate) fn lower_decls(file: &ast::File) -> ModuleDecls {
    let decls = file
        .decls
        .iter()
        .enumerate()
        .map(|(at, d)| match d {
            ast::Decl::Use(u) => Decl::Use(UseLink {
                path: u.path(),
                local: u.local_name().name.clone(),
            }),
            ast::Decl::Record(r) => Decl::Record(RecordShape {
                name: r.name.name.clone(),
                fields: r.fields.iter().map(field).collect(),
            }),
            ast::Decl::Choice(c) => Decl::Choice(ChoiceShape {
                name: c.name.name.clone(),
                options: c
                    .options
                    .iter()
                    .map(|o| OptionShape {
                        name: o.name.name.clone(),
                        desc: o.desc.clone(),
                        fields: o.fields.as_ref().map(|f| f.iter().map(field).collect()),
                    })
                    .collect(),
            }),
            ast::Decl::Knowledge(k) => Decl::Knowledge(KnowledgeLink {
                name: k.name.name.clone(),
                path: k.path.clone(),
            }),
            ast::Decl::Flow(f) => Decl::Flow(flow(at, f)),
            ast::Decl::Test(t) => Decl::Test(test(t)),
        })
        .collect();
    ModuleDecls { decls }
}

/// The type `t` names, without the places it was written at.
pub fn type_name(t: &ast::TypeRef) -> TypeName {
    match t {
        ast::TypeRef::Named(q) => TypeName::Named(parts(q)),
        ast::TypeRef::YesNo(_) => TypeName::YesNo,
        ast::TypeRef::List(i, _) => TypeName::List(Box::new(type_name(i))),
        ast::TypeRef::OneOf(opts, _) => {
            TypeName::OneOf(opts.iter().map(|o| o.name.clone()).collect())
        }
        ast::TypeRef::Table(i, keys, _) => TypeName::Table(Box::new(type_name(i)), *keys),
        ast::TypeRef::Outcome(i, _) => TypeName::Outcome(Box::new(type_name(i))),
    }
}

/// The names of a dotted name, in order.
pub(crate) fn parts(q: &ast::QualName) -> Vec<String> {
    q.parts.iter().map(|p| p.name.clone()).collect()
}

fn field(f: &ast::Field) -> FieldShape {
    FieldShape {
        name: f.name.name.clone(),
        ty: type_name(&f.ty),
        optional: f.optional,
        desc: f.desc.clone(),
    }
}

fn flow(decl: usize, f: &ast::FlowDecl) -> FlowSig {
    let mut asks = vec![];
    ask_names(&f.body, &mut asks);
    FlowSig {
        decl,
        name: f.name.name.clone(),
        inputs: f
            .inputs
            .iter()
            .map(|i| InputSig {
                name: i.name.name.clone(),
                // An input without a type has the type of its name.
                ty: match &i.ty {
                    Some(t) => type_name(t),
                    None => TypeName::Named(vec![i.name.name.clone()]),
                },
            })
            .collect(),
        gives: f.gives.as_ref().map(type_name),
        gives_optional: f.gives_optional,
        asks,
    }
}

/// The names of the questions `stmts` ask, in the order they are written.
fn ask_names(stmts: &[ast::Stmt], out: &mut Vec<String>) {
    use ast::Stmt;
    for s in stmts {
        match s {
            Stmt::Ask(a) => out.push(a.name.name.clone()),
            Stmt::If {
                then, otherwise, ..
            } => {
                ask_names(then, out);
                if let Some(b) = otherwise {
                    ask_names(b, out);
                }
            }
            Stmt::When(g) => {
                for arm in &g.arms {
                    ask_names(&arm.body, out);
                }
                if let Some(b) = &g.otherwise {
                    ask_names(b, out);
                }
            }
            Stmt::ForEach { body, .. }
            | Stmt::ForRange { body, .. }
            | Stmt::RepeatWhile { body, .. } => ask_names(body, out),
            Stmt::Together { branches, .. } => ask_names(branches, out),
            _ => {}
        }
    }
}

fn test(t: &ast::TestDecl) -> TestCase {
    TestCase {
        name: t.name.clone(),
        flow: t.flow.as_ref().map(|n| n.name.clone()),
        inputs: t
            .inputs
            .iter()
            .map(|(n, e)| (n.name.clone(), lit(e)))
            .collect(),
        pretends: t
            .pretends
            .iter()
            .map(|p| PretendLine {
                target: parts(&p.target),
                values: p.values.iter().map(lit).collect(),
            })
            .collect(),
        expect: t.expect.as_ref().map(|e| match e {
            ast::Expect::Steps(steps) => Expect::Steps(steps.iter().map(parts).collect()),
            ast::Expect::Stop(e) => Expect::Stop(lit(e)),
        }),
        expect_result: t.expect_result.as_ref().map(lit),
    }
}

/// A value written in a test, as written.
fn lit(e: &ast::Expr) -> Lit {
    use ast::ExprKind;
    match &e.kind {
        ExprKind::Int(n) => Lit::Int(*n),
        ExprKind::Float(f) => Lit::Float(*f),
        ExprKind::Str(s) => Lit::Str(s.clone()),
        ExprKind::Bool(b) => Lit::Bool(*b),
        ExprKind::Missing => Lit::Missing,
        ExprKind::Var(n) => Lit::Name(n.clone()),
        ExprKind::Unary(ast::UnOp::Neg, i) => Lit::Neg(Box::new(lit(i))),
        ExprKind::List(items) => Lit::List(items.iter().map(lit).collect()),
        ExprKind::Record { fields, ty } => Lit::Record {
            ty: ty.as_ref().map(parts),
            fields: fields
                .iter()
                .map(|(k, v)| (k.name.clone(), lit(v)))
                .collect(),
        },
        ExprKind::Field(..) => match e.as_qual() {
            Some(q) => Lit::Path(parts(&q)),
            None => Lit::Other,
        },
        _ => Lit::Other,
    }
}
