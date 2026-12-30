//! Small flows run in place (spec/typed.md §5.2, §4.8; T10).
//!
//! Before ownership, a `run` of a small flow ([`BUDGET`]) that runs no
//! other flow (once the flows it ran were put in place themselves), asks
//! nothing, has no `together`, nothing on `dyn` values and changes nothing
//! in place (`with`, `add`, `set t[k]`, `remove`: in the caller, which
//! holds the value too, it would be copied first) is replaced by the flow's
//! own blocks, in every flow but those with `together`. Its registers
//! become registers of the caller's frame; an input it never sets is read
//! where the value given is, the others are copied into; the register
//! every `finish` gives, when there is one, is the call's, else each
//! `finish` copies its value there; then it goes on after the call. A
//! [`Inst::Deep`] first fails as the call would where flows run too deep,
//! so that what a program does stays exactly what it did. Ownership (§4)
//! then works on the whole, as on any flow: a value given to the flow in
//! place and dead after is moved, a field read only is a view, and so on,
//! where the call had to copy and count.
//!
//! Where the call is the only one left in a loop of its caller (T22,
//! §6.23), a flow of up to [`LOOP_BUDGET`] instructions is put in place,
//! and so is one whose only change in place is `with` on records kept in
//! place (which makes a new value, never changes one another register
//! holds).
//!
//! The dynamic IR did the same (spec/ir.md §6); TIR did not until T10.

use super::*;
use std::collections::HashMap;

/// The most instructions a flow run in place may have.
const BUDGET: usize = 24;
/// The most instructions a flow run in place may have where it is the
/// only flow run in a loop of its caller (spec/typed.md §6.23): what the
/// call costs there is paid on every turn, and is most of the turn.
const LOOP_BUDGET: usize = 48;
/// No flow grows past this many instructions by putting others in place.
const MOST: usize = 4000;

/// What a flow may be put in place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fits {
    No,
    /// Anywhere it fits [`BUDGET`].
    Anywhere,
    /// Only as the one flow a loop runs: it makes records kept in place
    /// with `with` (a new value, machine words or bytes copied, never a
    /// change of one another register holds), which elsewhere gains too
    /// little for the code it adds.
    InLoops,
}

/// Whether each flow may be run in place where it is called, as `tirs` are
/// now: `fit[k]` says whether flow `k` is sound to run typed (the checker's
/// types hold in it, its inputs have distinct names).
fn can_inline(t: &Tir, fit: bool, layouts: &Layouts) -> Fits {
    can_inline_as(t, fit, layouts, false)
}

/// As [`can_inline`]; with `itself`, a flow that runs itself (and no other
/// flow) fits too, to be put in place in itself ([`inline_all`]).
fn can_inline_as(t: &Tir, fit: bool, layouts: &Layouts, itself: bool) -> Fits {
    if !fit || t.owned || t.reasons.contains_key(R_NEVER) {
        return Fits::No;
    }
    let mut n = 0;
    let mut with = false;
    for b in &t.blocks {
        n += b.code.len() + 1;
        for i in &b.code {
            if let Inst::With { src, .. } = *i {
                if !matches!(
                    layouts.get(t.ty(src)).kind,
                    Kind::Record { boxed: false, .. }
                ) {
                    return Fits::No;
                }
                with = true;
            }
            if let Inst::Call { call, .. } = *i
                && itself
            {
                let c = &t.calls[call as usize];
                if (c.module, c.decl) != (t.module, t.decl) || c.more != 0 {
                    return Fits::No;
                }
                continue;
            }
            if matches!(
                i,
                Inst::Call { .. }
                    | Inst::Ask { .. }
                    | Inst::Together { .. }
                    | Inst::Dyn { .. }
                    | Inst::ToDyn { .. }
                    | Inst::FromDyn { .. }
                    | Inst::Push { .. }
                    | Inst::Reserve { .. }
                    | Inst::TableSet { .. }
                    | Inst::TableRemove { .. }
            ) {
                return Fits::No;
            }
        }
        if matches!(b.end, Term::Yield { .. }) {
            return Fits::No;
        }
    }
    match n {
        _ if n <= BUDGET && !with => Fits::Anywhere,
        _ if n <= LOOP_BUDGET => Fits::InLoops,
        _ => Fits::No,
    }
}

/// For each block of `t` in a loop (on a path from itself back to itself),
/// the number of its loop: blocks of the same strongly connected component
/// (Tarjan's) have the same; `usize::MAX` for the others.
fn in_loops(t: &Tir) -> Vec<usize> {
    let n = t.blocks.len();
    let next = |b: usize| -> Vec<usize> {
        match t.blocks[b].end {
            Term::Jmp(to) => vec![to as usize],
            Term::Br { t: a, f, .. } => vec![a as usize, f as usize],
            Term::Switch { table, .. } => {
                let s = &t.switches[table as usize];
                s.cases
                    .iter()
                    .map(|(_, to)| *to as usize)
                    .chain([s.default as usize])
                    .collect()
            }
            _ => vec![],
        }
    };
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0; n];
    let mut on = vec![false; n];
    let mut stack: Vec<usize> = vec![];
    let mut out = vec![usize::MAX; n];
    let mut looped = vec![false; n];
    let mut count = 0;
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        // (block, its successors, the next of them to visit)
        let mut work: Vec<(usize, Vec<usize>, usize)> = vec![];
        index[root] = count;
        low[root] = count;
        count += 1;
        stack.push(root);
        on[root] = true;
        work.push((root, next(root), 0));
        while let Some((b, succ, k)) = work.last_mut() {
            let b = *b;
            if *k < succ.len() {
                let s = succ[*k];
                *k += 1;
                if s == b {
                    looped[b] = true;
                }
                if index[s] == usize::MAX {
                    index[s] = count;
                    low[s] = count;
                    count += 1;
                    stack.push(s);
                    on[s] = true;
                    let ns = next(s);
                    work.push((s, ns, 0));
                } else if on[s] {
                    low[b] = low[b].min(index[s]);
                }
                continue;
            }
            work.pop();
            if let Some((p, ..)) = work.last() {
                low[*p] = low[*p].min(low[b]);
            }
            if low[b] == index[b] {
                let mut comp = vec![];
                loop {
                    let w = stack.pop().expect("on the stack");
                    on[w] = false;
                    comp.push(w);
                    if w == b {
                        break;
                    }
                }
                if comp.len() > 1 || looped[b] {
                    for w in comp {
                        out[w] = b;
                    }
                }
            }
        }
    }
    out
}

fn size(t: &Tir) -> usize {
    t.blocks.iter().map(|b| b.code.len() + 1).sum()
}

/// Puts small flows in place in the flows that run them, over every flow
/// of a project (lowered, ownership not made yet). `fit[k]`: whether flow
/// `k` may be put in place at all.
pub(super) fn inline_all(tirs: &mut [Tir], fit: &[bool], layouts: &Layouts) {
    let by_decl: HashMap<(usize, usize), usize> = tirs
        .iter()
        .enumerate()
        .map(|(k, t)| ((t.module, t.decl), k))
        .collect();
    // Flows put in place in their callers first, so that a flow whose
    // callees are all put in place may then be put in place itself.
    loop {
        let ok: Vec<Fits> = tirs
            .iter()
            .zip(fit)
            .map(|(t, &f)| can_inline(t, f, layouts))
            .collect();
        let mut changed = false;
        for k in 0..tirs.len() {
            // Not in a flow with `together`: its branches are regions the
            // ownership pass and the engines tell apart by their blocks.
            let together = tirs[k]
                .blocks
                .iter()
                .any(|b| b.code.iter().any(|i| matches!(i, Inst::Together { .. })));
            if together {
                continue;
            }
            let wanted = tirs[k].calls.iter().any(|c| {
                by_decl
                    .get(&(c.module, c.decl))
                    .is_some_and(|&g| g != k && ok[g] != Fits::No)
            });
            if !wanted {
                continue;
            }
            // The callees as they are now (a flow is never its own callee
            // here: one put in place runs no flow).
            let mut callees: HashMap<usize, (Tir, Fits)> = HashMap::new();
            for c in &tirs[k].calls {
                if let Some(&g) = by_decl.get(&(c.module, c.decl))
                    && g != k
                    && ok[g] != Fits::No
                {
                    callees.entry(g).or_insert_with(|| (tirs[g].clone(), ok[g]));
                }
            }
            let t = &mut tirs[k];
            if inline_into(t, layouts, &|c: &CallInfo| {
                by_decl
                    .get(&(c.module, c.decl))
                    .and_then(|g| callees.get(g))
                    .map(|(t, f)| (t, *f))
            }) {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // A small flow that runs itself, and no other flow, is put in place in
    // itself once (T24, spec/typed.md §6.24): each of its runs of itself
    // becomes its own code, whose runs of itself are made one level below
    // the flow's (`CallInfo::more`), as is where they fail too deep. About
    // half the calls of a flow that runs itself twice (`fib`) go.
    for k in 0..tirs.len() {
        let t = &tirs[k];
        let itself = |c: &CallInfo| (c.module, c.decl) == (t.module, t.decl) && c.more == 0;
        if !t.calls.iter().any(itself)
            || t.blocks
                .iter()
                .any(|b| b.code.iter().any(|i| matches!(i, Inst::Together { .. })))
            || can_inline_as(t, fit[k], layouts, true) != Fits::Anywhere
        {
            continue;
        }
        let c = t.clone();
        let (module, decl) = (c.module, c.decl);
        inline_into(&mut tirs[k], layouts, &|ci: &CallInfo| {
            ((ci.module, ci.decl) == (module, decl) && ci.more == 0).then_some((&c, Fits::Anywhere))
        });
    }
}

/// Puts in place, in `t`, each call whose flow `callee` gives; whether it
/// put any.
fn inline_into<'c>(
    t: &mut Tir,
    layouts: &Layouts,
    callee: &dyn Fn(&CallInfo) -> Option<(&'c Tir, Fits)>,
) -> bool {
    let mut any = false;
    // The loop of each block, and how many calls each loop makes: looked
    // for only when a flow run may be put in place in loops alone.
    let wanted = t
        .calls
        .iter()
        .any(|c| callee(c).is_some_and(|(_, f)| f == Fits::InLoops));
    let mut looped = match wanted {
        true => in_loops(t),
        false => vec![usize::MAX; t.blocks.len()],
    };
    let mut calls: HashMap<usize, usize> = HashMap::new();
    for (b, block) in t.blocks.iter().enumerate() {
        if looped[b] != usize::MAX {
            let n = block
                .code
                .iter()
                .filter(|i| matches!(i, Inst::Call { .. }))
                .count();
            *calls.entry(looped[b]).or_default() += n;
        }
    }
    let mut b = 0;
    while b < t.blocks.len() {
        let mut k = 0;
        while k < t.blocks[b].code.len() {
            let only = looped[b] != usize::MAX && calls.get(&looped[b]) == Some(&1);
            if let Inst::Call { dst, call } = t.blocks[b].code[k]
                && let Some((c, fits)) = callee(&t.calls[call as usize])
                && (fits == Fits::Anywhere || only)
                && size(t) + size(c) <= MOST
                && t.ty(dst) == c.gives
            {
                put_in_place(t, layouts, (b, k), dst, call, c);
                // The flow's blocks and the rest of `b` are where `b` was
                // (and in its loop, one call fewer).
                if let Some(n) = calls.get_mut(&looped[b]) {
                    *n -= 1;
                }
                looped.resize(t.blocks.len(), looped[b]);
                any = true;
                // The rest of the block is now a block of its own.
                break;
            }
            k += 1;
        }
        b += 1;
    }
    any
}

/// Replaces instruction `k` of block `b` of `t`, a call (`dst`, `call`) of
/// flow `c`, by `c`'s blocks.
fn put_in_place(
    t: &mut Tir,
    layouts: &Layouts,
    (b, k): (usize, usize),
    dst: Reg,
    call: u32,
    c: &Tir,
) {
    let args = t.calls[call as usize].args.clone();
    // The flow in place runs one level below the call (and the call may be
    // made below the flow's own level itself): what it runs, and where it
    // fails too deep, are that much deeper.
    let at_call = t.calls[call as usize].more;
    let more = at_call + 1;
    // An input the flow never sets is read where the value given is (the
    // flow in place cannot set the caller's registers): no copy of it.
    let mut set = vec![false; c.regs.len()];
    for cb in &c.blocks {
        for i in &cb.code {
            if let Some(d) = super::regs::dst_of(i) {
                set[d as usize] = true;
            }
            if let Inst::Push { list: d, .. }
            | Inst::Reserve { list: d, .. }
            | Inst::TableSet { table: d, .. }
            | Inst::TableRemove { table: d, .. } = *i
            {
                set[d as usize] = true;
            }
        }
    }
    let given: HashMap<Reg, Reg> = c
        .inputs
        .iter()
        .zip(args.iter())
        .filter(|(r, _)| !set[**r as usize])
        .map(|(&r, &a)| (r, a))
        .collect();
    // What the flow gives: when every `finish` gives one register (not an
    // input), that register is the call's, so that the value is made
    // where it is wanted (a copy would be a view of it, kept alive as long).
    let mut gives: Vec<Reg> = c
        .blocks
        .iter()
        .filter_map(|cb| match cb.end {
            Term::Ret { src } => Some(src),
            _ => None,
        })
        .collect();
    gives.sort_unstable();
    gives.dedup();
    let renamed = match gives[..] {
        [r] if !c.inputs.contains(&r) => Some(r),
        _ => None,
    };
    // Registers: `c`'s others, after `t`'s, in a part of the frame of
    // their own.
    let mut map: Vec<Reg> = vec![Reg::MAX; c.regs.len()];
    for (&r, &a) in &given {
        map[r as usize] = a;
    }
    if let Some(r) = renamed {
        map[r as usize] = dst;
    }
    let mut at = t.frame.next_multiple_of(8);
    for (r, info) in c.regs.iter().enumerate() {
        if map[r] != Reg::MAX {
            continue;
        }
        map[r] = t.regs.len() as Reg;
        let mut info = info.clone();
        info.at = at;
        at += (layouts.get(info.ty).size as u32).div_ceil(8) * 8;
        if info.role == Role::Input {
            info.role = Role::Var;
        }
        t.regs.push(info);
    }
    t.frame = at;
    let reg = |r: Reg| map[r as usize];
    // Tables.
    let k0 = t.consts.len() as u32;
    t.consts.extend(c.consts.iter().cloned());
    let t0 = t.texts.len() as u32;
    t.texts.extend(c.texts.iter().cloned());
    let l0 = t.lists.len() as u32;
    t.lists.extend(
        c.lists
            .iter()
            .map(|l| l.iter().map(|&r| reg(r)).collect::<Box<[Reg]>>()),
    );
    let rec0 = t.records.len() as u32;
    t.records.extend(c.records.iter().map(|ri| RecordInfo {
        option: ri.option,
        values: ri.values.iter().map(|v| v.map(reg)).collect(),
    }));
    let c0 = t.calls.len() as u32;
    t.calls.extend(c.calls.iter().map(|ci| CallInfo {
        args: ci.args.iter().map(|&r| reg(r)).collect(),
        more: ci.more + more,
        ..ci.clone()
    }));
    let b0 = t.blocks.len() as u32;
    let s0 = t.switches.len() as u32;
    t.switches.extend(c.switches.iter().map(|s| SwitchInfo {
        cases: s.cases.iter().map(|(x, to)| (x.clone(), to + b0)).collect(),
        default: s.default + b0,
    }));
    for (why, n) in &c.reasons {
        *t.reasons.entry(why).or_default() += n;
    }
    // The block after the call: the rest of `b`.
    let cont = b0 + c.blocks.len() as u32;
    let rest: Vec<Inst> = t.blocks[b].code.split_off(k + 1);
    t.blocks[b].code.pop();
    let end = std::mem::replace(&mut t.blocks[b].end, Term::Jmp(b0));
    // The call, as it starts: too deep fails, then the values given.
    t.blocks[b].code.push(Inst::Deep { more: at_call });
    for (j, &a) in args.iter().enumerate() {
        if !given.contains_key(&c.inputs[j]) {
            t.blocks[b].code.push(Inst::Copy {
                dst: reg(c.inputs[j]),
                src: a,
            });
        }
    }
    // `c`'s blocks.
    for cb in &c.blocks {
        let mut code: Vec<Inst> = cb
            .code
            .iter()
            .map(|i| {
                let mut i = *i;
                super::regs::inst_regs(&mut i, &mut |r| *r = reg(*r));
                match &mut i {
                    Inst::Const { k, .. } => *k += k0,
                    Inst::Kernel { args, .. } | Inst::List { items: args, .. } => *args += l0,
                    Inst::Record { rec, .. } => *rec += rec0,
                    Inst::Narrow { why, .. } if *why != 0 => *why += t0,
                    Inst::Tick { msg, .. } => *msg += t0,
                    Inst::TableSet { name, .. } => *name += t0,
                    Inst::Call { call, .. } => *call += c0,
                    Inst::Deep { more: m } => *m += more,
                    _ => {}
                }
                i
            })
            .collect();
        let end = match cb.end {
            Term::Jmp(to) => Term::Jmp(to + b0),
            Term::Br { cond, t: to, f } => Term::Br {
                cond: reg(cond),
                t: to + b0,
                f: f + b0,
            },
            Term::Switch { src, table } => Term::Switch {
                src: reg(src),
                table: table + s0,
            },
            Term::Ret { src } => {
                if reg(src) != dst {
                    code.push(Inst::Copy { dst, src: reg(src) });
                }
                Term::Jmp(cont)
            }
            Term::Stop { src } => Term::Stop { src: reg(src) },
            Term::Fail { msg } => Term::Fail { msg: msg + t0 },
            Term::NoMatch { src } => Term::NoMatch { src: reg(src) },
            Term::Yield { .. } => unreachable!("no `together` in a flow put in place"),
        };
        t.blocks.push(Block {
            code,
            end,
            unwind: vec![],
        });
    }
    t.blocks.push(Block {
        code: rest,
        end,
        unwind: vec![],
    });
}
