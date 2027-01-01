//! A module's declarations ([`ModuleDecls`]) as bytes: what the lowered
//! program an executable carries (spec/tir-codec.md §5) and the selfhost
//! image linked into prom (spec/typed.md §6.79) hold instead of trees.
//!
//! The layout is spec/tir-codec.md §5's: numbers in LEB128, text as its
//! length then its UTF-8 bytes, every list as its count then its items.
//! Reading never panics: bytes cut short, a tag or a flag out of range,
//! text that is not UTF-8, a flow whose place is not its own, a value or a
//! type nested deeper than [`DEPTH`] all give `None`.

use super::*;
use crate::cache::bytes::{Reader, Writer};

/// How deep a type or a value written in a test may be nested in bytes
/// that are read: deeper is refused rather than read on a stack it could
/// overflow.
pub const DEPTH: u32 = 256;

/// The bytes of `d`.
pub fn encode(d: &ModuleDecls) -> Vec<u8> {
    let mut w = Writer::default();
    write(&mut w, d);
    w.buf
}

/// The declarations [`encode`] wrote, the bytes whole; `None` when they
/// are not such.
pub fn decode(bytes: &[u8]) -> Option<ModuleDecls> {
    let mut r = Reader::new(bytes);
    let d = read(&mut r)?;
    r.at_end().then_some(d)
}

/// Writes `d`: how many declarations, then each.
pub fn write(w: &mut Writer, d: &ModuleDecls) {
    w.len(d.decls.len());
    for decl in &d.decls {
        match decl {
            Decl::Use(u) => {
                w.u8(0);
                w.str(&u.path);
                w.str(&u.local);
            }
            Decl::Record(r) => {
                w.u8(1);
                w.str(&r.name);
                fields(w, &r.fields);
            }
            Decl::Choice(c) => {
                w.u8(2);
                w.str(&c.name);
                w.len(c.options.len());
                for o in &c.options {
                    w.str(&o.name);
                    opt_str(w, o.desc.as_deref());
                    match &o.fields {
                        Some(f) => {
                            w.u8(1);
                            fields(w, f);
                        }
                        None => w.u8(0),
                    }
                }
            }
            Decl::Knowledge(k) => {
                w.u8(3);
                w.str(&k.name);
                w.str(&k.path);
            }
            Decl::Flow(f) => {
                w.u8(4);
                w.str(&f.name);
                w.len(f.inputs.len());
                for i in &f.inputs {
                    w.str(&i.name);
                    type_name(w, &i.ty);
                }
                match &f.gives {
                    Some(t) => {
                        w.u8(1);
                        type_name(w, t);
                    }
                    None => w.u8(0),
                }
                w.bool(f.gives_optional);
                strs(w, &f.asks);
            }
            Decl::Test(t) => {
                w.u8(5);
                w.str(&t.name);
                opt_str(w, t.flow.as_deref());
                w.len(t.inputs.len());
                for (name, v) in &t.inputs {
                    w.str(name);
                    lit(w, v);
                }
                w.len(t.pretends.len());
                for p in &t.pretends {
                    strs(w, &p.target);
                    w.len(p.values.len());
                    for v in &p.values {
                        lit(w, v);
                    }
                }
                match &t.expect {
                    None => w.u8(0),
                    Some(Expect::Steps(steps)) => {
                        w.u8(1);
                        w.len(steps.len());
                        for s in steps {
                            strs(w, s);
                        }
                    }
                    Some(Expect::Stop(v)) => {
                        w.u8(2);
                        lit(w, v);
                    }
                }
                match &t.expect_result {
                    Some(v) => {
                        w.u8(1);
                        lit(w, v);
                    }
                    None => w.u8(0),
                }
            }
        }
    }
}

/// Reads what [`write`] wrote.
pub fn read(r: &mut Reader) -> Option<ModuleDecls> {
    let n = r.len()?;
    let mut decls = Vec::with_capacity(n.min(1 << 12));
    for at in 0..n {
        decls.push(match r.u8()? {
            0 => Decl::Use(UseLink {
                path: r.string()?,
                local: r.string()?,
            }),
            1 => Decl::Record(RecordShape {
                name: r.string()?,
                fields: read_fields(r)?,
            }),
            2 => {
                let name = r.string()?;
                let k = r.len()?;
                let mut options = Vec::with_capacity(k.min(1 << 12));
                for _ in 0..k {
                    let name = r.string()?;
                    let desc = read_opt_str(r)?;
                    let fields = match r.u8()? {
                        0 => None,
                        1 => Some(read_fields(r)?),
                        _ => return None,
                    };
                    options.push(OptionShape { name, desc, fields });
                }
                Decl::Choice(ChoiceShape { name, options })
            }
            3 => Decl::Knowledge(KnowledgeLink {
                name: r.string()?,
                path: r.string()?,
            }),
            4 => {
                let name = r.string()?;
                let k = r.len()?;
                let mut inputs = Vec::with_capacity(k.min(1 << 12));
                for _ in 0..k {
                    inputs.push(InputSig {
                        name: r.string()?,
                        ty: read_type_name(r)?,
                    });
                }
                let gives = match r.u8()? {
                    0 => None,
                    1 => Some(read_type_name(r)?),
                    _ => return None,
                };
                Decl::Flow(FlowSig {
                    decl: at,
                    name,
                    inputs,
                    gives,
                    gives_optional: r.bool()?,
                    asks: read_strs(r)?,
                })
            }
            5 => {
                let name = r.string()?;
                let flow = read_opt_str(r)?;
                let k = r.len()?;
                let mut inputs = Vec::with_capacity(k.min(1 << 12));
                for _ in 0..k {
                    inputs.push((r.string()?, read_lit(r)?));
                }
                let k = r.len()?;
                let mut pretends = Vec::with_capacity(k.min(1 << 12));
                for _ in 0..k {
                    let target = read_strs(r)?;
                    let j = r.len()?;
                    let mut values = Vec::with_capacity(j.min(1 << 12));
                    for _ in 0..j {
                        values.push(read_lit(r)?);
                    }
                    pretends.push(PretendLine { target, values });
                }
                let expect = match r.u8()? {
                    0 => None,
                    1 => {
                        let j = r.len()?;
                        let mut steps = Vec::with_capacity(j.min(1 << 12));
                        for _ in 0..j {
                            steps.push(read_strs(r)?);
                        }
                        Some(Expect::Steps(steps))
                    }
                    2 => Some(Expect::Stop(read_lit(r)?)),
                    _ => return None,
                };
                let expect_result = match r.u8()? {
                    0 => None,
                    1 => Some(read_lit(r)?),
                    _ => return None,
                };
                Decl::Test(TestCase {
                    name,
                    flow,
                    inputs,
                    pretends,
                    expect,
                    expect_result,
                })
            }
            _ => return None,
        });
    }
    Some(ModuleDecls { decls })
}

/// Writes a type as written ([`TypeName`]): its tag, then what it holds.
pub fn type_name(w: &mut Writer, t: &TypeName) {
    match t {
        TypeName::Named(parts) => {
            w.u8(0);
            strs(w, parts);
        }
        TypeName::YesNo => w.u8(1),
        TypeName::List(i) => {
            w.u8(2);
            type_name(w, i);
        }
        TypeName::OneOf(opts) => {
            w.u8(3);
            strs(w, opts);
        }
        TypeName::Table(i, keys) => {
            w.u8(match keys {
                crate::types::Keys::Text => 4,
                crate::types::Keys::Integer => 6,
            });
            type_name(w, i);
        }
        TypeName::Outcome(i) => {
            w.u8(5);
            type_name(w, i);
        }
    }
}

/// Reads what [`type_name`] wrote, nested at most [`DEPTH`] deep.
pub fn read_type_name(r: &mut Reader) -> Option<TypeName> {
    if r.depth >= DEPTH {
        return None;
    }
    r.depth += 1;
    let t = match r.u8()? {
        0 => TypeName::Named(read_strs(r)?),
        1 => TypeName::YesNo,
        2 => TypeName::List(Box::new(read_type_name(r)?)),
        3 => TypeName::OneOf(read_strs(r)?),
        4 => TypeName::Table(Box::new(read_type_name(r)?), crate::types::Keys::Text),
        5 => TypeName::Outcome(Box::new(read_type_name(r)?)),
        6 => TypeName::Table(Box::new(read_type_name(r)?), crate::types::Keys::Integer),
        _ => return None,
    };
    r.depth -= 1;
    Some(t)
}

fn lit(w: &mut Writer, v: &Lit) {
    match v {
        Lit::Int(n) => {
            w.u8(0);
            w.int(*n);
        }
        Lit::Float(f) => {
            w.u8(1);
            w.f64(*f);
        }
        Lit::Str(s) => {
            w.u8(2);
            w.str(s);
        }
        Lit::Bool(b) => {
            w.u8(3);
            w.bool(*b);
        }
        Lit::Missing => w.u8(4),
        Lit::Name(n) => {
            w.u8(5);
            w.str(n);
        }
        Lit::Neg(x) => {
            w.u8(6);
            lit(w, x);
        }
        Lit::List(items) => {
            w.u8(7);
            w.len(items.len());
            for x in items {
                lit(w, x);
            }
        }
        Lit::Record { ty, fields } => {
            w.u8(8);
            match ty {
                Some(parts) => {
                    w.u8(1);
                    strs(w, parts);
                }
                None => w.u8(0),
            }
            w.len(fields.len());
            for (name, x) in fields {
                w.str(name);
                lit(w, x);
            }
        }
        Lit::Path(parts) => {
            w.u8(9);
            strs(w, parts);
        }
        Lit::Other => w.u8(10),
    }
}

fn read_lit(r: &mut Reader) -> Option<Lit> {
    if r.depth >= DEPTH {
        return None;
    }
    r.depth += 1;
    let v = match r.u8()? {
        0 => Lit::Int(r.int()?),
        1 => Lit::Float(r.f64()?),
        2 => Lit::Str(r.string()?),
        3 => Lit::Bool(r.bool()?),
        4 => Lit::Missing,
        5 => Lit::Name(r.string()?),
        6 => Lit::Neg(Box::new(read_lit(r)?)),
        7 => {
            let n = r.len()?;
            let mut items = Vec::with_capacity(n.min(1 << 12));
            for _ in 0..n {
                items.push(read_lit(r)?);
            }
            Lit::List(items)
        }
        8 => {
            let ty = match r.u8()? {
                0 => None,
                1 => Some(read_strs(r)?),
                _ => return None,
            };
            let n = r.len()?;
            let mut fields = Vec::with_capacity(n.min(1 << 12));
            for _ in 0..n {
                fields.push((r.string()?, read_lit(r)?));
            }
            Lit::Record { ty, fields }
        }
        9 => Lit::Path(read_strs(r)?),
        10 => Lit::Other,
        _ => return None,
    };
    r.depth -= 1;
    Some(v)
}

fn fields(w: &mut Writer, f: &[FieldShape]) {
    w.len(f.len());
    for f in f {
        w.str(&f.name);
        type_name(w, &f.ty);
        w.bool(f.optional);
        opt_str(w, f.desc.as_deref());
    }
}

fn read_fields(r: &mut Reader) -> Option<Vec<FieldShape>> {
    let n = r.len()?;
    let mut out = Vec::with_capacity(n.min(1 << 12));
    for _ in 0..n {
        out.push(FieldShape {
            name: r.string()?,
            ty: read_type_name(r)?,
            optional: r.bool()?,
            desc: read_opt_str(r)?,
        });
    }
    Some(out)
}

/// Writes a list of texts: how many, then each.
pub fn strs(w: &mut Writer, s: &[String]) {
    w.len(s.len());
    for s in s {
        w.str(s);
    }
}

/// Reads what [`strs`] wrote.
pub fn read_strs(r: &mut Reader) -> Option<Vec<String>> {
    let n = r.len()?;
    let mut out = Vec::with_capacity(n.min(1 << 12));
    for _ in 0..n {
        out.push(r.string()?);
    }
    Some(out)
}

/// Writes a text that may be absent: 0, or 1 and the text.
pub fn opt_str(w: &mut Writer, s: Option<&str>) {
    match s {
        Some(s) => {
            w.u8(1);
            w.str(s);
        }
        None => w.u8(0),
    }
}

/// Reads what [`opt_str`] wrote.
pub fn read_opt_str(r: &mut Reader) -> Option<Option<String>> {
    match r.u8()? {
        0 => Some(None),
        1 => Some(Some(r.string()?)),
        _ => None,
    }
}
