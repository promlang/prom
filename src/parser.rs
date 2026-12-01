//! Recursive-descent parser for the structure of a `.prom` file.
//!
//! Errors are collected, not thrown: on a bad line the parser skips to the
//! next line (and over any block indented under it) and keeps going, so one
//! run reports as many problems as possible. A language server needs the same.

use crate::ast::*;
use crate::diag::Diagnostic;
use crate::lexer::{Kw, Tok, Token};
use crate::span::Span;

pub fn parse(tokens: Vec<Token>) -> (Option<Module>, Vec<Diagnostic>) {
    let mut p = Parser {
        tokens,
        pos: 0,
        diags: vec![],
    };
    let module = p.module();
    (module, p.diags)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    diags: Vec<Diagnostic>,
}

/// Marker for "an error was already reported, unwind to the line level".
struct Bail;
type PResult<T> = Result<T, Bail>;

const EXAMPLE_KEYS: [&str; 4] = ["input", "given", "path", "fails"];

impl Parser {
    // ---------- token helpers ----------

    fn peek(&self) -> &Tok {
        &self.tokens[self.pos].tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        let i = (self.pos + n).min(self.tokens.len() - 1);
        &self.tokens[i].tok
    }

    fn span(&self) -> Span {
        self.tokens[self.pos].span
    }

    fn bump(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        t
    }

    fn at(&self, t: &Tok) -> bool {
        self.peek() == t
    }

    fn at_kw(&self, k: Kw) -> bool {
        *self.peek() == Tok::Kw(k)
    }

    fn eat(&mut self, t: &Tok) -> bool {
        if self.at(t) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn error_here(&mut self, expected: &str) -> Bail {
        let found = self.peek().describe();
        let span = self.span();
        let mut d = Diagnostic::error("E0100", span, format!("expected {expected}, found {found}"));
        if let Tok::Kw(k) = self.peek()
            && k.is_reserved()
        {
            d = Diagnostic::error(
                "E0102",
                span,
                format!("`{}` is reserved for a future version of prom", k.as_str()),
            );
        }
        self.diags.push(d);
        Bail
    }

    fn expect(&mut self, t: Tok) -> PResult<Span> {
        if self.at(&t) {
            Ok(self.bump().span)
        } else {
            Err(self.error_here(&t.describe()))
        }
    }

    fn expect_kw(&mut self, k: Kw) -> PResult<Span> {
        self.expect(Tok::Kw(k))
    }

    fn ident(&mut self) -> PResult<Ident> {
        match self.peek().clone() {
            Tok::Ident(name) => {
                let span = self.bump().span;
                Ok(Ident { name, span })
            }
            _ => Err(self.error_here("a name")),
        }
    }

    fn qual_name(&mut self) -> PResult<QualName> {
        let first = self.ident()?;
        let mut span = first.span;
        let mut parts = vec![first];
        while self.at(&Tok::Dot) {
            self.bump();
            let next = self.ident()?;
            span = span.to(next.span);
            parts.push(next);
        }
        Ok(QualName { parts, span })
    }

    fn end_of_line(&mut self) -> PResult<()> {
        if self.eat(&Tok::Newline) || self.at(&Tok::Eof) {
            Ok(())
        } else {
            Err(self.error_here("end of line"))
        }
    }

    /// Skip the rest of the current line, and any block indented under it.
    fn recover_line(&mut self) {
        while !matches!(self.peek(), Tok::Newline | Tok::Eof | Tok::Dedent) {
            self.bump();
        }
        self.eat(&Tok::Newline);
        if self.at(&Tok::Indent) {
            self.skip_block();
        }
    }

    fn skip_block(&mut self) {
        let mut depth = 0;
        loop {
            match self.peek() {
                Tok::Indent => depth += 1,
                Tok::Dedent => {
                    depth -= 1;
                    if depth == 0 {
                        self.bump();
                        return;
                    }
                }
                Tok::Eof => return,
                _ => {}
            }
            self.bump();
        }
    }

    // ---------- module & declarations ----------

    fn module(&mut self) -> Option<Module> {
        while self.eat(&Tok::Newline) {}
        let name = if self.at_kw(Kw::Module) {
            self.bump();
            let n = self.ident().ok();
            if n.is_some() {
                let _ = self.end_of_line();
            } else {
                self.recover_line();
            }
            n
        } else {
            self.diags.push(
                Diagnostic::error(
                    "E0101",
                    self.span(),
                    "file must start with a `module` declaration",
                )
                .with_note("add a first line such as `module Support`"),
            );
            None
        };

        let mut decls = vec![];
        while !self.at(&Tok::Eof) {
            if self.eat(&Tok::Newline) {
                continue;
            }
            if self.at(&Tok::Indent) {
                self.diags.push(Diagnostic::error(
                    "E0103",
                    self.span(),
                    "unexpected indentation at top level",
                ));
                self.skip_block();
                continue;
            }
            match self.decl() {
                Ok(d) => decls.push(d),
                Err(Bail) => self.recover_line(),
            }
        }
        name.map(|name| Module { name, decls })
    }

    fn decl(&mut self) -> PResult<Decl> {
        match self.peek() {
            Tok::Kw(Kw::Use) => self.use_decl().map(Decl::Use),
            Tok::Kw(Kw::Provider) => {
                self.bump();
                let name = self.ident()?;
                self.expect(Tok::Eq)?;
                let value = self.expr()?;
                self.end_of_line()?;
                Ok(Decl::Provider(ProviderDecl { name, value }))
            }
            Tok::Kw(Kw::Knowledge) => {
                self.bump();
                let name = self.ident()?;
                self.expect(Tok::Eq)?;
                let value = self.expr()?;
                self.end_of_line()?;
                Ok(Decl::Knowledge(KnowledgeDecl { name, value }))
            }
            Tok::Kw(Kw::Type) => self.type_decl().map(Decl::Type),
            Tok::Kw(Kw::Enum) => self.enum_decl().map(Decl::Enum),
            Tok::Kw(Kw::Fn) => self.fn_decl().map(Decl::Fn),
            _ => Err(self.error_here(
                "a declaration (`use`, `provider`, `type`, `enum`, `knowledge` or `fn`)",
            )),
        }
    }

    fn use_decl(&mut self) -> PResult<UseDecl> {
        self.expect_kw(Kw::Use)?;
        let path = self.qual_name()?;
        if self.at_kw(Kw::From) {
            self.bump();
            let (file, path_span) = match self.peek().clone() {
                Tok::Str(s) => (s, self.bump().span),
                _ => return Err(self.error_here("a file path string")),
            };
            if path.parts.len() != 1 {
                self.diags.push(
                    Diagnostic::error("E0104", path.span, "a local import needs a single name")
                        .with_label("use a name like `Billing`"),
                );
            }
            self.end_of_line()?;
            Ok(UseDecl::Local {
                alias: path.parts.into_iter().next().unwrap(),
                path: file,
                path_span,
            })
        } else {
            self.end_of_line()?;
            Ok(UseDecl::Std { path })
        }
    }

    fn type_decl(&mut self) -> PResult<TypeDecl> {
        self.expect_kw(Kw::Type)?;
        let name = self.ident()?;
        self.expect(Tok::LBrace)?;
        let mut fields = vec![];
        while !self.at(&Tok::RBrace) {
            let fname = self.ident()?;
            self.expect(Tok::Colon)?;
            let ty = self.type_ref()?;
            let desc = self.opt_desc();
            fields.push(Field {
                name: fname,
                ty,
                desc,
            });
            self.eat(&Tok::Comma);
            if self.at(&Tok::Eof) {
                return Err(self.error_here("`}`"));
            }
        }
        self.bump();
        self.end_of_line()?;
        Ok(TypeDecl { name, fields })
    }

    fn enum_decl(&mut self) -> PResult<EnumDecl> {
        self.expect_kw(Kw::Enum)?;
        let name = self.ident()?;
        self.expect(Tok::LBrace)?;
        let mut variants = vec![];
        while !self.at(&Tok::RBrace) {
            let vname = self.ident()?;
            let desc = self.opt_desc();
            variants.push(Variant { name: vname, desc });
            self.eat(&Tok::Comma);
            if self.at(&Tok::Eof) {
                return Err(self.error_here("`}`"));
            }
        }
        self.bump();
        self.end_of_line()?;
        Ok(EnumDecl { name, variants })
    }

    fn opt_desc(&mut self) -> Option<String> {
        if let Tok::Str(s) = self.peek().clone() {
            self.bump();
            Some(s)
        } else {
            None
        }
    }

    fn type_ref(&mut self) -> PResult<TypeRef> {
        let mut ty = if self.at(&Tok::LBracket) {
            let start = self.bump().span;
            let inner = self.type_ref()?;
            let end = self.expect(Tok::RBracket)?;
            TypeRef::List(Box::new(inner), start.to(end))
        } else {
            TypeRef::Named(self.qual_name()?)
        };
        while self.at(&Tok::Question) {
            let end = self.bump().span;
            let span = ty.span().to(end);
            ty = TypeRef::Optional(Box::new(ty), span);
        }
        Ok(ty)
    }

    fn fn_decl(&mut self) -> PResult<FnDecl> {
        self.expect_kw(Kw::Fn)?;
        let name = self.ident()?;
        self.expect(Tok::LParen)?;
        let mut params = vec![];
        while !self.at(&Tok::RParen) {
            let pname = self.ident()?;
            self.expect(Tok::Colon)?;
            let ty = self.type_ref()?;
            params.push(Param { name: pname, ty });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::RParen)?;
        self.expect(Tok::Arrow)?;
        let ret = self.type_ref()?;
        self.expect(Tok::Colon)?;
        self.expect(Tok::Newline)?;
        let (body, examples) = self.fn_body()?;
        Ok(FnDecl {
            name,
            params,
            ret,
            body,
            examples,
        })
    }

    /// Function body: statements, optionally followed by an `examples:` block.
    fn fn_body(&mut self) -> PResult<(Vec<Stmt>, Vec<Example>)> {
        self.expect(Tok::Indent)?;
        let mut body = vec![];
        let mut examples = vec![];
        let mut examples_seen: Option<Span> = None;
        while !self.at(&Tok::Dedent) && !self.at(&Tok::Eof) {
            if self.eat(&Tok::Newline) {
                continue;
            }
            if self.is_contextual("examples") {
                let span = self.span();
                if examples_seen.is_some() {
                    self.diags.push(Diagnostic::error(
                        "E0105",
                        span,
                        "a function can only have one `examples` block",
                    ));
                }
                examples_seen = Some(span);
                match self.examples() {
                    Ok(mut ex) => examples.append(&mut ex),
                    Err(Bail) => self.recover_line(),
                }
                continue;
            }
            if examples_seen.is_some() {
                self.diags.push(
                    Diagnostic::error("E0106", self.span(), "statement after the `examples` block")
                        .with_note("`examples` must be the last part of a function"),
                );
            }
            match self.stmt() {
                Ok(s) => body.push(s),
                Err(Bail) => self.recover_line(),
            }
        }
        self.eat(&Tok::Dedent);
        Ok((body, examples))
    }

    /// `name:` where `name` is a contextual keyword (not reserved, so it can still be used as a variable).
    fn is_contextual(&self, word: &str) -> bool {
        matches!(self.peek(), Tok::Ident(n) if n == word) && *self.peek_at(1) == Tok::Colon
    }

    // ---------- statements ----------

    fn block(&mut self) -> PResult<Vec<Stmt>> {
        self.expect(Tok::Colon)?;
        self.expect(Tok::Newline)?;
        self.expect(Tok::Indent)?;
        let mut stmts = vec![];
        while !self.at(&Tok::Dedent) && !self.at(&Tok::Eof) {
            if self.eat(&Tok::Newline) {
                continue;
            }
            match self.stmt() {
                Ok(s) => stmts.push(s),
                Err(Bail) => self.recover_line(),
            }
        }
        self.eat(&Tok::Dedent);
        Ok(stmts)
    }

    fn stmt(&mut self) -> PResult<Stmt> {
        let start = self.span();
        match self.peek().clone() {
            Tok::Kw(Kw::Step) => self.step().map(Stmt::Step),
            Tok::Kw(Kw::Let) => {
                self.bump();
                let name = self.ident()?;
                self.expect(Tok::Eq)?;
                let value = self.expr()?;
                self.end_of_line()?;
                Ok(Stmt::Let { name, value })
            }
            Tok::Kw(Kw::If) => self.if_stmt(),
            Tok::Kw(Kw::Match) => {
                self.bump();
                let subject = self.expr()?;
                let span = start.to(subject.span);
                self.expect(Tok::Colon)?;
                self.expect(Tok::Newline)?;
                self.expect(Tok::Indent)?;
                let mut arms = vec![];
                while !self.at(&Tok::Dedent) && !self.at(&Tok::Eof) {
                    if self.eat(&Tok::Newline) {
                        continue;
                    }
                    match self.arm() {
                        Ok(a) => arms.push(a),
                        Err(Bail) => self.recover_line(),
                    }
                }
                self.eat(&Tok::Dedent);
                Ok(Stmt::Match {
                    subject,
                    arms,
                    span,
                })
            }
            Tok::Kw(Kw::For) => {
                self.bump();
                let var = self.ident()?;
                self.expect_kw(Kw::In)?;
                let iter = self.expr()?;
                let span = start.to(iter.span);
                let body = self.block()?;
                Ok(Stmt::For {
                    var,
                    iter,
                    body,
                    span,
                })
            }
            Tok::Kw(Kw::Return) => {
                self.bump();
                let value = self.expr()?;
                let span = start.to(value.span);
                self.end_of_line()?;
                Ok(Stmt::Return { value, span })
            }
            Tok::Kw(Kw::Fail) => {
                self.bump();
                let message = self.expr()?;
                let span = start.to(message.span);
                self.end_of_line()?;
                Ok(Stmt::Fail { message, span })
            }
            Tok::Ident(_) if *self.peek_at(1) == Tok::Eq => {
                let name = self.ident()?;
                self.bump();
                let value = self.expr()?;
                self.end_of_line()?;
                Ok(Stmt::Assign { name, value })
            }
            Tok::Ident(n)
                if EXAMPLE_KEYS.contains(&n.as_str()) && *self.peek_at(1) == Tok::Colon =>
            {
                self.diags.push(Diagnostic::error(
                    "E0107",
                    start,
                    format!("`{n}:` is only allowed inside an `examples` block"),
                ));
                Err(Bail)
            }
            _ => {
                let e = self.expr()?;
                self.end_of_line()?;
                Ok(Stmt::Expr(e))
            }
        }
    }

    fn if_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::If)?;
        let cond = self.expr()?;
        let span = start.to(cond.span);
        let then = self.block()?;
        let otherwise = if self.at_kw(Kw::Else) {
            self.bump();
            if self.at_kw(Kw::If) {
                Some(vec![self.if_stmt()?])
            } else {
                Some(self.block()?)
            }
        } else {
            None
        };
        Ok(Stmt::If {
            cond,
            then,
            otherwise,
            span,
        })
    }

    fn arm(&mut self) -> PResult<Arm> {
        let pattern = match self.peek().clone() {
            Tok::Ident(n) if n == "_" => Pattern::Wildcard(self.bump().span),
            Tok::Ident(_) => Pattern::Variant(self.ident()?),
            Tok::Str(_)
            | Tok::Int(_)
            | Tok::Float(_)
            | Tok::Minus
            | Tok::Kw(Kw::True | Kw::False | Kw::Null) => Pattern::Literal(self.unary()?),
            _ => return Err(self.error_here("a match pattern (enum value, literal or `_`)")),
        };
        let body = if self.at(&Tok::Arrow) {
            self.bump();
            if self.at_kw(Kw::Step) {
                self.diags.push(
                    Diagnostic::error(
                        "E0108",
                        self.span(),
                        "a `step` cannot be written on a one-line match arm",
                    )
                    .with_note(
                        "use `pattern:` and put the step on its own line in the indented block",
                    ),
                );
                return Err(Bail);
            }
            vec![self.stmt()?]
        } else {
            self.block()?
        };
        Ok(Arm { pattern, body })
    }

    fn step(&mut self) -> PResult<StepStmt> {
        self.expect_kw(Kw::Step)?;
        let name = self.ident()?;
        self.expect(Tok::LParen)?;
        let mut args = vec![];
        while !self.at(&Tok::RParen) {
            let arg = if matches!(self.peek(), Tok::Ident(_)) && *self.peek_at(1) == Tok::Eq {
                let n = self.ident()?;
                self.bump();
                StepArg {
                    name: Some(n),
                    value: self.expr()?,
                }
            } else {
                StepArg {
                    name: None,
                    value: self.expr()?,
                }
            };
            args.push(arg);
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::RParen)?;
        self.expect(Tok::Arrow)?;
        let ret = self.type_ref()?;
        let using = if self.at_kw(Kw::Using) {
            self.bump();
            Some(self.qual_name()?)
        } else {
            None
        };
        let mut with = vec![];
        if self.at_kw(Kw::With) {
            self.bump();
            loop {
                with.push(self.qual_name()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
        }
        self.expect(Tok::Colon)?;
        self.expect(Tok::Newline)?;
        let (prompt, prompt_span) = match self.peek().clone() {
            Tok::Prompt(text) if !text.trim().is_empty() => {
                let s = self.bump().span;
                self.eat(&Tok::Newline);
                (text, s)
            }
            _ => {
                self.diags.push(
                    Diagnostic::error(
                        "E0109",
                        name.span,
                        format!("step `{}` has no prompt", name.name),
                    )
                    .with_note("write the prompt as an indented block under the step header"),
                );
                if matches!(self.peek(), Tok::Prompt(_)) {
                    self.bump();
                    self.eat(&Tok::Newline);
                }
                (String::new(), name.span)
            }
        };
        Ok(StepStmt {
            name,
            args,
            ret,
            using,
            with,
            prompt,
            prompt_span,
        })
    }

    // ---------- examples ----------

    fn examples(&mut self) -> PResult<Vec<Example>> {
        self.bump(); // `examples`
        self.expect(Tok::Colon)?;
        self.expect(Tok::Newline)?;
        self.expect(Tok::Indent)?;
        let mut out = vec![];
        while !self.at(&Tok::Dedent) && !self.at(&Tok::Eof) {
            if self.eat(&Tok::Newline) {
                continue;
            }
            match self.example() {
                Ok(e) => out.push(e),
                Err(Bail) => self.recover_line(),
            }
        }
        self.eat(&Tok::Dedent);
        Ok(out)
    }

    fn example(&mut self) -> PResult<Example> {
        let (name, span) = match self.peek().clone() {
            Tok::Str(s) => (s, self.bump().span),
            _ => return Err(self.error_here("an example name in quotes")),
        };
        self.expect(Tok::Colon)?;
        self.expect(Tok::Newline)?;
        self.expect(Tok::Indent)?;
        let mut ex = Example {
            name,
            span,
            input: None,
            given: None,
            path: None,
            fails: None,
        };
        while !self.at(&Tok::Dedent) && !self.at(&Tok::Eof) {
            if self.eat(&Tok::Newline) {
                continue;
            }
            if let Err(Bail) = self.example_entry(&mut ex) {
                self.recover_line();
            }
        }
        self.eat(&Tok::Dedent);
        Ok(ex)
    }

    fn example_entry(&mut self, ex: &mut Example) -> PResult<()> {
        let key = self.ident()?;
        self.expect(Tok::Colon)?;
        let dup = |slot_set: bool, p: &mut Parser| {
            if slot_set {
                p.diags.push(Diagnostic::error(
                    "E0110",
                    key.span,
                    format!("`{}` is given twice in this example", key.name),
                ));
            }
        };
        match key.name.as_str() {
            "input" => {
                dup(ex.input.is_some(), self);
                ex.input = Some(self.expr()?);
            }
            "given" => {
                dup(ex.given.is_some(), self);
                ex.given = Some(self.expr()?);
            }
            "fails" => {
                dup(ex.fails.is_some(), self);
                ex.fails = Some(self.expr()?);
            }
            "path" => {
                dup(ex.path.is_some(), self);
                let mut steps = vec![self.qual_name()?];
                while self.eat(&Tok::Gt) {
                    steps.push(self.qual_name()?);
                }
                ex.path = Some(steps);
            }
            other => {
                self.diags.push(
                    Diagnostic::error(
                        "E0111",
                        key.span,
                        format!("unknown example field `{other}`"),
                    )
                    .with_note("an example can contain `input`, `given`, `path` and `fails`"),
                );
                return Err(Bail);
            }
        }
        self.end_of_line()
    }

    // ---------- expressions ----------

    pub fn expr(&mut self) -> PResult<Expr> {
        self.binary(0)
    }

    fn binary(&mut self, min_prec: u8) -> PResult<Expr> {
        let mut lhs = self.unary()?;
        loop {
            let Some((op, prec)) = self.bin_op() else {
                break;
            };
            if prec < min_prec {
                break;
            }
            self.bump();
            // Comparisons are non-associative: `a < b < c` is rejected.
            let rhs = self.binary(prec + 1)?;
            if prec == 3
                && let Some((_, 3)) = self.bin_op()
            {
                self.diags.push(
                    Diagnostic::error("E0112", self.span(), "comparisons cannot be chained")
                        .with_note("combine them with `and`"),
                );
                return Err(Bail);
            }
            let span = lhs.span.to(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)),
                span,
            };
        }
        Ok(lhs)
    }

    fn bin_op(&self) -> Option<(BinOp, u8)> {
        Some(match self.peek() {
            Tok::Kw(Kw::Or) => (BinOp::Or, 1),
            Tok::Kw(Kw::And) => (BinOp::And, 2),
            Tok::EqEq => (BinOp::Eq, 3),
            Tok::Ne => (BinOp::Ne, 3),
            Tok::Lt => (BinOp::Lt, 3),
            Tok::Le => (BinOp::Le, 3),
            Tok::Gt => (BinOp::Gt, 3),
            Tok::Ge => (BinOp::Ge, 3),
            Tok::Plus => (BinOp::Add, 4),
            Tok::Minus => (BinOp::Sub, 4),
            Tok::Star => (BinOp::Mul, 5),
            Tok::Slash => (BinOp::Div, 5),
            _ => return None,
        })
    }

    fn unary(&mut self) -> PResult<Expr> {
        let start = self.span();
        let op = match self.peek() {
            Tok::Minus => UnOp::Neg,
            Tok::Kw(Kw::Not) => UnOp::Not,
            _ => return self.postfix(),
        };
        self.bump();
        let inner = self.unary()?;
        let span = start.to(inner.span);
        Ok(Expr {
            kind: ExprKind::Unary(op, Box::new(inner)),
            span,
        })
    }

    fn postfix(&mut self) -> PResult<Expr> {
        let mut e = self.primary()?;
        loop {
            match self.peek() {
                Tok::Dot => {
                    self.bump();
                    let f = self.ident()?;
                    let span = e.span.to(f.span);
                    e = Expr {
                        kind: ExprKind::Field(Box::new(e), f),
                        span,
                    };
                }
                Tok::LBracket => {
                    self.bump();
                    let idx = self.expr()?;
                    let end = self.expect(Tok::RBracket)?;
                    let span = e.span.to(end);
                    e = Expr {
                        kind: ExprKind::Index(Box::new(e), Box::new(idx)),
                        span,
                    };
                }
                Tok::LParen => {
                    self.bump();
                    let mut args = vec![];
                    while !self.at(&Tok::RParen) {
                        args.push(self.expr()?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(Tok::RParen)?;
                    let span = e.span.to(end);
                    e = Expr {
                        kind: ExprKind::Call(Box::new(e), args),
                        span,
                    };
                }
                _ => return Ok(e),
            }
        }
    }

    fn primary(&mut self) -> PResult<Expr> {
        let span = self.span();
        let kind = match self.peek().clone() {
            Tok::Int(n) => ExprKind::Int(n),
            Tok::Float(f) => ExprKind::Float(f),
            Tok::Str(s) => ExprKind::Str(s),
            Tok::Kw(Kw::True) => ExprKind::Bool(true),
            Tok::Kw(Kw::False) => ExprKind::Bool(false),
            Tok::Kw(Kw::Null) => ExprKind::Null,
            Tok::Ident(n) => ExprKind::Var(n),
            Tok::LParen => {
                self.bump();
                let e = self.expr()?;
                self.expect(Tok::RParen)?;
                return Ok(e);
            }
            Tok::LBracket => {
                self.bump();
                let mut items = vec![];
                while !self.at(&Tok::RBracket) {
                    items.push(self.expr()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let end = self.expect(Tok::RBracket)?;
                return Ok(Expr {
                    kind: ExprKind::List(items),
                    span: span.to(end),
                });
            }
            Tok::LBrace => {
                self.bump();
                let mut fields = vec![];
                while !self.at(&Tok::RBrace) {
                    let key = self.qual_name()?;
                    self.expect(Tok::Colon)?;
                    let value = self.expr()?;
                    fields.push((key, value));
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let end = self.expect(Tok::RBrace)?;
                return Ok(Expr {
                    kind: ExprKind::Record(fields),
                    span: span.to(end),
                });
            }
            _ => return Err(self.error_here("an expression")),
        };
        self.bump();
        Ok(Expr { kind, span })
    }
}
