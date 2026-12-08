//! Where a flow's hottest loop falls (spec/typed.md §6.27).
//!
//! Cranelift does not align the heads of loops, and on some machines (an
//! Apple M1, for one) a loop runs up to 8% faster or slower for where its
//! head falls in a line of the cache, its instructions the same. Each
//! flow's code starts on a line of the cache (§6.24); [`entry`] finds the
//! loop a flow most likely spends its time in from the blocks of its
//! machine code and the jumps between them (Cranelift's
//! `machine_code_cfg_info`), and gives how many bytes to put before the
//! code so that the head of that loop starts a line. The bytes before the
//! entry are never run: they hold instructions that trap.

/// A loop of a flow's machine code: the offset of its head, and how many
/// loops it is in (1 for a loop in no other).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Loop {
    pub head: u32,
    pub depth: u32,
    /// How many of the code's blocks it holds.
    pub blocks: u32,
}

/// The loops of the code whose blocks start at `starts` (in order, the
/// first at 0) with jumps `edges` (from the start of a block to the start
/// of another): the natural loops of its graph, one per head, the head of
/// each dominating the block that jumps back to it.
pub(crate) fn loops(starts: &[u32], edges: &[(u32, u32)]) -> Vec<Loop> {
    let n = starts.len();
    if n == 0 || starts[0] != 0 {
        return vec![];
    }
    let index = |at: u32| starts.binary_search(&at).ok();
    let mut succs: Vec<Vec<usize>> = vec![vec![]; n];
    let mut preds: Vec<Vec<usize>> = vec![vec![]; n];
    for &(from, to) in edges {
        let (Some(f), Some(t)) = (index(from), index(to)) else {
            return vec![];
        };
        succs[f].push(t);
        preds[t].push(f);
    }
    // Reverse postorder from the entry.
    let mut order = Vec::with_capacity(n);
    let mut seen = vec![false; n];
    let mut stack = vec![(0usize, 0usize)];
    seen[0] = true;
    while let Some(&mut (b, ref mut i)) = stack.last_mut() {
        if let Some(&s) = succs[b].get(*i) {
            *i += 1;
            if !seen[s] {
                seen[s] = true;
                stack.push((s, 0));
            }
        } else {
            order.push(b);
            stack.pop();
        }
    }
    order.reverse();
    let mut rpo = vec![usize::MAX; n];
    for (i, &b) in order.iter().enumerate() {
        rpo[b] = i;
    }
    // Immediate dominators (Cooper, Harvey and Kennedy).
    let mut idom = vec![usize::MAX; n];
    idom[0] = 0;
    let mut changed = true;
    while changed {
        changed = false;
        for &b in order.iter().skip(1) {
            let mut new = usize::MAX;
            for &p in &preds[b] {
                if idom[p] == usize::MAX {
                    continue;
                }
                new = if new == usize::MAX {
                    p
                } else {
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while rpo[x] > rpo[y] {
                            x = idom[x];
                        }
                        while rpo[y] > rpo[x] {
                            y = idom[y];
                        }
                    }
                    x
                };
            }
            if new != usize::MAX && idom[b] != new {
                idom[b] = new;
                changed = true;
            }
        }
    }
    let dominates = |h: usize, mut b: usize| loop {
        if b == h {
            return true;
        }
        if b == 0 || idom[b] == usize::MAX {
            return false;
        }
        b = idom[b];
    };
    // Each head's body: the blocks that reach a block jumping back to it
    // without going through it.
    let mut bodies: Vec<(usize, Vec<bool>)> = vec![];
    for (h, ps) in preds.iter().enumerate() {
        if !seen[h] {
            continue;
        }
        let back: Vec<usize> = ps
            .iter()
            .copied()
            .filter(|&p| seen[p] && dominates(h, p))
            .collect();
        if back.is_empty() {
            continue;
        }
        let mut body = vec![false; n];
        body[h] = true;
        let mut work = back;
        while let Some(b) = work.pop() {
            if !body[b] {
                body[b] = true;
                work.extend(preds[b].iter().copied().filter(|&p| seen[p]));
            }
        }
        bodies.push((h, body));
    }
    bodies
        .iter()
        .map(|(h, body)| Loop {
            head: starts[*h],
            depth: bodies.iter().filter(|(_, other)| other[*h]).count() as u32,
            blocks: body.iter().filter(|&&x| x).count() as u32,
        })
        .collect()
}

/// The blocks and jumps of aarch64 machine code `code`, read from its
/// branches: the start of each block (in order, the first at 0), and each
/// jump from the start of a block to the start of another. (Cranelift's
/// `machine_code_cfg_info` gives the jumps of the wrong blocks once some
/// are cold.) A branch through a register (`br`, a jump table) gives no
/// jump: the blocks it jumps to are taken as not reached, and the loops
/// through them not found.
pub(crate) fn aarch64_blocks(code: &[u8]) -> (Vec<u32>, Vec<(u32, u32)>) {
    let n = (code.len() / 4) as u32;
    let word = |i: u32| {
        let at = 4 * i as usize;
        u32::from_le_bytes([code[at], code[at + 1], code[at + 2], code[at + 3]])
    };
    // What instruction `i` does to the flow: its target (an instruction),
    // and whether it goes on to the next one.
    let flow = |i: u32| -> Option<(Option<u32>, bool)> {
        let w = word(i);
        let to = |imm: u32, bits: u32| {
            let shift = 32 - bits;
            let off = ((imm << shift) as i32) >> shift;
            let t = i64::from(i) + i64::from(off);
            (0..i64::from(n)).contains(&t).then_some(t as u32)
        };
        if w & 0xFC00_0000 == 0x1400_0000 {
            // b
            Some((to(w & 0x03FF_FFFF, 26), false))
        } else if w & 0xFF00_0010 == 0x5400_0000 {
            // b.cond
            Some((to((w >> 5) & 0x7_FFFF, 19), true))
        } else if w & 0x7E00_0000 == 0x3400_0000 {
            // cbz, cbnz
            Some((to((w >> 5) & 0x7_FFFF, 19), true))
        } else if w & 0x7E00_0000 == 0x3600_0000 {
            // tbz, tbnz
            Some((to((w >> 5) & 0x3FFF, 14), true))
        } else if w & 0xFE00_0000 == 0xD600_0000 && w & 0x00E0_0000 != 0x0020_0000 {
            // br, ret, eret (not blr: a call goes on)
            Some((None, false))
        } else if w & 0xFFE0_001F == 0xD420_0000 || w & 0xFFFF_0000 == 0 {
            // brk, udf: a trap
            Some((None, false))
        } else {
            None
        }
    };
    let mut leader = vec![false; n as usize + 1];
    if n > 0 {
        leader[0] = true;
    }
    for i in 0..n {
        if let Some((to, _)) = flow(i) {
            leader[i as usize + 1] = true;
            if let Some(t) = to {
                leader[t as usize] = true;
            }
        }
    }
    let starts: Vec<u32> = (0..n).filter(|&i| leader[i as usize]).collect();
    let mut edges = vec![];
    for (k, &s) in starts.iter().enumerate() {
        let end = starts.get(k + 1).copied().unwrap_or(n);
        let last = end - 1;
        match flow(last) {
            Some((to, on)) => {
                edges.extend(to.map(|t| (s, t)));
                if on && end < n {
                    edges.push((s, end));
                }
            }
            None if end < n => edges.push((s, end)),
            None => {}
        }
    }
    let bytes = |x: u32| 4 * x;
    (
        starts.into_iter().map(bytes).collect(),
        edges
            .into_iter()
            .map(|(f, t)| (bytes(f), bytes(t)))
            .collect(),
    )
}

/// The loop to align: the one in the most loops, then the one of the
/// fewest blocks, then the first.
pub(crate) fn hottest(loops: &[Loop]) -> Option<Loop> {
    loops
        .iter()
        .copied()
        .min_by_key(|l| (std::cmp::Reverse(l.depth), l.blocks, l.head))
}

/// The loop to align in code whose loops' copies that check less come
/// before the others, those being cold (spec/typed.md §6.45): the one in
/// the most loops, then the first.
pub(crate) fn hottest_first(loops: &[Loop]) -> Option<Loop> {
    loops
        .iter()
        .copied()
        .min_by_key(|l| (std::cmp::Reverse(l.depth), l.head))
}

/// How many bytes to put before code whose hottest loop's head is at
/// `head`, for the head to start a line of `line` bytes.
pub(crate) fn padding(head: u32, line: u32) -> u32 {
    (line - head % line) % line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loops_and_their_depths() {
        // 0 -> 10 -> 20 -> 30 -> 20 (inner), 30 -> 40 -> 10 (outer),
        // 40 -> 50 (out); 60 cold, from 20, back to 30: not a loop.
        let starts = [0, 10, 20, 30, 40, 50, 60];
        let edges = [
            (0, 10),
            (10, 20),
            (20, 30),
            (20, 60),
            (30, 20),
            (30, 40),
            (40, 10),
            (40, 50),
            (60, 30),
        ];
        let mut ls = loops(&starts, &edges);
        ls.sort_by_key(|l| l.head);
        assert_eq!(
            ls,
            vec![
                Loop {
                    head: 10,
                    depth: 1,
                    blocks: 5
                },
                Loop {
                    head: 20,
                    depth: 2,
                    blocks: 3
                },
            ]
        );
        assert_eq!(hottest(&ls).map(|l| l.head), Some(20));
        // A jump back to a block that does not dominate where it comes
        // from: no loop.
        assert!(loops(&[0, 4, 8], &[(0, 4), (0, 8), (8, 4)]).is_empty());
        assert!(loops(&[], &[]).is_empty());
        assert_eq!(padding(0x44, 64), 60);
        assert_eq!(padding(0x40, 64), 0);
    }

    #[test]
    fn aarch64_branches_read() {
        let code: Vec<u32> = vec![
            0xd2800008, // 0: mov x8, #0
            0x91000508, // 4: add x8, x8, #1
            0xf100291f, // 8: cmp x8, #10
            0x54ffffcb, // c: b.lt 4
            0xb4000048, // 10: cbz x8, 18
            0xd65f03c0, // 14: ret
            0x17fffffa, // 18: b 0 (back to the start)
        ];
        let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
        let (starts, mut edges) = aarch64_blocks(&bytes);
        edges.sort();
        assert_eq!(starts, vec![0, 4, 0x10, 0x14, 0x18]);
        assert_eq!(
            edges,
            vec![
                (0, 4),
                (4, 4),
                (4, 0x10),
                (0x10, 0x14),
                (0x10, 0x18),
                (0x18, 0)
            ]
        );
        let mut ls = loops(&starts, &edges);
        ls.sort_by_key(|l| l.head);
        assert_eq!(
            ls.iter().map(|l| (l.head, l.depth)).collect::<Vec<_>>(),
            vec![(0, 1), (4, 2)]
        );
    }
}
