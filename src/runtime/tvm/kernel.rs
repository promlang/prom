//! The kernel functions of the typed engine (spec/typed.md §6.1): the
//! built-ins at the types `kernel_result` gives them, with today's results
//! and messages. Those on texts and lists that the selfhost programs use
//! most work on typed values; the others make `Value`s of their values and
//! call today's functions, then make typed what those give.

use super::super::text_fn::TextFn;
use super::*;
use crate::runtime::tir::KFn;

impl<'p> Runtime<'p, '_> {
    /// The kernel functions on `bytes` (spec/system.md §5), each by its
    /// function of `runtime::bytes`. With `take`, the first value is
    /// handed over (`KFn::BytesConcat` and `KFn::SetIntAt` whose first
    /// value is dropped just after: `add b to buf`, `set <kind> at i of buf
    /// to n`), so the bytes are changed in place when nothing else holds
    /// them; it is taken only once nothing can fail, so that a failure
    /// leaves it to be dropped as before.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn t_bytes_kernel(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        f: KFn,
        dst: Reg,
        a: &[Reg],
    ) -> Result<(), Halt> {
        use crate::runtime::bytes::{self as b, IntKind};
        use crate::value::Bytes;
        let out = fl.at(fr, dst);
        let fail = |e: String| Err(Halt::Error(e));
        // `add b to buf` (`BytesConcat`) and `set <kind> at i of buf to n`
        // (`SetIntAt`) are given `buf` (ownership, `own::effects`): taken
        // here, and changed in place when held once; dropped when they
        // fail, as an instruction drops what it was given.
        // SAFETY: given to the instruction: the flow drops it no more.
        let first =
            |fl: &Flow| -> Bytes { unsafe { std::ptr::read(fl.at(fr, a[0]) as *const Bytes) } };
        // SAFETY (all below): the TIR is verified: each value is of the type
        // `kernel_result` takes, and `dst` is room for what it gives.
        unsafe {
            match f {
                KFn::BytesOfText => {
                    std::ptr::write(out as *mut Bytes, Bytes::of_text(fl.text(fr, a[0])));
                }
                KFn::BytesOfList => {
                    let l = block_of(fl.at(fr, a[0]));
                    let n = list_len(l);
                    let items = (0..n).map(|k| (l.add(24 + k * 8) as *const i64).read());
                    match b::of_list(items) {
                        Ok(x) => std::ptr::write(out as *mut Bytes, x),
                        Err(e) => return fail(e),
                    }
                }
                KFn::BytesText => {
                    let v = match fl.bytes(fr, a[0]).to_text() {
                        Some(t) => Value::Text(t),
                        None => Value::Missing,
                    };
                    self.t_adopt_made(prog, fl, fr, dst, &v)?;
                }
                KFn::BytesHex => {
                    let h = crate::value::hex_of(fl.bytes(fr, a[0]).as_slice());
                    std::ptr::write(out as *mut Text, Text::from(h));
                }
                KFn::Digest => {
                    std::ptr::write(out as *mut Bytes, b::digest(fl.bytes(fr, a[0]).as_slice()));
                }
                KFn::ByteAt => match b::byte_at(fl.bytes(fr, a[0]).as_slice(), fl.int(fr, a[1])) {
                    Ok(x) => fl.set_int(fr, dst, x),
                    Err(e) => return fail(e),
                },
                KFn::BytesPart => {
                    let x = b::part(fl.bytes(fr, a[0]), fl.int(fr, a[1]), fl.int(fr, a[2]));
                    std::ptr::write(out as *mut Bytes, x);
                }
                KFn::BytesConcat => {
                    let x = first(fl).concat_taken(fl.bytes(fr, a[1]));
                    std::ptr::write(out as *mut Bytes, x);
                }
                KFn::BytesStartsWith | KFn::BytesEndsWith | KFn::BytesContains => {
                    let (x, p) = (fl.bytes(fr, a[0]).as_slice(), fl.bytes(fr, a[1]).as_slice());
                    let v = match f {
                        KFn::BytesStartsWith => x.starts_with(p),
                        KFn::BytesEndsWith => x.ends_with(p),
                        _ => b::contains(x, p),
                    };
                    fl.set_bool(fr, dst, v);
                }
                KFn::BytesPosition => {
                    let (p, x) = (fl.bytes(fr, a[0]).as_slice(), fl.bytes(fr, a[1]).as_slice());
                    let v = match b::position(p, x, fl.int(fr, a[2])) {
                        Some(at) => Value::Int(at),
                        None => Value::Missing,
                    };
                    self.t_adopt_made(prog, fl, fr, dst, &v)?;
                }
                KFn::IntAt(k) => {
                    let k = IntKind::of_code(k).expect("a kind the TIR names");
                    match k.read(fl.bytes(fr, a[0]).as_slice(), fl.int(fr, a[1])) {
                        Ok(Value::Int(n)) => fl.set_int(fr, dst, n),
                        Ok(Value::Num(x)) => {
                            *out = crate::typed::layout::NUMBER_FRACTION;
                            (out.add(8) as *mut f64).write(x);
                        }
                        Ok(other) => unreachable!("a number: {other:?}"),
                        Err(e) => return fail(e),
                    }
                }
                KFn::IntBytes(k) => {
                    let k = IntKind::of_code(k).expect("a kind the TIR names");
                    let n = match k.float {
                        true => fl.number_value(fr, a[0]),
                        false => Value::Int(fl.int(fr, a[0])),
                    };
                    match k.bytes_of(&n) {
                        Ok(x) => std::ptr::write(out as *mut Bytes, x),
                        Err(e) => return fail(e),
                    }
                }
                KFn::Byte => match b::byte_bytes(fl.int(fr, a[0])) {
                    Ok(x) => std::ptr::write(out as *mut Bytes, x),
                    Err(e) => return fail(e),
                },
                KFn::SetIntAt(k) => {
                    let k = IntKind::of_code(k).expect("a kind the TIR names");
                    let n = match k.float {
                        true => fl.number_value(fr, a[2]),
                        false => Value::Int(fl.int(fr, a[2])),
                    };
                    let i = fl.int(fr, a[1]);
                    let raw = match k.to_write(fl.bytes(fr, a[0]).as_slice(), i, &n) {
                        Ok(raw) => raw,
                        Err(e) => {
                            drop(first(fl));
                            return fail(e);
                        }
                    };
                    let mut x = first(fl);
                    k.write(&mut x, i, &raw);
                    std::ptr::write(out as *mut Bytes, x);
                }
                _ => unreachable!("not a kernel function on bytes"),
            }
        }
        let _ = prog;
        Ok(())
    }

    /// Raw memory and calls to C (spec/system.md §14), each by its
    /// function of `runtime::raw`, on the integers (addresses) and values
    /// of the registers.
    pub(super) fn t_raw_kernel(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        code: u32,
        dst: Reg,
        a: &[Reg],
    ) -> Result<(), Halt> {
        use crate::runtime::raw::{self, Raw};
        let l = &prog.layouts;
        let out = fl.at(fr, dst);
        let fail = |e: String| Err(Halt::Error(e));
        let set_number = |x: f64| {
            // SAFETY: a number register.
            unsafe {
                *out = crate::typed::layout::NUMBER_FRACTION;
                (out.add(8) as *mut f64).write(x);
            }
        };
        let op = Raw::of_code(code).expect("an operation the TIR names");
        // SAFETY (all below): raw memory, as the program says (spec/system.md
        // §14.5); the TIR is verified, so each register is of the type
        // `kernel_result` takes.
        unsafe {
            match op {
                Raw::Load(k) => match raw::load(k, fl.int(fr, a[0])) {
                    Ok(Value::Int(n)) => fl.set_int(fr, dst, n),
                    Ok(Value::Num(x)) => set_number(x),
                    Ok(other) => unreachable!("a number: {other:?}"),
                    Err(e) => return fail(e),
                },
                Raw::Store(k) => {
                    let n = match k.float {
                        true => fl.number_value(fr, a[1]),
                        false => Value::Int(fl.int(fr, a[1])),
                    };
                    match raw::encode(k, &n) {
                        Ok(bytes) => raw::store(k, fl.int(fr, a[0]), &bytes),
                        Err(e) => return fail(e),
                    }
                }
                Raw::AtomicAdd(k) | Raw::AtomicSwap(k) => {
                    match raw::atomic(op, k, fl.int(fr, a[1]), fl.int(fr, a[0]), 0) {
                        Ok(n) => fl.set_int(fr, dst, n),
                        Err(e) => return fail(e),
                    }
                }
                Raw::AtomicExchange(k) => {
                    let (at, x, y) = (fl.int(fr, a[0]), fl.int(fr, a[1]), fl.int(fr, a[2]));
                    match raw::atomic(op, k, at, x, y) {
                        Ok(n) => fl.set_bool(fr, dst, n == 1),
                        Err(e) => return fail(e),
                    }
                }
                Raw::Fence => raw::fence(),
                Raw::Allocate => match raw::allocate(fl.int(fr, a[0]), fl.int(fr, a[1])) {
                    Ok(n) => fl.set_int(fr, dst, n),
                    Err(e) => return fail(e),
                },
                Raw::Free => raw::free(fl.int(fr, a[0])),
                Raw::Copy => {
                    let (n, x, y) = (fl.int(fr, a[0]), fl.int(fr, a[1]), fl.int(fr, a[2]));
                    if let Err(e) = raw::copy(n, x, y) {
                        return fail(e);
                    }
                }
                Raw::AddressOf => {
                    let at = match l.get(fl.ty(a[0])).kind {
                        Kind::Text => fl.text(fr, a[0]).as_str().as_ptr(),
                        _ => fl.bytes(fr, a[0]).as_slice().as_ptr(),
                    };
                    fl.set_int(fr, dst, at as usize as i64);
                }
                Raw::BytesAt => match raw::bytes_at(fl.int(fr, a[0]), fl.int(fr, a[1])) {
                    Ok(b) => std::ptr::write(out as *mut crate::value::Bytes, b),
                    Err(e) => return fail(e),
                },
                Raw::Keep => {}
                Raw::RecordLoad(_) | Raw::RecordStore | Raw::Foreign(_) => {
                    let args: Vec<Value> = a
                        .iter()
                        .map(|r| l.to_dyn_in(fl.ty(*r), fl.at(fr, *r), Some(&mut self.tvm.cx)))
                        .collect();
                    let v = match op {
                        Raw::RecordLoad(_) => raw::dyn_record(false, &args),
                        Raw::RecordStore => raw::dyn_record(true, &args),
                        _ => match raw::Signature::read(fl.text(fr, a[0]).as_str()) {
                            Some(sig) => raw::call_foreign(&sig, &args[1..]),
                            None => Err("a foreign flow without its signature".into()),
                        },
                    };
                    match v {
                        Ok(Value::Missing) => {}
                        Ok(v) => self.t_adopt_made(prog, fl, fr, dst, &v)?,
                        Err(e) => return fail(e),
                    }
                }
            }
        }
        Ok(())
    }

    /// `dst = f(lists[args])`: the values are lent; what it gives is new.
    #[inline]
    pub(super) fn t_kernel(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        f: KFn,
        dst: Reg,
        args: u32,
    ) -> Result<(), Halt> {
        self.t_kernel_on(prog, fl, fr, f, dst, &fl.lists()[args as usize])
    }

    /// `dst = f(a)`, the registers `a` given as they are: what machine
    /// code calls without the flow's TIR (spec/typed.md §6.51).
    pub(super) fn t_kernel_on(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        f: KFn,
        dst: Reg,
        a: &[Reg],
    ) -> Result<(), Halt> {
        let l = &prog.layouts;
        let out = fl.at(fr, dst);
        // SAFETY (all below): the TIR is verified: each value is of the type
        // `kernel_result` takes, and `dst` is room for what it gives.
        unsafe {
            match f {
                KFn::BytesOfText
                | KFn::BytesOfList
                | KFn::BytesText
                | KFn::BytesHex
                | KFn::Digest
                | KFn::ByteAt
                | KFn::BytesPart
                | KFn::BytesConcat
                | KFn::BytesStartsWith
                | KFn::BytesEndsWith
                | KFn::BytesContains
                | KFn::BytesPosition
                | KFn::IntAt(_)
                | KFn::IntBytes(_)
                | KFn::Byte
                | KFn::SetIntAt(_) => return self.t_bytes_kernel(prog, fl, fr, f, dst, a),
                KFn::Raw(code) => return self.t_raw_kernel(prog, fl, fr, code, dst, a),
                KFn::Concat => {
                    let mut t = fl.text(fr, a[0]).clone();
                    t.push_str(fl.text(fr, a[1]).as_str());
                    std::ptr::write(out as *mut Text, t);
                }
                // The kernel functions written in prom (spec/system.md
                // §14.4), as native code calls them.
                KFn::StartsWith | KFn::EndsWith | KFn::Contains => {
                    let (x, y) = (fl.text(fr, a[0]), fl.text(fr, a[1]));
                    let how = match f {
                        KFn::StartsWith => 0,
                        KFn::EndsWith => 1,
                        _ => 2,
                    };
                    let v = (crate::runtime::kfns::kernel().text_test)(x, y, how);
                    fl.set_bool(fr, dst, v != 0);
                }
                KFn::IsLetter | KFn::IsNumeric | KFn::IsMark => {
                    let t = match f {
                        KFn::IsLetter => TextFn::IsLetter,
                        KFn::IsNumeric => TextFn::IsNumeric,
                        _ => TextFn::IsMark,
                    };
                    fl.set_bool(fr, dst, char_test(t, fl.text(fr, a[0])));
                }
                KFn::PartText => {
                    let t = fl.text(fr, a[0]);
                    let (skip, take) = part_range(fl.int(fr, a[1]), fl.int(fr, a[2]));
                    let part = t.chars_range(skip, skip.saturating_add(take));
                    std::ptr::write(out as *mut Text, part);
                }
                KFn::TextOf => {
                    let x = a[0];
                    let t = match l.get(fl.ty(x)).kind {
                        Kind::Integer => {
                            (crate::runtime::kfns::kernel().text_of_int)(
                                out as *mut Text,
                                fl.int(fr, x),
                            );
                            return Ok(());
                        }
                        Kind::Text => fl.text(fr, x).clone(),
                        _ => {
                            let v = l.to_dyn(fl.ty(x), fl.at(fr, x));
                            match text_builtin("text_of", TextFn::TextOf, &[&v])? {
                                Value::Text(t) => t,
                                other => unreachable!("text_of gives text: {other:?}"),
                            }
                        }
                    };
                    std::ptr::write(out as *mut Text, t);
                }
                // Most texts are ASCII, which normalizing or decomposing
                // leaves as they are (as today's `normalize` gives a text
                // already in NFC, and `decomposed` one already in NFD).
                KFn::Normalize | KFn::Decompose if fl.text(fr, a[0]).as_str().is_ascii() => {
                    std::ptr::write(out as *mut Text, fl.text(fr, a[0]).clone());
                }
                // `split`, `lines`, `trim` and `join` on typed texts: what
                // `text_builtin` does on `Value`s, without them.
                KFn::Split if !fl.text(fr, a[1]).is_empty() => {
                    let (t, sep) = (fl.text(fr, a[0]), fl.text(fr, a[1]));
                    wr_ptr(out, split_block(t, sep));
                }
                KFn::Lines => {
                    let t = fl.text(fr, a[0]);
                    wr_ptr(out, lines_block(t));
                }
                KFn::Trim => {
                    let t = fl.text(fr, a[0]);
                    let trimmed = t.pieces([t.trim()]).next().expect("one piece");
                    std::ptr::write(out as *mut Text, trimmed);
                }
                KFn::Join => {
                    let b = block_of(fl.at(fr, a[0]));
                    let items = (0..list_len(b))
                        .map(|k| (*(b.add(24 + k * 24) as *const Text)).as_str())
                        .collect::<Vec<&str>>();
                    let joined = items.join(fl.text(fr, a[1]).as_str());
                    std::ptr::write(out as *mut Text, Text::from(joined));
                }
                // `integer_of` of a typed text: what `number_of` gives when
                // it is a whole number, else `missing`.
                KFn::IntegerOf
                    if matches!(l.get(fl.ty(a[0])).kind, Kind::Text)
                        && matches!(
                            l.get(fl.ty(dst)).kind,
                            Kind::Optional {
                                niche: Niche::Flag { .. },
                                ..
                            }
                        ) =>
                {
                    let Kind::Optional {
                        niche: Niche::Flag { flag, at },
                        ..
                    } = l.get(fl.ty(dst)).kind
                    else {
                        unreachable!("an optional integer")
                    };
                    let shape = ((flag as u64) << 32) | at as u64;
                    let size = l.get(fl.ty(dst)).size as u64;
                    (crate::runtime::kfns::kernel().integer_of)(
                        out,
                        fl.text(fr, a[0]),
                        shape,
                        size,
                    );
                }
                KFn::CharacterOf
                | KFn::Lower
                | KFn::Upper
                | KFn::Split
                | KFn::NumberOf
                | KFn::IntegerOf
                | KFn::Normalize
                | KFn::Decompose => {
                    let name = match f {
                        KFn::CharacterOf => "character_of",
                        KFn::Lower => "lower",
                        KFn::Upper => "upper",
                        KFn::Split => "split",
                        KFn::NumberOf => "number_of",
                        KFn::IntegerOf => "integer_of",
                        KFn::Normalize => "normalize",
                        _ => "decompose",
                    };
                    let values: Vec<Value> = a
                        .iter()
                        .map(|&r| l.to_dyn(fl.ty(r), fl.at(fr, r)))
                        .collect();
                    let refs: Vec<&Value> = values.iter().collect();
                    let v = text_builtin(name, TextFn::of(name), &refs)?;
                    match (f, &v) {
                        // A list of texts made here: its block, at once.
                        (KFn::Split, Value::List(items)) => {
                            wr_ptr(out, text_list(items));
                        }
                        _ => self.t_adopt_made(prog, fl, fr, dst, &v)?,
                    }
                }
                // Character codes and positions (spec/system.md §3).
                KFn::CharacterCode => {
                    let t = fl.text(fr, a[0]);
                    match crate::runtime::character_code(t.as_str()) {
                        Some(code) => fl.set_int(fr, dst, code),
                        None => {
                            return Err(Halt::Error(says::not_one_character(t.char_len())));
                        }
                    }
                }
                KFn::CharacterCodes => {
                    let t = fl.text(fr, a[0]).as_str();
                    let n = t.chars().count();
                    let b = if n == 0 {
                        Layouts::empty_list_block()
                    } else {
                        let b = Layouts::new_block(24 + n * 8);
                        Layouts::set_list_len_cap(b, n, n);
                        for (k, c) in t.chars().enumerate() {
                            (b.add(24 + k * 8) as *mut i64).write(i64::from(c as u32));
                        }
                        b
                    };
                    wr_ptr(out, b);
                }
                KFn::Position => {
                    let (p, t) = (fl.text(fr, a[0]).as_str(), fl.text(fr, a[1]).as_str());
                    let v = match crate::runtime::position(p, t, fl.int(fr, a[2])) {
                        Some(at) => Value::Int(at),
                        None => Value::Missing,
                    };
                    self.t_adopt_made(prog, fl, fr, dst, &v)?;
                }
                // Integers as bits (spec/system.md §4).
                KFn::UnsignedText | KFn::Hex => {
                    let n = fl.int(fr, a[0]);
                    let t = match f {
                        KFn::Hex => crate::runtime::hex(n),
                        _ => crate::runtime::unsigned_text(n),
                    };
                    std::ptr::write(out as *mut Text, Text::from(t));
                }
                KFn::ReadFile => {
                    use crate::runtime::system::{Op, call};
                    let path = Value::Text(fl.text(fr, a[0]).clone());
                    let Value::Text(s) = call(self.p, Op::ReadFile, false, &[path])? else {
                        unreachable!("the text of a file")
                    };
                    std::ptr::write(out as *mut Text, s);
                }
                // The system layer (spec/system.md §6, §8): the value, or
                // with `try` its outcome, made in the register's layout.
                KFn::System(code) => {
                    use crate::runtime::system::{Op, call};
                    let (op, tried) = Op::of_code(code).expect("a system operation");
                    let args: Vec<Value> = a
                        .iter()
                        .map(|r| l.to_dyn_in(fl.ty(*r), fl.at(fr, *r), Some(&mut self.tvm.cx)))
                        .collect();
                    let v = call(self.p, op, tried, &args);
                    if crate::runtime::tasks::is_task_op(op) || op == Op::WaitFor {
                        self.trace.extend(crate::runtime::tasks::take_trace());
                    }
                    self.t_adopt_made(prog, fl, fr, dst, &v?)?;
                }
                KFn::OrStop => {
                    let v = l.to_dyn_in(fl.ty(a[0]), fl.at(fr, a[0]), Some(&mut self.tvm.cx));
                    let x = crate::runtime::system::or_stop(&v)?;
                    self.t_adopt_made(prog, fl, fr, dst, &x)?;
                }
                KFn::Characters => {
                    let chars = fl.text(fr, a[0]).characters();
                    wr_ptr(out, text_list(&chars));
                }
                KFn::First | KFn::Last => {
                    let Kind::List { item } = l.get(fl.ty(a[0])).kind else {
                        unreachable!("a list")
                    };
                    let b = block_of(fl.at(fr, a[0]));
                    let n = list_len(b);
                    if n == 0 {
                        let name = if f == KFn::First { "first" } else { "last" };
                        return Err(Halt::Error(says::empty_list(name)));
                    }
                    let k = if f == KFn::First { 0 } else { n - 1 };
                    let size = l.get(item).size;
                    l.copy(item, b.add(24 + k * size), out);
                }
                KFn::ListConcat => {
                    let Kind::List { item } = l.get(fl.ty(dst)).kind else {
                        unreachable!("a list")
                    };
                    let size = l.get(item).size;
                    let x = block_of(fl.at(fr, a[0]));
                    let y = block_of(fl.at(fr, a[1]));
                    let (n, m) = (list_len(x), list_len(y));
                    let b = if n + m == 0 {
                        Layouts::empty_list_block()
                    } else if m == 0 || n == 0 {
                        // One of them empty: the other one, shared (lists
                        // never change while held twice).
                        let one = if m == 0 { a[0] } else { a[1] };
                        l.dup_at(fl.ty(one), fl.at(fr, one));
                        block_of(fl.at(fr, one))
                    } else {
                        let b = Layouts::new_block(24 + (n + m) * size);
                        Layouts::set_list_len_cap(b, n + m, n + m);
                        for k in 0..n {
                            l.copy(item, x.add(24 + k * size), b.add(24 + k * size));
                        }
                        for k in 0..m {
                            l.copy(item, y.add(24 + k * size), b.add(24 + (n + k) * size));
                        }
                        b
                    };
                    wr_ptr(out, b);
                }
                // `set item i of xs to v`: `xs` given (`own::effects`),
                // changed in place when held once, then moved to `dst`.
                KFn::SetItem => {
                    let lp = fl.at(fr, a[0]) as *mut *mut u8;
                    super::set_item(l, fl.ty(a[0]), lp, fl.int(fr, a[1]), fl.at(fr, a[2]))?;
                    if out != lp as *mut u8 {
                        wr_ptr(out, lp.read());
                    }
                }
                KFn::PartList => {
                    let Kind::List { item } = l.get(fl.ty(dst)).kind else {
                        unreachable!("a list")
                    };
                    let size = l.get(item).size;
                    let x = block_of(fl.at(fr, a[0]));
                    let n = list_len(x);
                    let (skip, take) = part_range(fl.int(fr, a[1]), fl.int(fr, a[2]));
                    let from = skip.min(n);
                    let to = from.saturating_add(take).min(n);
                    let b = if to == from {
                        Layouts::empty_list_block()
                    } else {
                        let b = Layouts::new_block(24 + (to - from) * size);
                        Layouts::set_list_len_cap(b, to - from, to - from);
                        for k in from..to {
                            l.copy(item, x.add(24 + k * size), b.add(24 + (k - from) * size));
                        }
                        b
                    };
                    wr_ptr(out, b);
                }
                KFn::Keys
                    if matches!(
                        l.get(fl.ty(a[0])).kind,
                        Kind::Table {
                            keys: crate::types::Keys::Integer,
                            ..
                        }
                    ) =>
                {
                    let mut keys = Layouts::table_key_ints(block_of(fl.at(fr, a[0])));
                    keys.sort_unstable();
                    let b = if keys.is_empty() {
                        Layouts::empty_list_block()
                    } else {
                        let b = Layouts::new_block(24 + keys.len() * 8);
                        Layouts::set_list_len_cap(b, keys.len(), keys.len());
                        for (k, n) in keys.into_iter().enumerate() {
                            (b.add(24 + k * 8) as *mut i64).write(n);
                        }
                        b
                    };
                    wr_ptr(out, b);
                }
                KFn::Keys => {
                    let mut keys = Layouts::table_key_texts(block_of(fl.at(fr, a[0])));
                    keys.sort_by(|x, y| x.as_str().cmp(y.as_str()));
                    let b = if keys.is_empty() {
                        Layouts::empty_list_block()
                    } else {
                        let b = Layouts::new_block(24 + keys.len() * 24);
                        Layouts::set_list_len_cap(b, keys.len(), keys.len());
                        for (k, t) in keys.into_iter().enumerate() {
                            std::ptr::write(b.add(24 + k * 24) as *mut Text, t);
                        }
                        b
                    };
                    wr_ptr(out, b);
                }
                KFn::ListHas => {
                    let Kind::List { item } = l.get(fl.ty(a[0])).kind else {
                        unreachable!("a list")
                    };
                    let size = l.get(item).size;
                    let b = block_of(fl.at(fr, a[0]));
                    let v = fl.at(fr, a[1]);
                    let found = match l.get(item).kind {
                        // Texts (most lists looked into) compared as texts.
                        Kind::Text => {
                            let v = &*(v as *const Text);
                            (0..list_len(b)).any(|k| (*(b.add(24 + k * 24) as *const Text)).same(v))
                        }
                        _ => (0..list_len(b))
                            .any(|k| l.compare(item, b.add(24 + k * size), v, false)),
                    };
                    fl.set_bool(fr, dst, found);
                }
                KFn::Sum(field) => {
                    let Kind::List { item } = l.get(fl.ty(a[0])).kind else {
                        unreachable!("a list")
                    };
                    let (body, boxed) = record_of(l, item);
                    let fd = &body.fields[field as usize];
                    let size = l.get(item).size;
                    let b = block_of(fl.at(fr, a[0]));
                    let mut total = Value::Int(0);
                    for k in 0..list_len(b) {
                        let base = body_at(boxed, b.add(24 + k * size));
                        let v = l.to_dyn(fd.ty, base.add(fd.offset));
                        total = arith(BinOp::Add, &total, &v)?;
                    }
                    self.t_adopt_made(prog, fl, fr, dst, &total)?;
                }
                // A list of integers or texts sorted as it is, without
                // `Value`s: the same order as `sort` (integers by value,
                // texts by their bytes), which is total on these, so one
                // equal item cannot be told from another and a sort that is
                // not stable gives the same list.
                KFn::Sort if fl.ty(a[0]) == fl.ty(dst) && sorts_typed(l, fl.ty(a[0])) => {
                    let b = block_of(fl.at(fr, a[0]));
                    wr_ptr(out, sorted_block(l, fl.ty(a[0]), b));
                }
                KFn::Sort | KFn::SortBy(_) => {
                    let field = match f {
                        KFn::SortBy(k) => {
                            let Kind::List { item } = l.get(fl.ty(a[0])).kind else {
                                unreachable!("a list")
                            };
                            let (body, _) = record_of(l, item);
                            Some(body.fields[k as usize].name.as_str())
                        }
                        _ => None,
                    };
                    let Value::List(items) = l.to_dyn(fl.ty(a[0]), fl.at(fr, a[0])) else {
                        unreachable!("a list")
                    };
                    let sorted = Value::list(sort(&items, field)?);
                    self.t_adopt_made(prog, fl, fr, dst, &sorted)?;
                }
            }
        }
        Ok(())
    }
}

/// Whether `sort` of a list of type `t` is made by [`sorted_block`]: a list
/// of integers or of texts.
fn sorts_typed(l: &Layouts, t: TypeId) -> bool {
    let Kind::List { item } = l.get(t).kind else {
        return false;
    };
    matches!(l.get(item).kind, Kind::Integer | Kind::Text)
}

/// A new list of the items of the list block `b` (of type `t`, lent;
/// [`sorts_typed`]) in order, as its block.
///
/// # Safety
/// `b` is the block of a list of type `t`.
unsafe fn sorted_block(l: &Layouts, t: TypeId, b: *mut u8) -> *mut u8 {
    let Kind::List { item } = l.get(t).kind else {
        unreachable!("a list")
    };
    // SAFETY: as the caller promises; the new block has room for `n`
    // items, each written once before the slice of them is made.
    unsafe {
        let n = list_len(b);
        if n == 0 {
            return Layouts::empty_list_block();
        }
        let size = l.get(item).size;
        let nb = Layouts::new_block(24 + n * size);
        Layouts::set_list_len_cap(nb, n, n);
        match l.get(item).kind {
            Kind::Integer => {
                std::ptr::copy_nonoverlapping(b.add(24), nb.add(24), n * 8);
                std::slice::from_raw_parts_mut(nb.add(24) as *mut i64, n).sort_unstable();
            }
            _ => {
                for k in 0..n {
                    let x = (*(b.add(24 + k * 24) as *const Text)).clone();
                    std::ptr::write(nb.add(24 + k * 24) as *mut Text, x);
                }
                std::slice::from_raw_parts_mut(nb.add(24) as *mut Text, n)
                    .sort_unstable_by(|x, y| x.as_str().cmp(y.as_str()));
            }
        }
        nb
    }
}

/// A new list of the texts `items`, as its block.
fn texts_block(items: impl Iterator<Item = Text>) -> *mut u8 {
    texts_block_of(items.collect())
}

/// The block of the list `split(t, sep)` gives, `sep` not empty.
pub(super) fn split_block(t: &Text, sep: &Text) -> *mut u8 {
    // A separator of one character (most are) is looked for as one: the
    // same pieces, found sooner.
    match sep.as_str().as_bytes() {
        &[b] if b.is_ascii() => texts_block_split(t, b, false),
        _ => texts_block(t.pieces(t.split(sep.as_str()))),
    }
}

/// The block of the list `lines(t)` gives.
pub(super) fn lines_block(t: &Text) -> *mut u8 {
    texts_block_split(t, b'\n', true)
}

/// The list of `t` split at the bytes `sep` (`Text::split_byte`), each
/// piece written in the list's block as it is found.
fn texts_block_split(t: &Text, sep: u8, lines: bool) -> *mut u8 {
    if lines && t.is_empty() {
        return Layouts::empty_list_block();
    }
    let cap = t.split_byte_bound(sep);
    // SAFETY: a new list block with room for `cap` texts, each written
    // once, at most `cap` of them.
    unsafe {
        let b = Layouts::new_block(24 + cap * 24);
        let mut n = 0;
        t.split_byte_each(sep, lines, |piece| {
            assert!(n < cap, "no more pieces than separators and one");
            std::ptr::write(b.add(24 + n * 24) as *mut Text, piece);
            n += 1;
        });
        debug_assert!(n > 0, "a text not empty has a piece");
        Layouts::set_list_len_cap(b, n, cap);
        b
    }
}

/// [`texts_block`] of texts already in a `Vec`.
fn texts_block_of(items: Vec<Text>) -> *mut u8 {
    if items.is_empty() {
        return Layouts::empty_list_block();
    }
    // SAFETY: a new list block with room for `items.len()` texts, each
    // written once.
    unsafe {
        let b = Layouts::new_block(24 + items.len() * 24);
        Layouts::set_list_len_cap(b, items.len(), items.len());
        for (k, t) in items.into_iter().enumerate() {
            std::ptr::write(b.add(24 + k * 24) as *mut Text, t);
        }
        b
    }
}

/// A new list of texts holding `items` (each a `Value::Text`), as its
/// block: what `characters`, `lines` and `split` give.
fn text_list(items: &[Value]) -> *mut u8 {
    if items.is_empty() {
        return Layouts::empty_list_block();
    }
    // SAFETY: a new list block with room for `items.len()` texts, each
    // written once.
    unsafe {
        let b = Layouts::new_block(24 + items.len() * 24);
        Layouts::set_list_len_cap(b, items.len(), items.len());
        for (k, c) in items.iter().enumerate() {
            let Value::Text(c) = c else {
                unreachable!("a list of texts")
            };
            std::ptr::write(b.add(24 + k * 24) as *mut Text, c.clone());
        }
        b
    }
}

/// What `integer_of` gives for text `t` (`number_of`, then a whole number
/// only), without making a `Value`.
pub(crate) fn integer_of(t: &str) -> Option<i64> {
    // A sign and at most 18 digits (most numbers read): the number, which
    // fits; else as `number_of` reads it (`_`, `.`, more digits).
    let b = t.as_bytes();
    let digits = b.strip_prefix(b"-").unwrap_or(b);
    if !digits.is_empty() && digits.len() <= 18 && digits.iter().all(u8::is_ascii_digit) {
        let n = digits
            .iter()
            .fold(0i64, |n, d| n * 10 + i64::from(d - b'0'));
        return Some(if digits.len() < b.len() { -n } else { n });
    }
    match crate::runtime::number_of(t) {
        Some(Value::Int(n)) => Some(n),
        _ => None,
    }
}
