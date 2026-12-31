//! The typed engine against the dynamic one (spec/typed.md §6.5): each
//! typed instruction, run in a flow of its own on values made from the
//! flow's input types (`typed::values::Gen`: integers at their extremes,
//! numbers whole and not, short, long and non-ASCII texts, optional fields
//! left out and `missing`, extra fields, ...), gives what the virtual
//! machine gives, failures and their messages included; every run ends
//! with no block left (in debug builds).

use super::*;
use crate::project::{Project, from_memory};
use crate::runtime::{Ai, Answer, AskRequest};
use crate::typed::same_value;
use crate::typed::values::Gen;

/// Answers every question with its first option, or a text.
struct FirstOption;

impl Ai for FirstOption {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        let value = match req.schema {
            Schema::Choice { options, .. } => Value::Choice(options[0].0.as_str().into()),
            _ => Value::text("an answer"),
        };
        Ok(Answer {
            value,
            usage: None,
            attempts: 1,
        })
    }
}

/// One flow for each typed instruction (and kernel function), on its
/// input types.
pub(super) const SRC: &str = r#"
point has:
    x: integer
    y: integer
    label: text, optional

wide has:
    a: text
    b: text
    c: text
    d: integer
    e: integer
    f: list of integer
    g: text, optional

shape is one of:
    circle has:
        line: integer
        radius: integer
    square has:
        line: integer
        side: integer
    dot has:
        line: integer

inner has:
    made: table of list of text
    log: list of text
    tag: text

outer has:
    inner: inner
    n: integer

color is one of:
    red
    green
    blue

# Kept in a block (an option holds a text); `shape` is kept in place.
badge is one of:
    named has:
        line: integer
        name: text
    plain has:
        line: integer

flow int_add a as integer and b as integer, gives integer:
    finish with a + b

flow int_sub a as integer and b as integer, gives integer:
    finish with a - b

flow int_mul a as integer and b as integer, gives integer:
    finish with a * b

flow int_div a as integer and b as integer, gives integer:
    finish with a div b

flow int_rem a as integer and b as integer, gives integer:
    finish with a mod b

flow int_cmp a as integer and b as integer, gives list of yes/no:
    finish with [a < b, a <= b, a > b, a >= b, a is b, a is not b]

flow int_neg a as integer, gives integer:
    finish with -a

flow fused t as text and n as integer and p as point, gives list of integer:
    set out to []
    set count to 0
    for each size from 1 to length of t:
        set c to characters size to size of t
        if c is "a" or c is "é":
            add size to out
        else if c is not "b" and c is a letter:
            set count to count + 1
        if c is not a digit:
            set count to count - 1
    set k to n
    repeat while k < 5:
        set k to k + 2
    if 3 >= n:
        add 1 to out
    if p.x < 10 and p.x - 1 > n:
        add p.x to out
    when t is "a":
        add 2 to out
    when t is "bc":
        add 4 to out
    otherwise:
        add 3 to out
    add count to out
    add k to out
    finish with out

# T30 (spec/typed.md §6.30): a field of a record kept in place inside a
# boxed one, read from the block.
holder has:
    name: text
    at: point
    more: list of integer
    tag: text
    n: integer

size2 is one of:
    small
    medium
    large

flow size2_of a as integer, gives size2:
    if a < 2:
        finish with small
    if a < 4:
        finish with medium
    finish with large

# The operations T30 fuses: a `Tick` in the branch back to the round, a bit
# test and its branch, `*` and `+` of constants, records made in the list
# they are added to (with and without room, a field holding a text), a
# switch on a constant choice a flow put in place gives, a field of a
# record read from a block, a record with one text copied.
flow t30ops n as integer and p as point and h as holder, gives list of integer:
    set out to []
    set x to n
    set steps to 0
    repeat while x > 1:
        if x mod 2 is 0:
            set x to x div 2
        else:
            set x to 3 * x + 1
        set steps to steps + 1
    add steps to out
    if n mod 8 is 3:
        add 1 to out
    set made to []
    set moved to []
    for each i from 1 to 5:
        add point { x: i, y: n } to made
        add p with x: i, label: "a label longer than fourteen" to moved
        set s to run size2_of with a: i
        when s is small:
            add i to out
        when s is medium:
            add 10 * i to out
        otherwise:
            add 0 - i to out
    for each m in made:
        add m.x + m.y mod 1000 to out
    for each m in moved:
        add m.x + length of (m.label otherwise "") to out
    add h.at.y to out
    add h.at.x + count of h.more to out
    set q to p
    add q.x to out
    finish with out

# The operations T37 joins: two tests of one integer against a range, the
# test of a loop over a list's items with the item read, a branch on a
# yes/no a flow put in place gives, the round of `repeat while` on a
# yes/no, an item of a list of texts compared with a constant where it is
# (before the first, past the last), records made of fields copied from
# others, one made again from its own fields.
flow t37ops n as integer and p as point, gives list of integer:
    set out to []
    for each d from -2 to 2:
        set x to n + d
        if x < -3 or x > 3:
            add 1 to out
        if x >= 0 and x <= 9:
            add 2 to out
        if x > -2147483648 and x < 2147483647:
            add 3 to out
    set ps to [p, (p with x: n), point { x: 1, y: 2 }]
    for each q in ps:
        add q.x + q.y to out
        if q.y < 0 or q.y > 5:
            add 0 to out
    set codes to ["a", "+", "b"]
    set going to yes
    set at to n mod 5
    repeat while going:
        if codes[at] is "+":
            add at to out
        set at to at + 1
        set going to at < 4 and at > 0
    set r to p
    for each i from 1 to 3:
        set r to point { x: r.y, y: r.x + i }
        add r.x * 10 + r.y to out
    finish with out

# The operations of T38: a branch whose ways each set one integer (both
# worked out, a way past the integers failing only when taken), a text
# appended to where it is dropped (shared and kept in the value), one
# character read in place (before the first, past the last, not ASCII), a
# switch on short texts.
flow t38ops n as integer and t as text, gives list of integer:
    set out to []
    set x to n
    if x mod 2 is 0:
        set x to x div 2
    else:
        set x to 3 * x + 1
    add x to out
    if n < 0:
        set x to n + 7
    else:
        set x to n - 7
    add x to out
    set line to t
    for each i from 1 to 3:
        set line to line + "é"
    add length of line to out
    for each i from 0 to length of t + 1:
        set c to characters i to i of t
        when c is "a":
            add 1 to out
        when c is "é":
            add 2 to out
        when c is "":
            add 3 to out
        otherwise:
            add 0 to out
    finish with out

# The calls of T39: a flow that runs itself (its operations kept) and two
# that run each other (the callee found in the call's plan), given and
# giving back a record of a text, a list and an integer, the place each
# goes back to kept before the callee's frame; the bottom of the first
# fails for a large `n`, every level holding its values.
t39cell has:
    name: text
    items: list of integer
    n: integer

flow t39_own c as t39cell and k as integer, gives t39cell:
    if k < 1:
        if c.n > 1000000:
            finish with c with n: c.n * 9223372036854775807
        finish with c
    set next to t39cell { name: c.name + "x", items: c.items + [k], n: c.n + k }
    set back to run t39_own with c: next, k: k - 1
    finish with back with n: back.n + count of c.items

flow t39_ping c as t39cell and k as integer, gives t39cell:
    if k < 1:
        finish with c
    set back to run t39_pong with c: (c with name: c.name + "i"), k: k - 1
    finish with back with items: back.items + [k]

flow t39_pong c as t39cell and k as integer, gives t39cell:
    if k < 1:
        finish with c
    set back to run t39_ping with c: (c with name: c.name + "o"), k: k - 1
    finish with back with n: back.n - k

flow t39 n as integer and t as text, gives list of integer:
    set c to t39cell { name: t, items: [1], n: n }
    set a to run t39_own with c: c, k: n mod 30
    set b to run t39_ping with c: c, k: n mod 31
    finish with [a.n, count of a.items, length of a.name, b.n, count of b.items, length of b.name]

# The same as deep as flows may run each other, and one level past.
flow t39_deep n as integer, gives integer:
    set a to run t39_own with c: t39cell { name: "", items: [], n: 0 }, k: n
    set b to run t39_ping with c: t39cell { name: "", items: [], n: 0 }, k: n
    finish with a.n + count of b.items

# The operations of T46: fields worked out where the record takes them
# (a list counted there), a record made in the room of the one it is given
# to, constants given to records and added to lists in a row, two sums of
# words next to each other (the second past the integers for a large `n`),
# `rem` of a sum, a `repeat while` entered, integers compared as numbers.
t46spot has:
    at: integer
    errors: list of text

t46node has:
    kind: text
    at: integer
    value: integer

t46parsed has:
    ok: yes/no
    next: t46spot
    node: t46node

t46quad has:
    a: integer
    b: integer
    c: integer
    d: integer

flow t46_step s as t46spot and k as integer, gives t46parsed:
    set next to { at: s.at + k, errors: s.errors }
    finish with { ok: yes, next: next, node: { kind: "int", at: s.at, value: (s.at + k) mod 1000003 } }

flow t46 n as integer and t as text, gives list of integer:
    set out to []
    set left to t46parsed { ok: yes, next: { at: 1, errors: [t] }, node: { kind: t, at: 0, value: 0 } }
    set going to yes
    set i to 0
    repeat while going:
        set i to i + 1
        set right to run t46_step with s: left.next, k: n mod 5
        set left to { ok: yes, next: right.next, node: { kind: "add", at: left.node.at, value: left.node.value + right.node.value } }
        if i >= 3:
            set going to no
    add left.next.at to out
    add left.node.value to out
    add count of left.next.errors to out
    set codes to []
    set values to []
    for each k from 1 to 3:
        add "int" to codes
        add 1 to values
        add "a text longer than fourteen" to codes
        add 2 to values
    add count of codes + count of values to out
    set at to left.next.at
    if at > n:
        add 1 to out
    set q to t46quad { a: n, b: n, c: 1, d: 2 }
    set x to q.a + q.c
    set y to q.b + q.d
    add x - y to out
    finish with out

# A `repeat while` on a yes/no, its round counted in the branch, up to and
# past its limit, holding a list.
flow t37_tick n as integer, gives integer:
    set held to [n]
    set going to yes
    set k to 0
    repeat while going:
        set k to k + 1
        if k >= n:
            set going to no
    finish with k + count of held

# A `repeat while` past its limit through the fused `Tick`, holding a list.
flow t30_tick n as integer, gives integer:
    set held to [n]
    set x to n
    repeat while x is not 0:
        set x to x - 1
    finish with x + count of held

flow superops n as integer and c as color and s as shape and p as point, gives list of integer:
    set out to []
    for each i from n - 2 to n + 3:
        add i div 4 to out
        add i mod 4 to out
        add i div 7 to out
        add i mod 7 to out
        add i * 3 to out
        add 0 - i to out
    when c is red:
        add 1 to out
    when c is green:
        add 2 to out
    otherwise:
        add 3 to out
    when s is circle:
        add s.radius to out
    when s is dot:
        add s.line to out
    otherwise:
        add 0 to out
    if p.label is missing:
        add 5 to out
    if not (p.x > 3):
        add 6 to out
    set q to p with x: n, y: n mod 9
    set r to q with label: "made"
    add r.x - r.y to out
    finish with out

flow num_ops a as number and b as number, gives list of number:
    finish with [a + b, a - b, a * b, -a]

flow num_div a as number and b as number, gives number:
    finish with a / b

flow num_cmp a as number and b as number, gives list of yes/no:
    finish with [a < b, a <= b, a > b, a >= b, a is b, a is not b]

flow mixed a as integer and b as number, gives list of number:
    finish with [a + b, b * a]

flow text_eq a as text and b as text, gives list of yes/no:
    finish with [a is b, a is not b, a is "", a is "name_1"]

flow text_switch t as text, gives list of integer:
    set out to []
    for each w in t split by " " + ["alpha", "a case longer than fourteen", "GAMMA" lowercased]:
        when w is "alpha": add 1 to out
        when w is "beta": add 2 to out
        when w is "gamma": add 3 to out
        when w is "délta": add 4 to out
        when w is "a case longer than fourteen": add 5 to out
        when w is "fourteen bytes": add 6 to out
        when w is "": add 7 to out
        otherwise: add 0 to out
    finish with out

flow made_left_out n as integer, gives list of point:
    finish with [point { x: n, y: 2 }, point { x: n, y: 3, label: "kept" }]

flow text_ops a as text and b as text, gives list of text:
    finish with [a + b, a trimmed, a lowercased, b uppercased, length of a as text, a normalized, b decomposed]

flow text_tests a as text and b as text, gives list of yes/no:
    finish with [a starts with b, a ends with b, a contains b, a is a letter, a is a digit, a is a mark]

flow text_part t as text and i as integer and j as integer, gives text:
    finish with characters i to j of t

flow text_lists t as text and sep as text, gives list of list of text:
    finish with [characters of t, lines of t, t split by sep]

flow text_numbers t as text, gives number, optional:
    finish with t as number

flow text_integers t as text, gives integer, optional:
    finish with t as integer

flow text_of_all n as integer and x as number and y as yes/no and c as color, gives list of text:
    finish with [n as text, x as text, y as text, c as text]

flow character n as integer, gives text:
    finish with character of n

flow joined items as list of text and sep as text, gives text:
    finish with items joined with sep

flow list_item items as list of point and i as integer, gives point:
    finish with items[i]

flow list_ends items as list of text, gives list of text:
    finish with [first of items, last of items]

flow list_join a as list of point and b as list of point, gives list of point:
    finish with a + b

flow list_part items as list of integer and i as integer and j as integer, gives list of integer:
    finish with characters i to j of items

flow list_has items as list of text and t as text, gives yes/no:
    finish with t is one of items

flow list_count items as list of wide and t as text, gives list of integer:
    finish with [count of items, length of t]

flow list_add items as list of point and p as point, gives list of point:
    set out to items
    add p to out
    add p with x: 1 to out
    finish with out

flow list_sort items as list of integer and words as list of text, gives list of list of text:
    set n to items sorted
    set texts to []
    for each i in n:
        add i as text to texts
    finish with [texts, words sorted]

flow list_sort_by items as list of point, gives list of point:
    finish with items sorted by x

flow list_sum items as list of point, gives number:
    finish with sum of x in items

flow loops items as list of integer and n as integer, gives integer:
    set total to 0
    for each i in items:
        set total to total + i
    for each i from n - 3 to n + n mod 5:
        set total to total + i
    finish with total

flow table_ops t as table of integer and k as text and v as integer, gives list of integer:
    set u to t
    set u[k] to v
    set before to u[k] otherwise -1
    remove "a" from u
    set n to count of u
    finish with [before, u["a"] otherwise -2, n, u[k + k] otherwise -3]

flow table_has t as table of point and k as text, gives yes/no:
    finish with t has k

flow table_keys t as table of text, gives list of text:
    finish with keys of t

flow lift_in_place o as outer and k as text, gives outer:
    set inner to o.inner
    set made to inner.made
    set made[k] to (made[k] otherwise []) + [inner.tag]
    set log to inner.log
    if k is not one of log:
        add k to log
    finish with o with inner: (inner with made: made, log: log), n: o.n + 1

flow table_grow n as integer, gives list of integer:
    # A few rounds whatever `n` is (the inputs of tests are drawn at random).
    set m to n
    if m > 12:
        set m to 12
    set t to table of integer
    for each i from 1 to m:
        set t["key number " + i as text] to i
        set t[i as text] to i
    remove "3" from t
    set u to t
    set u["2"] to 20
    finish with [count of t, t["2"] otherwise -1, u["2"] otherwise -1, t["key number 7"] otherwise -1, t["3"] otherwise -1, count of keys of u]

flow texts_split t as text, gives list of integer:
    set parts to t split by " "
    set ls to lines of t
    finish with [count of parts, count of ls, first of parts as integer otherwise -1, length of last of ls, last of parts as integer otherwise -1]

# Kernel functions machine code leaves to the kernel, given their
# registers (spec/typed.md §6.51); table sets; new empty tables.
flow kernels_apart t as text and p as point, gives list of text:
    set words to t split by " "
    set seen to table of integer
    for each w in words:
        set seen[w] to (seen[w] otherwise 0) + 1
    set labels to table of text
    set labels[t] to p.label otherwise "none"
    set chars to characters of t
    finish with [t uppercased, t lowercased, ("  " + t + " ") trimmed, words joined with "-", (keys of seen) joined with ",", (count of chars) as text, (words sorted) joined with " ", labels[t] otherwise "none"]

flow record_with p as point and n as integer, gives point:
    set q to p with x: n
    set r to q with label: "near"
    finish with r with y: q.x

flow record_fields p as point, gives list of integer:
    finish with [p.x, p.y]

flow record_eq p as point and q as point, gives list of yes/no:
    finish with [p is q, p is not q]

flow wide_with w as wide and t as text, gives wide:
    set v to w with b: t
    finish with v with f: [v.d, v.e]

flow wide_eq w as wide and v as wide, gives yes/no:
    finish with w is v

flow wide_made t as text and n as integer, gives wide:
    finish with wide { a: t, b: t, c: t, d: n, e: n, f: [n] }

flow optional_ops p as point, gives text:
    if p.label is missing:
        finish with "none"
    finish with (p.label otherwise "x") + "!"

flow optional_read p as point, gives integer, optional:
    if p.label is not missing:
        finish with length of p.label
    finish with missing

flow structural t as text and n as integer, gives point:
    set s to { x: n, y: n, kind: t }
    finish with s

flow structural_list t as text and n as integer, gives list of point:
    finish with [{ x: n, y: 1 }, { x: 2, y: n, label: t }]

flow shape_area s as shape, gives integer:
    set where to s.line
    when s is circle:
        finish with s.radius * s.radius + where
    when s is square:
        finish with s.side + where
    otherwise:
        finish with where

flow shape_is s as shape, gives list of yes/no:
    finish with [s is circle, s is square, s is dot, s is "circle"]

flow shape_made n as integer, gives list of shape:
    finish with [shape.circle { line: n, radius: 2 }, shape.dot { line: n }]

flow shapes_listed n as integer, gives integer:
    set all to []
    for each i from 1 to 3:
        add shape.circle { line: n, radius: i } to all
        add shape.dot { line: i } to all
    set total to 0
    for each s in all:
        set shape_area to run shape_area with s: s
        set total to total + shape_area
        if s is all[1]:
            set total to total + 100
    finish with total

flow badge_read b as badge, gives integer:
    set where to b.line
    when b is named:
        finish with length of b.name + where
    otherwise:
        finish with where

flow choice_ops c as color, gives text:
    when c is red:
        finish with "warm"
    when c is green or blue:
        finish with "cool " + c as text

flow texts_when t as text, gives integer:
    when t is "a":
        finish with 1
    when t is "name_1" or "":
        finish with 2
    otherwise:
        finish with 3

flow repeats n as integer, gives integer:
    set k to 0
    repeat while k < n:
        set k to k + 1
    finish with k

flow calls p as point and n as integer, gives point:
    set q to run record_with with p: p, n: n
    finish with run record_with with p: q, n: q.y

flow deep n as integer, gives integer:
    if n <= 0:
        finish with 0
    set deep to run deep with n: n - 1
    finish with 1 + deep

flow deep_held n as integer, gives list of text:
    if n <= 0:
        finish with ["a text longer than fourteen"]
    set rest to run deep_held with n: n - 1
    finish with rest + [n as text]

flow stops t as text, gives text:
    if t is "":
        stop with "empty"
    finish with t


flow together_ask t as text, gives text:
    together:
        ask how about t, answer is one of calm, upset:
            How does the writer feel?
        set size to length of t
    when how is calm:
        finish with "calm " + size as text
    when how is upset:
        finish with "upset"

pspot has:
    at: integer
    errors: list of text

pnode has:
    kind: text
    at: integer
    value: integer

parsed has:
    ok: yes/no
    next: pspot
    node: pnode

flow held_primary codes as list of text and s as pspot, gives parsed:
    if s.at > count of codes:
        finish with { ok: no, next: { at: s.at, errors: s.errors + ["the end, too soon for a value"] }, node: { kind: "none", at: s.at, value: 0 } }
    set c to codes[s.at]
    if c is "*":
        finish with { ok: no, next: { at: s.at, errors: s.errors + ["expected a value, found *"] }, node: { kind: "none", at: s.at, value: 0 } }
    finish with { ok: yes, next: { at: s.at + 1, errors: s.errors }, node: { kind: "a number written out long", at: s.at, value: length of c } }

flow held_parse codes as list of text, gives list of text:
    set left to run held_primary with s: { at: 1, errors: [] }
    set first to left
    set all to [left]
    repeat while left.ok and left.next.at <= count of codes and codes[left.next.at] is "*":
        set right to run held_primary with s: { at: left.next.at + 1, errors: left.next.errors }
        if not right.ok:
            finish with right.next.errors
        set left to { ok: yes, next: right.next, node: { kind: "mul", at: left.node.at, value: left.node.value * right.node.value } }
        add left to all
        set first to first with node: { kind: "changed, a kind longer than fourteen", at: 0, value: count of all }
    finish with [left.node.kind, left.node.value as text, first.node.kind, count of all as text, all[1].node.kind]
"#;

fn project() -> Project {
    project_of(SRC)
}

fn project_of(src: &str) -> Project {
    let (p, diags) = from_memory(&[("main.prom", src)]);
    assert!(
        diags.is_empty(),
        "{:?}",
        diags.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
    let errors: Vec<String> = crate::selfhost::problems_of(&p)
        .iter()
        .filter(|d| d.severity == crate::diag::Severity::Error)
        .map(|d| {
            let (line, _) = p.sources.get(d.span.file).line_col(d.span.start as usize);
            format!("{} line {line}: {}", d.code, d.message)
        })
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
    p
}

/// Runs flow `name` of `p` on `inputs` with `engine` (`in_order` runs the
/// branches of `together` one after another). The typed engine's runs are
/// made on its compiled code too (`typed-native`, where it is built in),
/// which must give the same.
fn run(
    p: &Project,
    engine: Engine,
    name: &str,
    inputs: &[(String, Value)],
    in_order: bool,
) -> Result<Value, Halt> {
    let got = run_on(p, engine, name, inputs, in_order);
    if engine == Engine::Vm && Engine::native_available() {
        compile_in_background(false);
        let native = run_on(p, Engine::Native, name, inputs, in_order);
        assert!(
            same(&got, &native),
            "flow `{name}` on {inputs:?}:\n  typed:        {got:?}\n  typed-native: {native:?}"
        );
    }
    got
}

/// What flow `name` gives with every value `dyn` ([`Runtime::dynamic_program`]),
/// the lowering that does not trust the checker's types: what the typed
/// engines give is compared with it, as it was with the dynamic virtual
/// machine's before (removed after prom 0.17, PROM-157).
fn run_dyn(
    p: &Project,
    name: &str,
    inputs: &[(String, Value)],
    in_order: bool,
) -> Result<Value, Halt> {
    super::EVERY_FLOW_DYN_HERE.with(|c| c.set(true));
    let got = run_on(p, Engine::Vm, name, inputs, in_order);
    super::EVERY_FLOW_DYN_HERE.with(|c| c.set(false));
    got
}

fn run_on(
    p: &Project,
    engine: Engine,
    name: &str,
    inputs: &[(String, Value)],
    in_order: bool,
) -> Result<Value, Halt> {
    let ai = FirstOption;
    let mut rt = Runtime::new(p, &ai);
    rt.engine = engine;
    rt.in_order = in_order;
    let f = rt.flow(0, name).expect("a flow");
    rt.run(0, f, inputs.iter().cloned().collect())
}

/// Whether two results are the same: the same value (down to whole or
/// not and the order of fields), or the same failure.
fn same(a: &Result<Value, Halt>, b: &Result<Value, Halt>) -> bool {
    match (a, b) {
        (Ok(x), Ok(y)) => same_value(x, y),
        (Err(x), Err(y)) => x == y,
        _ => false,
    }
}

#[test]
fn every_instruction_gives_what_the_virtual_machine_gives() {
    let p = project();
    count_blocks(true);
    let rt = Runtime::new(&p, &FirstOption);
    let types = rt.checked_types();
    let layouts = Layouts::new(types);
    // Every flow runs typed.
    let prog = rt.typed_program();
    for f in &prog.flows {
        assert_eq!(
            f.mode,
            if f.tir.name == "together_ask" {
                Mode::Together
            } else {
                Mode::Typed
            },
            "{}",
            f.tir.name
        );
    }
    let mut runs = 0;
    let mut failed = 0;
    // The checker's types of each flow.
    for (d, flow) in
        p.modules[0]
            .decls()
            .decls
            .iter()
            .enumerate()
            .filter_map(|(d, decl)| match decl {
                crate::decls::Decl::Flow(f) => Some((d, f)),
                _ => None,
            })
    {
        let ft = types.flow((0, d)).expect("typed");
        for seed in 0..30u64 {
            let mut g = Gen::new(&layouts, seed * 7919 + flow.inputs.len() as u64);
            let inputs: Vec<(String, Value)> = ft
                .inputs
                .iter()
                .map(|(n, t)| (n.clone(), g.value(&layouts, *t)))
                .collect();
            let in_order = seed % 2 == 0;
            let want = run_dyn(&p, &flow.name, &inputs, in_order);
            let got = run(&p, Engine::Vm, &flow.name, &inputs, in_order);
            assert!(
                same(&want, &got),
                "flow `{}` on {inputs:?}:\n  vm:    {want:?}\n  typed: {got:?}",
                flow.name
            );
            runs += 1;
            failed += usize::from(want.is_err());
        }
    }
    count_blocks(false);
    // The typed native engine compiled the flows it ran.
    if Engine::native_available() {
        assert!(crate::runtime::native_stats().native_flows > 30);
    }
    // Both ways are taken: values that fail an instruction, and others.
    assert!(
        runs > 1500 && failed > 50 && failed < runs / 2,
        "{runs} runs, {failed} failed"
    );
}

/// Values made by hand, at the edges each instruction has.
#[test]
fn edges_give_what_the_virtual_machine_gives() {
    let p = project();
    count_blocks(true);
    let int = |n: i64| Value::Int(n);
    let text = |s: &str| Value::text(s);
    let point = |x: i64, y: i64| {
        Value::record(
            [("x", int(x)), ("y", int(y))]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    };
    let holder = || {
        Value::record(
            [
                ("name", text("holder")),
                ("at", point(4, 7)),
                ("more", Value::list(vec![int(1)])),
                ("tag", text("a tag longer than fourteen")),
                ("n", int(2)),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        )
    };
    // A shape of option `o`, with its fields.
    let shape = |o: &str| {
        let mut f = vec![("kind", Value::Choice(o.into())), ("line", int(3))];
        match o {
            "circle" => f.push(("radius", int(4))),
            "square" => f.push(("side", int(5))),
            _ => {}
        }
        Value::record(f.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    };
    let cases: Vec<(&str, Vec<(&str, Value)>)> = vec![
        ("int_add", vec![("a", int(i64::MAX)), ("b", int(1))]),
        ("int_sub", vec![("a", int(i64::MIN)), ("b", int(1))]),
        ("int_neg", vec![("a", int(i64::MIN))]),
        ("int_neg", vec![("a", int(i64::MAX))]),
        (
            "fused",
            vec![
                ("t", text("ab1é c")),
                ("n", int(i64::MIN)),
                ("p", point(5, 0)),
            ],
        ),
        (
            "fused",
            vec![("t", text("a")), ("n", int(i64::MAX)), ("p", point(9, 1))],
        ),
        ("int_mul", vec![("a", int(i64::MAX)), ("b", int(2))]),
        ("int_div", vec![("a", int(-7)), ("b", int(2))]),
        ("int_div", vec![("a", int(7)), ("b", int(0))]),
        ("int_div", vec![("a", int(i64::MIN)), ("b", int(-1))]),
        ("int_rem", vec![("a", int(7)), ("b", int(-2))]),
        ("int_rem", vec![("a", int(-7)), ("b", int(2))]),
        ("int_rem", vec![("a", int(i64::MIN)), ("b", int(-1))]),
        ("int_rem", vec![("a", int(7)), ("b", int(0))]),
        (
            "superops",
            vec![
                ("n", int(-9)),
                ("c", Value::Choice("green".into())),
                ("s", shape("dot")),
                ("p", point(2, 0)),
            ],
        ),
        (
            "superops",
            vec![
                ("n", int(i64::MAX - 3)),
                ("c", Value::Choice("red".into())),
                ("s", shape("circle")),
                ("p", point(9, 0)),
            ],
        ),
        (
            "superops",
            vec![
                ("n", int(i64::MIN + 2)),
                ("c", Value::Choice("blue".into())),
                ("s", shape("square")),
                ("p", point(9, 0)),
            ],
        ),
        (
            "int_cmp",
            vec![("a", int(i64::MAX)), ("b", int(i64::MAX - 1))],
        ),
        // T30: the fused `Tick` past the limit (a list held), `3 * x + 1`
        // at and past the largest integer, bit tests of negatives.
        // T37: ranges at and past the largest and least integers, an item
        // read before the first and past the last.
        ("t37ops", vec![("n", int(i64::MAX - 1)), ("p", point(1, 2))]),
        (
            "t37ops",
            vec![("n", int(i64::MIN + 2)), ("p", point(-1, 9))],
        ),
        ("t37ops", vec![("n", int(1)), ("p", point(3, 4))]),
        ("t37ops", vec![("n", int(-4)), ("p", point(3, 4))]),
        ("t37ops", vec![("n", int(3)), ("p", point(3, 4))]),
        // T38: a way past the largest integer taken and not, the least
        // integer, texts kept in the value, shared and not ASCII.
        ("t38ops", vec![("n", int(i64::MAX - 1)), ("t", text("abé"))]),
        (
            "t38ops",
            vec![("n", int(3074457345618258603)), ("t", text("a"))],
        ),
        (
            "t38ops",
            vec![
                ("n", int(i64::MIN)),
                ("t", text("a text longer than fourteen, é à")),
            ],
        ),
        ("t38ops", vec![("n", int(-1)), ("t", text(""))]),
        // T39: calls of a flow itself and of each other, the bottom
        // failing with values held at each level, as deep as flows may
        // run each other and one level past.
        (
            "t39",
            vec![("n", int(29)), ("t", text("a text longer than fourteen"))],
        ),
        ("t39", vec![("n", int(2_000_029)), ("t", text("é"))]),
        ("t39", vec![("n", int(i64::MAX)), ("t", text(""))]),
        ("t39", vec![("n", int(-61)), ("t", text("t"))]),
        ("t39_deep", vec![("n", int(997))]),
        ("t39_deep", vec![("n", int(998))]),
        ("t39_deep", vec![("n", int(999))]),
        // T46: records made where they are kept, constants in records and
        // lists, two sums the second of which goes past the integers,
        // integers past 2^53 compared as numbers.
        (
            "t46",
            vec![("n", int(7)), ("t", text("a text longer than fourteen"))],
        ),
        ("t46", vec![("n", int(i64::MAX - 1)), ("t", text("é"))]),
        (
            "t46",
            vec![("n", int(9_007_199_254_740_993)), ("t", text(""))],
        ),
        ("t46", vec![("n", int(-4)), ("t", text("t"))]),
        ("t37_tick", vec![("n", int(1_000_000))]),
        ("t37_tick", vec![("n", int(1_000_001))]),
        ("t30_tick", vec![("n", int(2_000_000))]),
        ("t30_tick", vec![("n", int(-1))]),
        ("t30_tick", vec![("n", int(999_999))]),
        (
            "t30ops",
            vec![
                ("n", int(3074457345618258603)),
                ("p", point(1, 2)),
                ("h", holder()),
            ],
        ),
        (
            "t30ops",
            vec![("n", int(i64::MIN)), ("p", point(1, 2)), ("h", holder())],
        ),
        (
            "t30ops",
            vec![("n", int(-3)), ("p", point(-1, 2)), ("h", holder())],
        ),
        ("num_div", vec![("a", Value::Num(1.5)), ("b", int(0))]),
        ("num_ops", vec![("a", Value::Num(2.0)), ("b", int(2))]),
        ("num_cmp", vec![("a", Value::Num(62.0)), ("b", int(62))]),
        (
            "text_part",
            vec![
                ("t", text("héllo wörld, a longer text")),
                ("i", int(-3)),
                ("j", int(4)),
            ],
        ),
        (
            "text_part",
            vec![("t", text("abc")), ("i", int(3)), ("j", int(1))],
        ),
        (
            "text_lists",
            vec![("t", text("a,b\r\nc")), ("sep", text(""))],
        ),
        ("character", vec![("n", int(0x1F600))]),
        ("character", vec![("n", int(-1))]),
        (
            "list_item",
            vec![("items", Value::list(vec![])), ("i", int(1))],
        ),
        ("list_ends", vec![("items", Value::list(vec![]))]),
        (
            "list_part",
            vec![
                ("items", Value::list(vec![int(1), int(2), int(3)])),
                ("i", int(0)),
                ("j", int(9)),
            ],
        ),
        (
            "table_ops",
            vec![
                ("t", Value::table(Default::default())),
                ("k", text("a")),
                ("v", int(3)),
            ],
        ),
        ("repeats", vec![("n", int(20_000))]),
        ("deep", vec![("n", int(990))]),
        ("deep", vec![("n", int(5000))]),
        ("stops", vec![("t", text(""))]),
        (
            "structural",
            vec![("t", text("kept as an extra field")), ("n", int(1))],
        ),
        ("together_ask", vec![("t", text("fine"))]),
    ];
    for (flow, inputs) in cases {
        let inputs: Vec<(String, Value)> = inputs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        for in_order in [false, true] {
            let want = run_dyn(&p, flow, &inputs, in_order);
            let got = run(&p, Engine::Vm, flow, &inputs, in_order);
            assert!(
                same(&want, &got),
                "flow `{flow}` on {inputs:?}:\n  vm:    {want:?}\n  typed: {got:?}"
            );
        }
    }
    count_blocks(false);
}

/// A flow where the checker warned of a value that may be missing (W0280)
/// does not run typed, and neither does a flow that runs it: they run with
/// every value `dyn`, and the value goes on as it does today, instead of
/// failing where the typed code would take it to be there (spec/typed.md
/// §6.6, §6.74). What each gives is what it gave on the dynamic virtual
/// machine.
#[test]
fn flows_that_ignore_w0280_run_with_every_value_dyn() {
    let src = "
assessment has:
    amount: number, optional

flow risky assessment, gives yes/no:
    finish with assessment.amount > 5

flow bump assessment, gives number:
    finish with assessment.amount + 1

flow calls_risky a as assessment, gives text:
    set r to run risky with assessment: a
    set b to run bump with assessment: a
    if r:
        finish with \"big \" + b as text
    finish with \"small \" + b as text

flow safe a as assessment, gives number:
    if a.amount is not missing:
        finish with a.amount + 1
    finish with 0
";
    let (p, _) = from_memory(&[("main.prom", src)]);
    let rt = Runtime::new(&p, &FirstOption);
    let prog = rt.typed_program();
    let mode = |name: &str| prog.flows.iter().find(|f| f.tir.name == name).unwrap().mode;
    assert_eq!(mode("risky"), Mode::Dynamic(UNSOUND));
    assert_eq!(mode("bump"), Mode::Dynamic(UNSOUND));
    assert_eq!(mode("calls_risky"), Mode::Dynamic(RUNS_UNSOUND));
    assert_eq!(mode("safe"), Mode::Typed);
    let mut wants = [
        r#"Err(Error("can't compare a missing value with a whole number: only numbers are more or less than each other"))"#,
        r#"Ok(Bool(true))"#,
        r#"Err(Error("can't add a missing value and a whole number"))"#,
        r#"Ok(Int(8))"#,
        r#"Err(Error("can't compare a missing value with a whole number: only numbers are more or less than each other"))"#,
        r#"Ok(Text("big 8"))"#,
        r#"Ok(Int(0))"#,
        r#"Ok(Int(8))"#,
    ]
    .into_iter();
    for (flow, input) in [
        ("risky", "assessment"),
        ("bump", "assessment"),
        ("calls_risky", "a"),
        ("safe", "a"),
    ] {
        for v in [
            Value::record(Default::default()),
            Value::record([("amount".to_string(), Value::Int(7))].into()),
        ] {
            let inputs = vec![(input.to_string(), v)];
            let got = run(&p, Engine::Vm, flow, &inputs, false);
            assert_eq!(
                format!("{got:?}"),
                wants.next().unwrap(),
                "{flow} {inputs:?}"
            );
        }
    }
}

/// A flow with two inputs of one name (the checker refuses it, E0241, but
/// the runtime is given what it is given) does not run typed: it runs with
/// every value `dyn`, each input checked as it is declared, the last one
/// kept (spec/typed.md §6.74). What each gives is what it gave on the
/// dynamic virtual machine.
#[test]
fn flows_with_two_inputs_of_one_name_run_with_every_value_dyn() {
    let src = "
flow twice a as text and a, gives text:
    finish with a + \"!\"

flow twice_numbers a as integer and a as number, gives text:
    finish with a as text

flow calls_twice b as text, gives text:
    set r to run twice with a: b
    finish with r + \"?\"

flow calls_numbers, gives text:
    set r to run twice_numbers with a: 3
    finish with r
";
    let (p, _) = from_memory(&[("main.prom", src)]);
    let rt = Runtime::new(&p, &FirstOption);
    let prog = rt.typed_program();
    let mode = |name: &str| prog.flows.iter().find(|f| f.tir.name == name).unwrap().mode;
    assert_eq!(mode("twice"), Mode::Dynamic(SAME_NAMES));
    assert_eq!(mode("twice_numbers"), Mode::Dynamic(SAME_NAMES));
    assert_eq!(mode("calls_twice"), Mode::Typed);
    let text = |s: &str| Value::Text(s.into());
    for (flow, inputs, want) in [
        ("twice", vec![("a", text("x"))], r#"Ok(Text("x!"))"#),
        (
            "twice",
            vec![("a", Value::Int(1))],
            r#"Err(Error("input `a`: expected text, got 1"))"#,
        ),
        (
            "twice",
            vec![],
            r#"Err(Error("flow `twice` needs input `a`"))"#,
        ),
        (
            "twice_numbers",
            vec![("a", Value::Int(2))],
            r#"Ok(Text("2"))"#,
        ),
        (
            "twice_numbers",
            vec![("a", Value::Num(2.5))],
            r#"Err(Error("input `a`: expected a whole number, got 2.5"))"#,
        ),
        (
            "calls_twice",
            vec![("b", text("y"))],
            r#"Err(Error("flow `twice` needs input `a`"))"#,
        ),
        (
            "calls_numbers",
            vec![],
            r#"Err(Error("flow `twice_numbers` needs input `a`"))"#,
        ),
    ] {
        let inputs: Vec<(String, Value)> = inputs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let got = run(&p, Engine::Vm, flow, &inputs, false);
        assert_eq!(format!("{got:?}"), want, "{flow} {inputs:?}");
    }
}

/// Flows that do not run typed (W0280, a value never of its type, and the
/// flows that run those), with every value `dyn`: loops, tables, `together`,
/// `ask`, the depth limit, records of other types given, values of other
/// types and missing inputs, each with what it gave on the dynamic virtual
/// machine (spec/typed.md §6.74).
#[test]
fn untyped_flows_give_what_they_gave() {
    let src = "
assessment has:
    amount: number, optional
    note: text, optional

pair has:
    left: integer
    right: integer

flow risky assessment, gives yes/no:
    finish with amount of assessment is more than 5

flow bump assessment, gives number:
    finish with amount of assessment + 1

flow calls_risky a as assessment, gives text:
    set r to run risky with assessment: a
    set b to run bump with assessment: a
    if r:
        finish with \"big \" + b as text
    finish with \"small \" + b as text

flow outer n as integer, gives text:
    set out to \"\"
    for each i from 1 to n:
        set a to assessment { amount: i * 2 }
        set r to run calls_risky with a: a
        set out to out + r + \",\"
    finish with out

flow loops a as assessment, gives list of text:
    set out to an empty list
    set t to table of number
    for each i from 1 to 3:
        set t[i as text] to amount of a + i
        add (amount of a * i) as text to out
    for each k in keys of t:
        set v to t[k]
        add k + \"=\" + (v + 0) as text to out
    add count of out as text to out
    finish with out

flow deep n as integer and a as assessment, gives number:
    if n is 0:
        finish with amount of a + 0
    finish with run deep with n: n - 1, a: a

flow together_too a as assessment, gives text:
    together:
        set x to amount of a + 1
        set y to amount of a * 2
    finish with x as text + \" \" + y as text

flow totals p as pair and a as assessment, gives number:
    finish with left of p + right of p + amount of a

flow asks message as text and a as assessment, gives text:
    ask kind, answer is one of big, small:
        Is this big or small?
    when kind is big:
        finish with \"big \" + (amount of a + 1) as text
    otherwise:
        finish with \"small \" + message

flow total p as pair, gives integer:
    finish with left of p + right of p

flow wrong_with, gives integer:
    set p to { left: 1, right: 2 }
    set q to p with right: \"two\"
    finish with run total with p: q

flow shows_wrong, gives list of pair:
    set p to { left: 1, right: 2 }
    set q to p with right: \"two\"
    finish with [p, q]

flow calls_shows, gives integer:
    set all to run shows_wrong
    finish with count of all
";
    let (p, _) = from_memory(&[("main.prom", src)]);
    let rt = Runtime::new(&p, &FirstOption);
    let prog = rt.typed_program();
    let typed: Vec<&str> = prog
        .flows
        .iter()
        .filter(|f| f.runs_typed())
        .map(|f| f.tir.name.as_str())
        .collect();
    assert_eq!(typed, ["total"]);
    let rec = |fields: &[(&str, Value)]| {
        Value::record(
            fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        )
    };
    let (int, num, text) = (Value::Int, Value::Num, |s: &str| Value::Text(s.into()));
    // A flow, its inputs, and what it gave on the dynamic virtual machine.
    type Case<'c> = (&'c str, Vec<(&'c str, Value)>, &'c str);
    let cases: Vec<Case> = vec![
        (
            "risky",
            vec![("assessment", rec(&[("amount", int(7))]))],
            r#"Ok(Bool(true))"#,
        ),
        (
            "risky",
            vec![("assessment", rec(&[("note", text("x"))]))],
            r#"Err(Error("can't compare a missing value with a whole number: only numbers are more or less than each other"))"#,
        ),
        (
            "risky",
            vec![("assessment", rec(&[("amount", text("7"))]))],
            r#"Err(Error("input `assessment`: amount: expected number, got \"7\""))"#,
        ),
        (
            "risky",
            vec![("assessment", int(3))],
            r#"Err(Error("input `assessment`: expected assessment, got 3"))"#,
        ),
        (
            "risky",
            vec![],
            r#"Err(Error("flow `risky` needs input `assessment`"))"#,
        ),
        (
            "bump",
            vec![("assessment", rec(&[("amount", num(2.5))]))],
            r#"Ok(Num(3.5))"#,
        ),
        (
            "bump",
            vec![("assessment", rec(&[]))],
            r#"Err(Error("can't add a missing value and a whole number"))"#,
        ),
        (
            "calls_risky",
            vec![("a", rec(&[("amount", int(9))]))],
            r#"Ok(Text("big 10"))"#,
        ),
        (
            "calls_risky",
            vec![("a", rec(&[("amount", int(2)), ("extra", int(1))]))],
            r#"Ok(Text("small 3"))"#,
        ),
        (
            "outer",
            vec![("n", int(5))],
            r#"Ok(Text("small 3,small 5,big 7,big 9,big 11,"))"#,
        ),
        (
            "outer",
            vec![("n", text("5"))],
            r#"Err(Error("input `n`: expected integer, got \"5\""))"#,
        ),
        (
            "loops",
            vec![("a", rec(&[("amount", num(1.5))]))],
            r#"Ok(List([Text("1.5"), Text("3.0"), Text("4.5"), Text("1=2.5"), Text("2=3.5"), Text("3=4.5"), Text("6")]))"#,
        ),
        (
            "loops",
            vec![("a", rec(&[]))],
            r#"Err(Error("can't add a missing value and a whole number"))"#,
        ),
        (
            "deep",
            vec![("n", int(100)), ("a", rec(&[("amount", int(3))]))],
            r#"Ok(Int(3))"#,
        ),
        (
            "deep",
            vec![("n", int(100_000)), ("a", rec(&[("amount", int(3))]))],
            r#"Err(Error("flows ran each other more than 1000 levels deep; check that each flow that runs itself has a case that finishes without running itself again"))"#,
        ),
        (
            "together_too",
            vec![("a", rec(&[("amount", int(4))]))],
            r#"Ok(Text("5 8"))"#,
        ),
        (
            "totals",
            vec![
                ("p", rec(&[("left", int(1)), ("right", int(2))])),
                ("a", rec(&[("amount", int(4))])),
            ],
            r#"Ok(Int(7))"#,
        ),
        (
            "totals",
            vec![
                ("p", rec(&[("left", int(1)), ("right", text("two"))])),
                ("a", rec(&[("amount", int(4))])),
            ],
            r#"Err(Error("input `p`: right: expected integer, got \"two\""))"#,
        ),
        (
            "totals",
            vec![("p", rec(&[("left", int(1))])), ("a", rec(&[]))],
            r#"Err(Error("input `p`: pair is missing `right`"))"#,
        ),
        (
            "asks",
            vec![("message", text("m")), ("a", rec(&[("amount", int(4))]))],
            r#"Ok(Text("big 5"))"#,
        ),
        (
            "wrong_with",
            vec![],
            r#"Err(Error("input `p`: right: expected integer, got \"two\""))"#,
        ),
        (
            "shows_wrong",
            vec![],
            r#"Ok(List([Record({"left": Int(1), "right": Int(2)}), Record({"left": Int(1), "right": Text("two")})]))"#,
        ),
        ("calls_shows", vec![], r#"Ok(Int(2))"#),
    ];
    for (flow, inputs, want) in cases {
        let inputs: Vec<(String, Value)> = inputs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        for in_order in [false, true] {
            let got = run(&p, Engine::Vm, flow, &inputs, in_order);
            assert_eq!(format!("{got:?}"), want, "{flow} {inputs:?}");
        }
    }
}

#[test]
fn operations_are_small() {
    assert!(
        std::mem::size_of::<Op>() <= 24,
        "{}",
        std::mem::size_of::<Op>()
    );
}

/// A few flows of each kind on the typed engine, small enough for Miri
/// (`cargo +nightly miri test --no-default-features --lib
/// tvm::tests::miri`): records kept in place and boxed, `with` held once
/// and shared, lists grown, tables, a widened structural record, choices
/// with fields in place and in blocks, texts long and short, calls and a
/// failure that unwinds,
/// flows that run themselves. Each runs too on the program linked as
/// `build.rs` links the selfhost programs' into prom (spec/typed.md §6.50).
#[test]
fn miri_flows_run_typed() {
    let p = project();
    let linked = linked_project();
    let int = |n: i64| Value::Int(n);
    let text = |s: &str| Value::text(s);
    let rec = |f: Vec<(&str, Value)>| {
        Value::record(f.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    };
    let point = |x: i64, label: Option<&str>| {
        let mut f = vec![("x", int(x)), ("y", int(2))];
        if let Some(l) = label {
            f.push(("label", text(l)));
        }
        rec(f)
    };
    let wide = rec(vec![
        ("a", text("a")),
        ("b", text("b")),
        ("c", text("a text longer than fourteen")),
        ("d", int(1)),
        ("e", int(2)),
        ("f", Value::list(vec![int(3)])),
    ]);
    let circle = rec(vec![
        ("kind", Value::Choice("circle".into())),
        ("line", int(1)),
        ("radius", int(2)),
    ]);
    let table = Value::table([("a".to_string(), int(1))].into());
    let cases: Vec<(&str, Vec<(&str, Value)>)> = vec![
        (
            "record_with",
            vec![
                ("p", point(1, Some("a label longer than fourteen"))),
                ("n", int(5)),
            ],
        ),
        ("calls", vec![("p", point(3, None)), ("n", int(4))]),
        (
            "lift_in_place",
            vec![
                (
                    "o",
                    rec(vec![
                        (
                            "inner",
                            rec(vec![
                                (
                                    "made",
                                    Value::table(
                                        [(
                                            "a key longer than fourteen".to_string(),
                                            Value::list(vec![text("x")]),
                                        )]
                                        .into(),
                                    ),
                                ),
                                ("log", Value::list(vec![text("a")])),
                                ("tag", text("a tag longer than fourteen")),
                            ]),
                        ),
                        ("n", int(1)),
                    ]),
                ),
                ("k", text("a key longer than fourteen")),
            ],
        ),
        ("table_grow", vec![("n", int(9))]),
        // Flows put in place in themselves, their calls one level below.
        ("deep", vec![("n", int(5))]),
        ("deep_held", vec![("n", int(4))]),
        (
            "texts_split",
            vec![(
                "t",
                text("12 ünï a longer piece of text\r\nthe next line\n\nand 7"),
            )],
        ),
        (
            "list_add",
            vec![
                ("items", Value::list(vec![point(1, None)])),
                ("p", point(2, Some("b"))),
            ],
        ),
        (
            "table_ops",
            vec![
                ("t", table),
                ("k", text("a key longer than fourteen")),
                ("v", int(3)),
            ],
        ),
        (
            "structural",
            vec![("t", text("kept as an extra field")), ("n", int(1))],
        ),
        ("structural_list", vec![("t", text("x")), ("n", int(1))]),
        ("wide_with", vec![("w", wide), ("t", text("t"))]),
        ("shape_area", vec![("s", circle.clone())]),
        ("shapes_listed", vec![("n", int(3))]),
        (
            "badge_read",
            vec![(
                "b",
                rec(vec![
                    ("kind", Value::Choice("named".into())),
                    ("line", int(1)),
                    ("name", text("a name longer than fourteen")),
                ]),
            )],
        ),
        (
            "superops",
            vec![
                ("n", int(-9)),
                ("c", Value::Choice("green".into())),
                ("s", circle),
                ("p", point(2, Some("l"))),
            ],
        ),
        (
            "text_part",
            vec![
                ("t", text("héllo wörld, a longer text")),
                ("i", int(2)),
                ("j", int(20)),
            ],
        ),
        (
            "list_item",
            vec![("items", Value::list(vec![point(1, None)])), ("i", int(2))],
        ),
        (
            "fused",
            vec![
                ("t", text("bé a longer text, 1")),
                ("n", int(1)),
                ("p", point(4, None)),
            ],
        ),
        (
            "text_eq",
            vec![
                ("a", text("a text longer than fourteen")),
                ("b", text("a text longer than fourteen")),
            ],
        ),
        (
            "text_switch",
            vec![(
                "t",
                text("beta délta x  gamma fourteen bytes alphabet a case longer"),
            )],
        ),
        ("made_left_out", vec![("n", int(1))]),
        ("t30_tick", vec![("n", int(3))]),
        ("t37ops", vec![("n", int(1)), ("p", point(3, Some("l")))]),
        ("t37_tick", vec![("n", int(3))]),
        (
            "t38ops",
            vec![("n", int(7)), ("t", text("a longer text, é and a"))],
        ),
        ("t38ops", vec![("n", int(-2)), ("t", text("aé"))]),
        (
            "t39",
            vec![("n", int(4)), ("t", text("a text longer than fourteen"))],
        ),
        ("t39", vec![("n", int(2_000_003)), ("t", text("é"))]),
        (
            "t46",
            vec![("n", int(3)), ("t", text("a text longer than fourteen"))],
        ),
        ("t46", vec![("n", int(i64::MAX - 1)), ("t", text("é"))]),
        (
            "t30ops",
            vec![
                ("n", int(7)),
                ("p", point(2, Some("l"))),
                (
                    "h",
                    rec(vec![
                        ("name", text("a name longer than fourteen")),
                        ("at", point(4, None)),
                        ("more", Value::list(vec![int(1), int(2)])),
                        ("tag", text("t")),
                        ("n", int(1)),
                    ]),
                ),
            ],
        ),
        // Records of 73 bytes holding a text and a list kept in place
        // (spec/typed.md §6.32): made where the caller asked for them,
        // changed in a list, given back early.
        (
            "held_parse",
            vec![(
                "codes",
                Value::list(vec![
                    text("22"),
                    text("*"),
                    text("4444"),
                    text("*"),
                    text("1"),
                ]),
            )],
        ),
        (
            "held_parse",
            vec![("codes", Value::list(vec![text("22"), text("*"), text("*")]))],
        ),
        (
            "list_sort",
            vec![
                ("items", Value::list(vec![int(3), int(-1), int(3), int(0)])),
                (
                    "words",
                    Value::list(vec![
                        text("pear"),
                        text("a text longer than fourteen"),
                        text("é"),
                        text("pear"),
                    ]),
                ),
            ],
        ),
    ];
    for (flow, inputs) in cases {
        let inputs: Vec<(String, Value)> = inputs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let want = run_dyn(&p, flow, &inputs, true);
        let got = run(&p, Engine::Vm, flow, &inputs, true);
        assert!(same(&want, &got), "{flow}: {want:?} / {got:?}");
        if flow != "together_ask" {
            let got = run(&linked, Engine::Vm, flow, &inputs, true);
            assert!(same(&want, &got), "{flow} linked: {want:?} / {got:?}");
        }
    }
}

/// The project of [`SRC`] but `together_ask` (a program that asks is not
/// linked) on its program written by `linked::write` and read back, as
/// `build.rs` links the selfhost programs' into prom (spec/typed.md
/// §6.50). The bytes are kept in a static, as in the binary.
fn linked_project() -> Project {
    fn src() -> String {
        let at = SRC.find("flow together_ask").expect("the flow that asks");
        let end = at + SRC[at..].find("\n\n").expect("its end");
        format!("{}{}", &SRC[..at], &SRC[end..])
    }
    fn whole() -> &'static Project {
        static WHOLE: std::sync::OnceLock<Project> = std::sync::OnceLock::new();
        WHOLE.get_or_init(|| project_of(&src()))
    }
    static BYTES: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    let bytes = BYTES.get_or_init(|| {
        let made = project_of(&src());
        let rt = Runtime::new(&made, &FirstOption);
        let prog = rt.typed_program();
        #[cfg(prom_native)]
        let kernel = super::tnative::linked::kernel_of(prog);
        #[cfg(not(prom_native))]
        let kernel = vec![];
        // Its TIR packed, as in a native build (spec/typed.md §6.67): read
        // when a flow first runs, unpacked then.
        super::linked::write(&rt, prog, &kernel, true, &[prog.flows.len()])
            .expect("a program to link")
    });
    let p = project_of(&src());
    p.shapes
        .link(crate::runtime::Linked::new(bytes, &[], None, whole));
    let linked = Runtime::new(&p, &FirstOption)
        .typed_program()
        .linked
        .is_some();
    assert!(linked, "the program read, not made");
    p
}

/// Lists of records given back by runs of one runtime, each run on a
/// thread of its own (spec/typed.md §6.40): the records made `Value`s
/// field by field (an optional field there and left out), a list given
/// back and dropped before the next run (its crossing let go at the start
/// of that run), one kept and given back again (its crossing kept), the
/// record blocks of an ended run's thread taken by the next. Small enough
/// for Miri.
#[test]
fn miri_crossings_let_go() {
    let p = project();
    let ai = FirstOption;
    let mut rt = Runtime::new(&p, &ai);
    rt.engine = Engine::Vm;
    rt.in_order = true;
    let f = rt.flow(0, "list_add").expect("a flow");
    let point = |x: i64, label: Option<&str>| {
        let mut f = vec![
            ("x".to_string(), Value::Int(x)),
            ("y".into(), Value::Int(2)),
        ];
        if let Some(l) = label {
            f.push(("label".into(), Value::text(l)));
        }
        Value::record(f.into_iter().collect())
    };
    let inputs = |items: Value| -> HashMap<String, Value> {
        [
            ("items".to_string(), items),
            (
                "p".to_string(),
                point(5, Some("a label longer than fourteen")),
            ),
        ]
        .into()
    };
    let mut kept = Value::list(vec![point(1, None)]);
    for i in 0..4 {
        // Dropped at once: nothing but the crossing holds it.
        let dropped = rt.run(0, f, inputs(Value::list(vec![point(i, None)])));
        let dropped = dropped.expect("a list");
        let Value::List(items) = &dropped else {
            panic!("{dropped:?}")
        };
        assert_eq!(items.len(), 3);
        drop(dropped);
        // Kept, then given again.
        kept = rt.run(0, f, inputs(kept)).expect("a list");
    }
    let Value::List(items) = &kept else {
        panic!("{kept:?}")
    };
    assert_eq!(items.len(), 9);
    let Value::Record(last) = &items[8] else {
        panic!("{kept:?}")
    };
    assert_eq!(last.get("x"), Some(&Value::Int(1)));
    assert_eq!(
        last.get("label"),
        Some(&Value::text("a label longer than fourteen"))
    );
    let Value::Record(first) = &items[0] else {
        panic!("{kept:?}")
    };
    assert_eq!(first.get("label"), None);
}

/// A tree of choices with fields given back by a run (spec/typed.md
/// §6.41): its blocks held once taken apart as they are made `Value`s
/// (texts moved, each block freed as it is read), a leaf held twice read
/// and let go, lists two records deep, an option without fields, optional
/// fields there and left out, each node's `kind` among its fields in the
/// order of their names. The same as the virtual machine, no block left.
/// Small enough for Miri.
const TAKEN: &str = r#"
node is one of:
    leaf has:
        text: text
        at: integer
    branch has:
        kids: list of node
        label: text
        weight: integer, optional
    first has:
        a: integer
    mark

shelf has:
    nodes: list of node
    words: list of text

pack has:
    top: node
    inner: shelf

flow packed depth as integer, gives pack:
    set twice to node.leaf { text: "a leaf held twice, longer than fourteen", at: 0 }
    set n to node.leaf { text: "ü", at: depth }
    for each i from 1 to depth:
        set kids to [node.first { a: i }, n, twice]
        if i mod 2 is 0:
            add node.mark to kids
            set n to node.branch { kids: kids, label: "level " + i as text, weight: i }
        else:
            set n to node.branch { kids: kids, label: "b" }
    set nodes to [twice, node.mark, node.branch { kids: [], label: "" }]
    finish with pack:
        top: n
        inner: shelf { nodes: nodes, words: ["a", "a word longer than fourteen bytes"] }
"#;

#[test]
fn miri_given_back_taken() {
    let (p, diags) = from_memory(&[("main.prom", TAKEN)]);
    assert!(diags.is_empty(), "{diags:?}");
    count_blocks(true);
    for depth in [0, 1, 3] {
        let inputs = [("depth".to_string(), Value::Int(depth))];
        let want = run_dyn(&p, "packed", &inputs, true);
        let got = run(&p, Engine::Vm, "packed", &inputs, true);
        assert!(same(&want, &got), "{depth}: {want:?} / {got:?}");
    }
}

/// A tree of choices with fields given to a run (spec/typed.md §6.42): each
/// record made typed by walking its fields beside those of its type, in
/// the order of their names (fields named before `kind`, after it, both;
/// optional fields there and left out; integers, texts and yes/no written
/// from the field alone), an option whose name is longer than a text kept
/// in place, an option without fields, and a record with a field its type
/// does not declare, which runs on the dynamic engine. The same as the
/// dynamic virtual machine, no block left. Small enough for Miri.
const GIVEN: &str = r#"
node is one of:
    leaf has:
        text: text
        at: integer
    branch has:
        kids: list of node
        label: text
        weight: integer, optional
        open: yes/no
    first has:
        a: integer
    a_long_option_name has:
        alpha: list of text
        zeta: integer, optional
    mark

shelf has:
    nodes: list of node
    words: list of text

pack has:
    top: node
    inner: shelf

flow packed depth as integer, gives pack:
    set twice to node.leaf { text: "a leaf held twice, longer than fourteen", at: 0 }
    set n to node.leaf { text: "ü", at: depth }
    for each i from 1 to depth:
        set kids to [node.first { a: i }, n, twice, node.a_long_option_name { alpha: ["x", "a word longer than fourteen bytes"], zeta: i }]
        if i mod 2 is 0:
            add node.mark to kids
            add node.a_long_option_name { alpha: [] } to kids
            set n to node.branch { kids: kids, label: "level " + i as text, weight: i, open: yes }
        else:
            set n to node.branch { kids: kids, label: "b", open: no }
    set nodes to [twice, node.mark, node.branch { kids: [], label: "", open: yes }]
    finish with pack:
        top: n
        inner: shelf { nodes: nodes, words: ["a", "a word longer than fourteen bytes"] }

flow weight_of n as node, gives integer:
    when n is "leaf":
        finish with n.at + length of n.text
    when n is "branch":
        set total to length of n.label + (n.weight otherwise 100)
        if n.open:
            set total to total + 1000
        for each k in n.kids:
            set weight_of to run weight_of with n: k
            set total to total + weight_of
        finish with total
    when n is "first":
        finish with n.a
    when n is "a_long_option_name":
        set total to n.zeta otherwise 7
        for each w in n.alpha:
            set total to total + length of w
        finish with total
    otherwise:
        finish with 1

flow weighed p as pack, gives integer:
    set total to run weight_of with n: p.top
    for each n in p.inner.nodes:
        set weight_of to run weight_of with n: n
        set total to total + weight_of
    for each w in p.inner.words:
        set total to total + length of w
    finish with total
"#;

#[test]
fn miri_given_adopted() {
    let (p, diags) = from_memory(&[("main.prom", GIVEN)]);
    assert!(diags.is_empty(), "{diags:?}");
    count_blocks(true);
    for depth in [0, 1, 3] {
        let inputs = [("depth".to_string(), Value::Int(depth))];
        let pack = run_dyn(&p, "packed", &inputs, true).expect("a pack");
        // The same pack, one leaf given a field its type does not declare.
        let Value::Record(r) = &pack else {
            panic!("{pack:?}")
        };
        let mut f: std::collections::BTreeMap<String, Value> =
            r.iter().map(|(n, v)| (n.to_string(), v.clone())).collect();
        let leaf = [
            ("kind", Value::Choice("leaf".into())),
            ("text", Value::text("t")),
            ("at", Value::Int(2)),
            ("extra", Value::Int(3)),
        ];
        let leaf = leaf.into_iter().map(|(n, v)| (n.to_string(), v)).collect();
        f.insert("top".into(), Value::record(leaf));
        let open = Value::record(f);
        for given in [pack, open] {
            let inputs = [("p".to_string(), given)];
            let want = run_dyn(&p, "weighed", &inputs, true);
            let got = run(&p, Engine::Vm, "weighed", &inputs, true);
            assert!(same(&want, &got), "{depth}: {want:?} / {got:?}");
        }
    }
}

/// Values shared by the branches of `together` that run at the same time
/// (spec/typed.md §4.5): lists, records, tables, choices with fields and
/// long texts that every branch reads, copies into values of its own, and
/// drops, many times over, while the others do the same. Their counts are
/// changed atomically once they are marked shared; each branch's own values
/// are counted without atomics. Same results as the virtual machine, no
/// block left; run under ThreadSanitizer too (spec/typed.md §4.6).
const SHARED: &str = r#"
entry has:
    name: text
    tags: list of text
    n: integer

holder has:
    all: list of entry
    by_name: table of entry
    first: entry
    note: text

event is one of:
    seen has:
        what: entry
    lost has:
        why: text

flow build n as integer, gives holder:
    set out to []
    set by_name to table of entry
    for each i from 1 to n:
        set e to { name: "an entry with a long name, number " + i as text, tags: ["a tag long enough to be counted", i as text], n: i }
        add e to out
        set by_name[e.name] to e
    finish with { all: out, by_name: by_name, first: out[1], note: "a note long enough to be counted" }

flow keep h as holder and round as integer, gives integer:
    set kept to []
    set events to []
    for each e in h.all:
        add e to kept
        add e with n: e.n + round to kept
        add event.seen { what: e } to events
        add event.lost { why: h.note } to events
        add { name: e.name, tags: e.tags + [h.note], n: round } to kept
    set total to 0
    for each e in kept:
        set total to total + e.n + count of e.tags
    for each v in events:
        when v is seen:
            set total to total + v.what.n
        when v is lost:
            set total to total + length of v.why
    finish with total

flow look h as holder, gives integer:
    set total to 0
    for each e in h.all:
        set found to h.by_name[e.name]
        if found is not missing:
            set total to total + found.n
    finish with total + h.first.n

flow stress n as integer and rounds as integer, gives integer:
    set h to run build with n: n
    set total to 0
    for each round from 1 to rounds:
        set fresh to run build with n: round
        together:
            set a to run keep with h: h, round: round
            set b to run keep with h: fresh, round: round
            set c to run look with h: h
            set d to run keep with h: h, round: round + 1
            set e to { all: h.all + fresh.all, by_name: h.by_name, first: fresh.first, note: h.note }
        set total to total + a + b + c + d + count of e.all
    finish with total
"#;

#[test]
fn values_shared_by_branches_that_run_at_once() {
    let (p, diags) = from_memory(&[("main.prom", SHARED)]);
    assert!(
        diags.is_empty(),
        "{:?}",
        diags.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
    let errors: Vec<String> = crate::selfhost::problems_of(&p)
        .iter()
        .filter(|d| d.severity == crate::diag::Severity::Error)
        .map(|d| d.message.clone())
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
    count_blocks(true);
    {
        let rt = Runtime::new(&p, &FirstOption);
        let prog = rt.typed_program();
        let f = prog
            .flows
            .iter()
            .find(|f| f.tir.name == "stress")
            .expect("stress");
        assert_eq!(f.mode, Mode::Together);
        assert!(!f.tir.together_reads[0].is_empty());
    }
    let (n, rounds) = if cfg!(miri) { (3, 2) } else { (200, 30) };
    let inputs: Vec<(String, Value)> = vec![
        ("n".into(), Value::Int(n)),
        ("rounds".into(), Value::Int(rounds)),
    ];
    // Under Miri, against the typed VM running the branches in turn (the
    // virtual machine's frames are not for Miri).
    let want = if cfg!(miri) {
        run(&p, Engine::Vm, "stress", &inputs, true)
    } else {
        run_dyn(&p, "stress", &inputs, false)
    };
    assert!(want.is_ok(), "{want:?}");
    for in_order in [false, true] {
        let got = run(&p, Engine::Vm, "stress", &inputs, in_order);
        assert!(
            same(&want, &got),
            "in order: {in_order}\n  vm:    {want:?}\n  typed: {got:?}"
        );
    }
    count_blocks(false);
}

/// `integer_of`'s quick way (a sign and at most 18 digits) gives what the
/// general number reader gives, whole numbers only, on every text near it.
#[test]
fn integers_read_quickly_are_those_numbers_read() {
    let mut texts: Vec<String> = [
        "",
        "-",
        "+",
        "0",
        "-0",
        "00",
        "007",
        "-007",
        "1_000",
        "1.5",
        "1.",
        ".5",
        "-.5",
        "+5",
        " 5",
        "5 ",
        "12a",
        "a12",
        "٣",
        "1e5",
        "--1",
        "9223372036854775807",
        "-9223372036854775808",
        "9223372036854775808",
        "-9223372036854775809",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for k in 1..=21 {
        let nines = "9".repeat(k);
        let ones = "1".repeat(k);
        texts.extend([
            nines.clone(),
            format!("-{nines}"),
            ones.clone(),
            format!("-{ones}"),
        ]);
        texts.push(format!("{}0", "1".repeat(k)));
    }
    for t in texts {
        let want = match crate::runtime::number_of(&t) {
            Some(Value::Int(n)) => Some(n),
            _ => None,
        };
        assert_eq!(super::kernel::integer_of(&t), want, "{t:?}");
    }
}
