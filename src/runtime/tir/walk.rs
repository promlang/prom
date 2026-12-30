//! Walks of a flow's tree: every line and every value in it, in the order
//! lowering meets them (spec/typed.md §6.87 numbers them so).

use crate::ast::*;

/// Calls `f` on `e` and every expression inside it.
pub(crate) fn walk_expr<'e>(e: &'e Expr, f: &mut impl FnMut(&'e Expr)) {
    f(e);
    match &e.kind {
        ExprKind::Field(b, _) | ExprKind::Unary(_, b) => walk_expr(b, f),
        ExprKind::Index(a, b) | ExprKind::Has(a, b) | ExprKind::Binary(_, a, b) => {
            walk_expr(a, f);
            walk_expr(b, f);
        }
        ExprKind::Call(c, args) => {
            walk_expr(c, f);
            args.iter().for_each(|a| walk_expr(a, f));
        }
        ExprKind::Run(r) => r.args.iter().for_each(|(_, a)| walk_expr(a, f)),
        ExprKind::OneOf { value, items, .. } => {
            walk_expr(value, f);
            items.iter().for_each(|i| walk_expr(i, f));
        }
        ExprKind::List(items) => items.iter().for_each(|i| walk_expr(i, f)),
        ExprKind::Record { fields, .. } => fields.iter().for_each(|(_, v)| walk_expr(v, f)),
        ExprKind::Update(b, fields) => {
            walk_expr(b, f);
            fields.iter().for_each(|(_, v)| walk_expr(v, f));
        }
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Missing
        | ExprKind::Var(_)
        | ExprKind::NewTable(..) => {}
    }
}

/// Calls `stmt` on every statement of `stmts`, nested ones included, and
/// `expr` on every expression.
pub(crate) fn walk_stmts<'e>(
    stmts: &'e [Stmt],
    stmt: &mut impl FnMut(&'e Stmt),
    expr: &mut impl FnMut(&'e Expr),
) {
    for s in stmts {
        stmt(s);
        match s {
            Stmt::Ask(a) => a.about.iter().flatten().for_each(|e| walk_expr(e, expr)),
            Stmt::Set { value, .. } | Stmt::Add { value, .. } => walk_expr(value, expr),
            Stmt::SetEntry { key, value, .. } => {
                walk_expr(key, expr);
                walk_expr(value, expr);
            }
            Stmt::Remove { key, .. } => walk_expr(key, expr),
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                walk_expr(cond, expr);
                walk_stmts(then, stmt, expr);
                walk_stmts(otherwise.as_deref().unwrap_or_default(), stmt, expr);
            }
            Stmt::When(g) => {
                walk_expr(&g.subject, expr);
                for arm in &g.arms {
                    arm.values.iter().for_each(|v| walk_expr(v, expr));
                    walk_stmts(&arm.body, stmt, expr);
                }
                walk_stmts(g.otherwise.as_deref().unwrap_or_default(), stmt, expr);
            }
            Stmt::ForEach { iter, body, .. } => {
                walk_expr(iter, expr);
                walk_stmts(body, stmt, expr);
            }
            Stmt::ForRange { from, to, body, .. } => {
                walk_expr(from, expr);
                walk_expr(to, expr);
                walk_stmts(body, stmt, expr);
            }
            Stmt::RepeatWhile { cond, body, .. } => {
                walk_expr(cond, expr);
                walk_stmts(body, stmt, expr);
            }
            Stmt::Finish { value, .. } => value.iter().for_each(|v| walk_expr(v, expr)),
            Stmt::Stop { message, .. } => walk_expr(message, expr),
            Stmt::HandOver { run, .. } => run.args.iter().for_each(|(_, a)| walk_expr(a, expr)),
            Stmt::Together { branches, .. } => walk_stmts(branches, stmt, expr),
            Stmt::Expr(e) => walk_expr(e, expr),
        }
    }
}
