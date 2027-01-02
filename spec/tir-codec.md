# The lowered program as bytes (TIR codec)

A *lowered program* is everything a run needs of a project once it has been
read, checked and lowered: each module's declarations (what `src/decls.rs`
holds), the type table the typed IR names, the typed IR (TIR,
[typed.md](typed.md) §2) of every flow with its ownership explicit, and every
flow lowered with every value `dyn` (typed.md §6.74). Whoever has one runs the
project without its syntax tree and without lowering anything.

This file is the format, byte for byte. It is written so that a second
implementation, the lowering to be written in prom (PROM-156 step 7), can
produce bytes that the Rust reader takes, and so that every reader refuses
what is not such bytes rather than reading it into a crash.

Who writes and reads it (typed.md §6.79):

- `prom build` writes one into each executable it makes (§8), which runs it:
  the executable lowers nothing at start.
- The typed program alone (§6) is what the project's cache keeps between
  processes (`.prom-cache/typed/`, typed.md §6.10), now for programs that ask
  too.
- The declarations alone (§5) are what the selfhost image linked into `prom`
  and into the browser playground holds for each selfhost file (§8).
- The TIR of a flow (§7) is also what the selfhost image holds for each flow
  (typed.md §6.50, §6.67), there without questions.

The Rust code: `src/runtime/tir/lowered.rs` (the container, §3, and §6.2),
`src/runtime/tir/keep.rs` (the type table, the typed program, the TIR),
`src/decls/codec.rs` (the declarations), `src/cache/bytes.rs` (the
primitives), `src/cache/value_codec.rs` (values, §7.6).

## 1. Versions

- The container (§3) has its own version, `1`, after its magic text.
- The type table, the typed program and the TIR share one version, written
  first in the type table (§4): `6` (`keep::FORMAT`). Version 6 added each
  flow's questions and whether its ownership is explicit (§7.10, §7.11),
  and is the first to name `bytes` (type 13, kernel functions 36 to 51,
  values of kind 10: typed.md §6.77), and of outcomes and system problems
  (types 14 and 15, kernel functions 52 and 53, `typename` 5: typed.md
  §6.81), of folder entries and file details (types 16 and 17) and of the
  operations of the system 4 to 42 (typed.md §6.83), and of tables keyed by
  integers and `set item` (type 18, kernel function 54, `typename` 6,
  values of kind 11: typed.md §6.85);
  versions 1 to 5 were only ever read by the build of prom that wrote them.
- A reader takes one version of each and refuses any other. Changing any
  layout below changes the version.
- A lowered program is also tied to the build of prom that made it: an
  executable checks that it was linked against the runtime of the same build
  (`PROM_NATIVE_BUILD`), and the project's cache keys its entries by the
  build. Two builds that agree on these versions still never read each
  other's bytes there; the versions are a guard, not a promise of
  compatibility.

## 2. Primitives

Every item is made of these, written one after the other with nothing
between them, no alignment and no padding:

| Name | Bytes |
|---|---|
| `u8` | one byte |
| `bool` | one byte, `0` (no) or `1` (yes); any other byte is refused |
| `uint` | an unsigned number in LEB128: seven bits at a time, lowest first, the high bit of each byte set when more follow; at most 10 bytes and at most 2^64 − 1. A writer writes the shortest form; a reader takes any form that fits |
| `u32` | a `uint` that must be below 2^32 (a register, a block, a type, ...) |
| `int` | a signed 64-bit number, zigzagged (`(n << 1) ^ (n >> 63)`), then as a `uint` |
| `f64` | the 8 bytes of an IEEE 754 double, little endian |
| `str` | a `count` of bytes, then that many bytes of UTF-8; text that is not UTF-8 is refused |
| `count` | a `uint` that says how many items follow. Each item takes at least one byte, so a count above the number of bytes left is refused before anything is read |
| `list T` | a `count`, then that many `T` |
| `opt T` | `u8` `0` (none), or `u8` `1` then a `T`; any other byte is refused |
| `bytes` | a `count` of bytes, then that many bytes: a part read by its own reader, which must use every byte of it |

A text that is a fixed magic word is written as a `str`.

Only `f64` and the checksum (§3) have a fixed width; everything else is
LEB128. For a writer in prom (with the `bytes` type of typed.md §6.77, or a
list of integers 0 to 255), a `uint` is a loop of `and 127`, `shift right 7`
and `or 128` on integers as bits (typed.md §6.75); counts always come before
their items, so every part can be written in one pass once its items are
known (a part that is a `bytes` is written apart, then its length, then it).

## 3. The container

```
str      magic        "prom lowered program"
uint     version      1
8 bytes  checksum     u64, little endian: sum(body), below
body:
  list module
  bytes    typed      the typed program (§6)
  bytes    dynamic    the flows lowered with every value `dyn` (§6.2)

module:
  str      file       the module's file from the project's folder, with `/`
                      ("billing.prom", "support/billing.prom")
  bytes    decls      its declarations (§5)
```

A writer writes the modules in the order of the project (the order its
loader numbers them, which is the number every module reference below uses:
a record type, a call, a flow); a reader finds each module's declarations by
its file, and refuses a file there twice, a file that is not a module of the
project, and a module of the project with no declarations there.

**The checksum** (`cache::bytes::sum`) of the body, `b`, `n` bytes long,
all arithmetic on 64-bit words wrapping:

```
K = [0x9e3779b97f4a7c15, 0xc2b2ae3d27d4eb4f, 0x165667b19e3779f9, 0x85ebca77c2b2ae63]
mix(h, w, k) = rotate_left((h xor w) * k, 29)
lanes = K
for each whole block of 32 bytes of b, in order:
    for i in 0..4: lanes[i] = mix(lanes[i], word i of the block (8 bytes, little endian), K[i])
h = n * K[0]
for i in 0..4: h = mix(h, lanes[i], K[1])
for each whole 8-byte word left after the blocks: h = mix(h, word, K[2])
for each byte left after those: h = mix(h, byte, K[3])
sum = h xor (h >> 32)
```

A reader checks the magic, the version and the checksum before anything
else, so bytes that were cut or changed anywhere are refused at once, and a
part read later (the dynamic flows are read only when one first runs, §6.2)
was damaged by chance only if the checksum missed it. The body must be used to its last byte.

## 4. The type table

The first thing of the typed program (§6), and of the selfhost image's
program (typed.md §6.50):

```
uint       version      6
list type               the table: the type numbered k is the k-th
list (u32 type, list field)              the fields of each record type
list (u32 type, list (str option, list field))   the options of each choice with fields
list u32                which record types are closed (typed.md §6.35)

field: str name, u32 type, bool optional
```

`type`, by its first byte:

| Tag | Type | Then |
|---|---|---|
| 0 | `dyn` | |
| 1 | integer | |
| 2 | number | |
| 3 | yes/no | |
| 4 | text | |
| 5 | missing | |
| 6 | nothing | |
| 7 | list of | `u32` the item's type |
| 8 | table of | `u32` the value's type |
| 9 | optional | `u32` the type |
| 10 | a record type | `uint` its module, `uint` its place among the module's declarations |
| 11 | a choice | `opt (uint module, uint place)` where it is declared (none for `one of a, b` written in place), `list str` its options |
| 12 | a structural record | `list (str name, u32 type)` |
| 13 | bytes (typed.md §6.77) | |
| 14 | outcome of (typed.md §6.81) | `u32` the type of its value |
| 15 | system problem (typed.md §6.81) | |
| 16 | folder entry (typed.md §6.83) | |
| 17 | file details (typed.md §6.83) | |
| 18 | table of, keyed by integers (typed.md §6.85) | `u32` the value's type |
| 19 | command (typed.md §6.90) | |
| 20 | finished command (typed.md §6.90) | |

Refused (`Types::from_table`): a type there twice, a list, table, optional,
outcome or structural record that names a type not before it in the table (a writer
puts the types a type names first, as interning does), fields or options of a type not in the table or naming
one. A table read back is checked against the project's declarations before
it is used (`keep::types_declared`): every record type and declared choice
is that kind of declaration at that place, and every record type has its
fields.

## 5. Declarations

One module's declarations (`decls::ModuleDecls`), one for each declaration of
its file in order, so a declaration's place is its position in this list:

```
list decl
```

`decl`, by its first byte:

| Tag | Declaration | Then |
|---|---|---|
| 0 | `use` | `str` the module's path (`/support/billing`), `str` the name it is known by here |
| 1 | a record type | `str` name, `list fieldshape` |
| 2 | a choice | `str` name, `list (str label, opt str description, opt list fieldshape)`: an option's fields when it carries some |
| 3 | `knowledge` | `str` name, `str` the file as written |
| 4 | a flow | `str` name, `list (str name, typename)` its inputs (the type of its name when none is written), `opt typename` what it gives, `bool` whether that is optional, `list str` the names of the questions it asks, in the order they are written |
| 5 | a test | below |

```
fieldshape: str name, typename, bool optional, opt str description

test:
  str                       name
  opt str                   the flow named (`for handle`)
  list (str name, lit)      the inputs
  list pretend              the `pretend` lines
  opt expect                `expect steps:` or `expect stop:`
  opt lit                   `expect result:`
pretend:  list str (the question, as dotted parts), list lit (its values)
expect:   u8 1, list (list str) (each step, as dotted parts)
        | u8 2, lit           (the stop)
```

(`expect` is an `opt` whose present form is tagged 1 or 2 instead of 1.)

`typename`, a type as written (`decls::TypeName`), by its first byte:
`0` a name, `list str` its dotted parts; `1` yes/no; `2` `list of`, then a
`typename`; `3` `one of`, `list str` the answers; `4` `table of`, then a
`typename`; `5` `outcome of`, then a `typename`; `6` `table of ... by
integer`, then a `typename`.

`lit`, a value written in a test (`decls::Lit`), by its first byte:

| Tag | Value | Then |
|---|---|---|
| 0 | a whole number | `int` |
| 1 | a number | `f64` |
| 2 | text | `str` |
| 3 | yes/no | `bool` |
| 4 | `missing` | |
| 5 | a bare name (an answer) | `str` |
| 6 | `-x` | `lit` |
| 7 | a list | `list lit` |
| 8 | a record | `opt (list str)` the type written, `list (str name, lit)` |
| 9 | a dotted name | `list str` |
| 10 | anything else, which a test cannot use | |

A `typename` or a `lit` nested more than 256 deep is refused (the reader
recurses). The declarations of a module are checked against the program by
what reads it (§6.1).

## 6. The typed program

```
type table (§4)
list flow
flow:
  uint       module
  uint       place among the module's declarations
  bool       whether the checker found its types may not hold (W0280)
  list bool  its signature: whether it takes (yes) or borrows each input
  bytes      its TIR (§7), ownership explicit
```

### 6.1 What reading it checks

Each flow's TIR is read (§7) and verified as lowering verifies it
(`Verifier`, with its count balance and each call giving its inputs as the
flow it runs takes them: `Runtime::verify_one`), every one of them with its
ownership explicit. Then, against the project (`keep::flows_of_project`):

- the flows are the project's flows, in order (every flow of every module
  that is lowered, typed.md §6.64), by module and place;
- every call runs one of them, with as many values as it has inputs;
- each input's shape and each question's shape and documents are made again
  from the project's declarations (§7.10): an input said to have a shape
  must get one, and one said to have none must get none;
- how each flow runs (typed.md §6.74) is worked out again, and the record
  types the flows close are those the table says are closed.

Anything else is refused: an executable says its program cannot be read,
and the cache's entry is a miss (the program is made again).

### 6.2 The flows lowered with every value `dyn`

Only in the container (§3):

```
list (uint module, uint place, bytes TIR)
```

Each flow of the typed program lowered on its own with every value `dyn`
(`Runtime::tir_lowered` with `dynamic`), with the typed program's layouts,
before ownership: its TIR (§7) says its ownership is not explicit. A flow is
there once. When a flow first runs with every value `dyn` (one that does not
run typed, or every flow under `PROM_EVERY_FLOW_DYN=1`), its program is made
of these, the flows it runs found in turn as lowering finds them, then their
constants pruned, their exactness worked out, their ownership made explicit
and verified, as if they had just been lowered (`Runtime::tir_dynamic_from`).

This part is read only then, so the checks of §6.1 cannot refuse it when
the program starts. What reads it refuses, at that run, bytes that are not
such flows (only bytes made to pass the checksum can be): each flow's TIR
must be whole (§7), there once and not owned, each flow found must be
there, each is verified before anything else reads it and again once its
ownership is explicit, and its inputs' shapes are checked as in §6.1. The
run then stops with the error ``the program in this executable cannot be
read: <why>; build it again with `prom build` ``, which an executable prints
as `error: ...` and exits with 1, as it does for any error of a run.

## 7. The TIR of a flow

The fields of `tir::Tir`, in this order (every register, block, constant,
text, list, record, call, question, switch, `together` and unwind is named by
its number in its list):

```
str     the flow's name
list reg
u32     the size of its frame, in bytes
list u32           its inputs (registers)
u32     the type it gives
list block
list konst         constants
list str           texts (messages, field names)
list (list u32)    lists of registers (arguments)
list record        records made
list call          the flows it runs
list switch
list (list (u32 register, u32 block))   the branches of each `together`
list (list u32)    the registers each `together` reads
uint    how many rounds a `repeat` may run at most
bridge
list (str reason, uint how many)        why each `dyn` operation was made
u32     the type `dyn`
list (list (u32 register, u32 field))   unwinds
uint, uint         the size of the flow before ownership (instructions, blocks)
uint    blocks added on edges
u32     the flow it was renamed from
list ask           its questions (version 6)
bool    whether its ownership is explicit (version 6)
```

The reader uses every byte of a flow's TIR, and refuses a type that is not
in the table: a register's, what the flow gives, its bridge's inputs and
result, `dyn`, and each call's inputs and result.

### 7.1 Registers

```
reg: u32 type, u32 its place in the frame, u8 role, opt str name, u8 own
role: 0 input, 1 variable, 2 present (whether an optional holds a value), 3 item (of a loop), 4 temporary
own:  0 bytes (not counted), 1 owned, 2 borrowed
```

### 7.2 Blocks

```
block: list inst, term, list u32 (the unwinds the block runs if it fails)
```

### 7.3 Instructions

An instruction is its tag, then its operands, each a `u32` (a flag is `0` or
`1`; anything else is refused), in the order listed; four kinds have a
last part of their own (§7.4).

| Tag | Instruction | Operands |
|---|---|---|
| 0 | `Const` | dst, constant |
| 1 | `Copy` | dst, src |
| 2 | `Move` | dst, src |
| 3 | `Convert` | dst, src, how (0 integer to number, 1 to optional, 2 widen), move? |
| 4 | `Narrow` | dst, src, why (text), move? |
| 5 | `ToDyn` | dst, src |
| 6 | `FromDyn` | dst, src, then a `why` |
| 7 | `Int` | op, dst, a, b; op: 0 add, 1 sub, 2 mul, 3 div, 4 rem, 5 step, 6 and, 7 or, 8 xor, 9 shl, 10 shr, 11 rotl, 12 rotr, 13 wrapping add, 14 wrapping sub, 15 wrapping mul |
| 8 | `Num` | op (0 add, 1 sub, 2 mul, 3 div), dst, a, b |
| 9 | `Neg` | dst, a |
| 10 | `ICmp` | cmp, exact?, dst, a, b |
| 11 | `NCmp` | cmp, dst, a, b |
| 12 | `Eq` | dst, a, b, not? |
| 13 | `Not` | dst, a |
| 14 | `IsMissing` | dst, src |
| 15 | `IsOption` | dst, src, option |
| 16 | `Len` | dst, src |
| 17 | `Kernel` | dst, args (list), then a `kfn` |
| 18 | `Record` | dst, record |
| 19 | `Field` | dst, src, field |
| 20 | `Take` | dst, src, field |
| 21 | `OptionField` | dst, src, option, field, check? |
| 22 | `With` | dst, src, field, value, once? |
| 23 | `List` | dst, items (list) |
| 24 | `Index` | dst, list, at |
| 25 | `ItemAt` | dst, list, at |
| 26 | `Push` | list, value, once? |
| 27 | `TableGet` | dst, table, key |
| 28 | `TableHas` | dst, table, key |
| 29 | `TableSet` | table, key, value, name (text), once? |
| 30 | `TableRemove` | table, key, once? |
| 31 | `Call` | dst, call |
| 32 | `Ask` | dst, question |
| 33 | `Together` | together |
| 34 | `Tick` | counter, message (text) |
| 35 | `Dyn` | dst, args (list), then a `dynop` |
| 36 | `Dup` | src |
| 37 | `Drop` | src |
| 38 | `DropField` | src, field |
| 39 | `Lift` | dst, src, field |
| 40 | `Deep` | how many levels more |
| 41 | `Reserve` | list, lo, hi, times |

`cmp`: 0 `=`, 1 `≠`, 2 `<`, 3 `≤`, 4 `>`, 5 `≥`.

### 7.4 The last parts of `FromDyn`, `Kernel` and `Dyn`

`why` (what a value from `dyn` is checked for): `u8` kind, `u32` n; kind
0 a value, 1 an answer, 2 a condition, 3 a need (n), 4 an input (n), 5 the
result.

`kfn` (a kernel function): `u8` function, `u32` argument (0 but where
said): 0 join texts, 1 join lists, 2 keys, 3 sum (field n), 4 read a file,
5 first, 6 last, 7 part of a text, 8 part of a list, 9 sort, 10 sort by (field
n), 11 characters, 12 trim, 13 lower, 14 upper, 15 lines, 16 starts with,
17 ends with, 18 contains, 19 split, 20 join, 21 text of, 22 number of,
23 integer of, 24 is a letter, 25 is numeric, 26 is a mark, 27 normalize,
28 decompose, 29 character of, 30 list has, 31 character code, 32 character
codes, 33 position, 34 unsigned text, 35 hex; on bytes (typed.md §6.77):
36 bytes of a text, 37 bytes of a list, 38 text of bytes, 39 hex of bytes,
40 digest, 41 byte at, 42 part of bytes, 43 join bytes, 44 starts with,
45 ends with, 46 contains, 47 position, 48 an integer at (kind n), 49 an
integer as bytes (kind n), 50 add a byte, 51 set an integer at (kind n);
outside the program (typed.md §6.81): 52 an operation of the system (n
below), 53 `or stop`; 54 set an item of a list (typed.md §6.85); 55 an
operation of raw memory or a call to C (n below; spec/system.md §14,
typed.md §6.95).
The same numbers name the kernel functions to the machine code
(`keep::kfn_code`).

A kind of integer of fixed width (`runtime::bytes::IntKind::code`) is
n = width in bytes (1, 2, 4 or 8) + 16 if signed + 32 if a float + 64 if
big endian + 128 if its order is written. Refused: n of 256 or more, another
width, a float of 1 or 2 bytes or not signed, big endian without its order.

An operation of the system (`runtime::system::Op::code`) is n = 2 × the
operation + 1 if it is tried (`try`, giving an outcome). The operations
(typed.md §6.81, §6.83, §6.88, §6.90, §6.92), with the values each takes:

| Operation | Written | Takes |
|---|---|---|
| 0 | `read file p` | p |
| 1 | `read text of file p` | p |
| 2 | `read bytes of file p` | p |
| 3 | `file p exists` | p |
| 4 | `folder p exists` | p |
| 5 | `entries of folder p` | p |
| 6 | `details of file p` | p |
| 7 | `p resolved` | p |
| 8 | `p is an absolute path` (never tried) | p |
| 9 | `folder part of p` (never tried) | p |
| 10 | `name part of p` (never tried) | p |
| 11 | `path parts of p` (never tried) | p |
| 12 | `project folder` (never tried) | |
| 13 | `current folder` (never tried) | |
| 14 | `temporary folder` (never tried) | |
| 15 | `user cache folder` (never tried) | |
| 16 | `time now` (never tried) | |
| 17 | `clock now` (never tried) | |
| 18 | `n random bytes` | n |
| 19 | `write v to file p` | v, p |
| 20 | `write v to file p, private` | v, p |
| 21 | `append v to file p` | v, p |
| 22 | `make folder p` | p |
| 23 | `make folder p, private` | p |
| 24 | `move file a to b` | a, b |
| 25 | `move folder a to b` | a, b |
| 26 | `copy file a to b` | a, b |
| 27 | `delete file p` | p |
| 28 | `delete folder p` | p |
| 29 | `delete all of folder p` | p |
| 30 | `touch file p` | p |
| 31 | `hold lock on file p:` taken (never tried) | p |
| 32 | `hold lock on file p, if free:` taken (never tried) | p |
| 33 | the lock on `p` let go (never tried) | p |
| 34 | `open file p for reading` | p |
| 35 | `open file p for writing` | p |
| 36 | `open file p for appending` | p |
| 37 | `write v to s` | v, s |
| 38 | `read line from s` | s |
| 39 | `read up to n bytes from s` | n, s |
| 40 | `read all of s` | s |
| 41 | `flush s` | s |
| 42 | `close s` | s |
| 43 | `program arguments` (never tried) | |
| 44 | `program path` (never tried) | |
| 45 | `environment variable n` | n |
| 46 | `environment variables` (never tried) | |
| 47 | `standard input` (never tried) | |
| 48 | `standard output` (never tried) | |
| 49 | `standard error` (never tried) | |
| 50 | `s is a terminal` (never tried) | s |
| 51 | `exit with code n` (never tried) | n |
| 52 | `run command c` | c |
| 53 | `run command c, waiting at most n` | c, n |
| 54 | `start command c` | c |
| 55 | `wait for p` | p |
| 56 | `wait for p, waiting at most n` | p, n |
| 57 | `end process p` (never tried) | p |
| 58 | `channel of X` (never tried) | |
| 59 | `channel of X, holding n` (never tried) | n |
| 60 | `send v to c` | v, c, where |
| 61 | `receive from c` (never tried) | c, where |
| 62 | `receive from c, waiting at most n` | c, n, where |
| 63 | `wait for t`, on a task | t, where |
| 64 | `shared v` (never tried) | v |
| 65 | `snapshot of c` (never tried) | c |
| 66 | `change c as x:` taken (never tried) | c |
| 67 | the end of `change c as x:` (never tried) | the hold, x |
| 68 | the tasks of a flow, as it starts (never tried) | |
| 69 | waiting for the tasks of a flow, as it finishes (never tried) | the tasks, where |
| 70 | `listen on a` | a |
| 71 | `local address of l` (never tried) | l |
| 72 | `accept from l` | l |
| 73 | `accept from l, waiting at most n` | l, n |
| 74 | the next connection of `for each c in l:` (never tried; missing once `l` is closed) | l |
| 75 | `connect to a` | a |
| 76 | `connect to a, waiting at most n` | a, n |
| 77 | `close writing of s` | s |
| 78 | `write v to s, waiting at most n` | v, s, n |
| 79 | `read line from s, waiting at most n` | s, n |
| 80 | `read up to n bytes from s, waiting at most m` | n, s, m |
| 81 | `read all of s, waiting at most n` | s, n |

`where` is a text, `` `f` (line n) ``, that names the wait in the message of
a deadlock (spec/system.md §12, *As built (S8)*).

Refused: n of 164 or more, and n odd (tried) for an operation never tried.
A stream (`s`, a connection too), a process (`p`), a listener (`l`), a
channel (`c`), a task (`t`) and a shared cell are `dyn` values: they have no type code of their own. `start run f
with ...` is a built-in on `dyn` values (`dynop` 10), named `start run`
(the flow, as an integer: its module × 2³² + its declaration, then the
values of its inputs) or `start run in` (the same after the tasks of the
flow that starts it, for a task on a line of its own).

An operation of raw memory (`runtime::raw::Raw::code`) is n = the
operation + 256 × m, m a kind of fixed width as above (never with its
order written, never a float for 3 to 5), a type, or 0 where none is
said; for 3 to 6, + 65536 × the memory order written after it (spec/
system.md §14.3): 0 none (sequentially consistent), 1 `relaxed`, 2
`acquire`, 3 `release`, 4 `acquire and release` (never 1 for 6):

| Operation | Written | Takes | m |
|---|---|---|---|
| 1 | `<kind> at address a` | a | the kind |
| 2 | `set <kind> at address a to v` | a, v | the kind |
| 3 | `atomically add n to <kind> at address a` | n, a | the kind |
| 4 | `atomically swap n into <kind> at address a` | n, a | the kind |
| 5 | `atomically exchange <kind> at address a from x to y` | a, x, y | the kind |
| 6 | `fence` | | |
| 7 | `allocate n bytes aligned to a` | n, a | |
| 8 | `free a` | a | |
| 9 | `copy n bytes from address a to address b` | n, a, b | |
| 10 | `address of v` | v (text or bytes) | |
| 11 | `bytes at address a, n of them` | a, n | |
| 12 | the end of an `unsafe:` block | the variables whose address it took | |
| 13 | `<record> at address a` | a, the layout | the record type |
| 14 | `set <record> at address a to r` | a, r, the layout | |
| 15 | the run of a `foreign` flow | the signature, its inputs | 0 nothing, 1 an integer, 2 a number |

`address` is the kind of a signed 64-bit integer. A layout is a text: each
field's name, kind and offset, separated by `\u{1}`, the fields by
`\u{2}`, then `\u{3}` and the size. A signature is a text: the C
function's name, its library (empty for the C library), the kinds of its
inputs (separated by `\u{2}`) and the kind it gives (empty for nothing),
separated by `\u{1}`. A flow run with every value `dyn` runs each by the
name the parser gives it (`dynop` 10, spec/ast.md): `address of`, `keep
alive` (12), `foreign` (15), and the record operations as `<record> at
address` and `set <record> at address`.

`dynop` (an operation on `dyn` values): `u8` op, then for ops 4 and 6 a
`binop` (`u8`: 0 or, 1 and, 2 `=`, 3 `≠`, 4 `<`, 5 `≤`, 6 `>`, 7 `≥`, 8 `+`,
9 `-`, 10 `*`, 11 `/`), else a `u32` n: 0 field (text n), 1 index, 2 has,
3 add, 4 arithmetic, 5 negate, 6 compare, 7 in, 8 is text (n), 9 is missing,
10 built-in (n), 11 record (n), 12 list, 13 with (n), 14 push (n), 15 set an
entry (n), 16 remove (n), 17 an input (n).

### 7.5 Terminators

A tag, then `u32` operands: 0 `Jmp` block; 1 `Br` cond, then-block,
else-block; 2 `Switch` src, switch; 3 `Ret` src; 4 `Yield` src; 5 `Stop`
src; 6 `Fail` message (text); 7 `NoMatch` src.

### 7.6 Constants

```
konst, by its first byte:
  0 int        1 f64        2 bool       3 str
  4 missing    5 nothing    6 u32 (an option of a choice)
  7 an empty list            8 an empty table
  9 bytes: a value (`cache::value_codec`)
```

A value (tag 9): `u8` kind, then: 0 text `str`; 1 whole number `int`; 2
number `f64`; 3 no; 4 yes; 5 missing; 6 a list, `list value`; 7 a record,
`count`, then each field as a name and a value, in the order of their
names, each once, a name being a `uint` k: the k-th name of this value
when it was met before, else (k is the number of names met so far) followed
by its `str`; 8 an answer of a choice, `str`; 9 a table, `list (str key,
value)`, each key once; 10 bytes, a `count` then that many bytes; 11 a
table keyed by integers, as 9 with each key the decimal text of an
integer (`-7`, `42`). Nested at
most 4,000 deep.

Bytes have no constant of their own: `empty bytes` is the constant text
`""` (tag 3) in a register of type bytes, which have the layout of text.

### 7.7 Records, calls and switches

```
record: opt u32 (the option of a choice with fields it is),
        list (opt u32) (for each field in order, the register it takes, or none)
call:   uint module, uint place, str the flow's name, list u32 arguments,
        list bool (whether each argument is given owned),
        list u32 (the type of each input), u32 the type it gives,
        u32 how many levels deeper it runs
switch: list case, u32 the default block
case:   u8 0, u32 an option of a choice, u32 block
      | u8 1, str a text, u32 block
```

### 7.8 The bridge

How a caller with every value `dyn` runs the flow (typed.md §3.9):

```
str   the flow's name
list (str name, u32 type, bool shaped)   its inputs
u32   the type it gives
```

`shaped` says whether today's check of a value given to that input has a
shape; the shape itself is made again when the program is read (§6.1).

### 7.9 Unwinds

What a block that fails drops, part by part: each part a register and a
field of it.

### 7.10 Questions (version 6)

```
ask:
  str        the question's name
  str        its prompt
  typename   the type written after `answer is` (§5)
  opt str    the model named with `using`
  list str   the documents given with `with`, each as its dotted name as written
  bool       whether a `when` with `otherwise` follows it
  list (str name, u32 register)   the values it is asked about
  bool       whether they were given (`about ...`) rather than the inputs
```

What a question is told is worked out from the project when the TIR is read,
as lowering worked it out (`keep::asks_of_project`): the shape of the
answer, from the type written and the module's declarations
(`Runtime::schema`), and the file of each document, from the module's
`knowledge` lines and the project's documents (`Runtime::document_path`).
So bytes kept for a project whose documents changed since find the files of
today's.

### 7.11 Whether ownership is explicit (version 6)

`1` for the flows of the typed program (§6), which must have it; `0` for the
flows lowered with every value `dyn` (§6.2), which must not.

## 8. Where it is carried

**An executable made by `prom build`** holds, as `prom_program`:

```
str   "prom-program 5"
str   the build of prom that made it (`PROM_NATIVE_BUILD`)
str   the entry file, from the project's folder, with `/`
str   the flow to run
list (str file, str text)       the project's files: prom.toml, the modules, the documents
list (flow, list flow)          the flows each flow runs (`--estimate`)
bool, list str                  whether only some modules are lowered, and which (by module name)
bytes                           the lowered program (§3)
flow: str module name (`/billing`), str flow name
```

At start it makes the project of the files with each module's declarations
from the lowered program and no tree (a module of the files with no
declarations there, or declarations for a file that is not a module of the
project, refuses it), then reads and checks the typed program (§6.1). Any
refusal prints `<name>: the program in this executable cannot be read: <why>`
and exits with 1; the flows lowered with every value `dyn` are refused when
a run first needs them (§6.2). The machine code compiled ahead of time is found by each
flow's fingerprint, as before (typed.md §6.2.1).

What the project may read outside it (`[permissions]`, spec/system.md §7)
travels in its `prom.toml`, among the files, and nothing else needs it: an
executable reads only the copies of the project's files it holds, and
refuses any other path, granted or not, as `read file` always has (typed.md
§6.81). The checker's facts about options (narrowing) and what each flow
does outside the program (`system reads files`) are not lowered: the TIR
holds their result, the checks (`IsOption`, `OptionField`) and the kernel
functions above.

**The selfhost image** (`selfhost.image`, typed.md §6.50, format 7) holds,
for each selfhost file, its declarations (§5) where it held a tree of them:
the flows without their bodies, the types of inputs and what flows give left
out, the descriptions of fields and options left out, as before; decoded the
first time the module's declarations are read.

**The project's cache** keeps the typed program (§6) of a project between
processes (typed.md §6.10), its type table first, read on a thread of its own
while the project is checked; a program that asks is kept too.

## 9. Flow types (PROM-169, PROM-176)

What `selfhost/lower.prom` gives Rust (`flow_types`, spec/typed.md §6.82):
the types a project's flows are lowered with, worked out in prom from the
parser's trees and the checker's log of types, and since version 2 the
TIR of each flow it lowers itself (spec/typed.md §6.87). It is not kept
anywhere: Rust reads it at once (`prom_types::decode`) into the same
`Types` the Rust replay of the log makes (`prom_types::types`, then
`Types::finish_flow` for each flow), and lowers with it.

```
str      magic        "prom flow types"
uint     version      2
         the type table, as §4 writes it (its own version, 6, first);
         no record type closed
list flow             every flow of the project, in the order of the
                      modules, then of their declarations

flow:
  uint     module       its module's number
  uint     place        its place among the module's declarations
  bool     unsound      the checker found a value that is not what its type says
  list (str name, u32 type)    its inputs, in order
  u32      gives        what it gives
  list (str name, u32 type)    the type of each variable after the joins,
                                each name once
  list str              the names the flow makes, in the order it first
                        makes them
  list (uint value, u32 type)   the type of each value typed, by number,
                                numbers rising
  list (uint statement, u32 type)  the answer of each `ask`, by the
                                   statement's number, rising
  list uint             the values (by number, rising) that may be read
                        before they are set
  list uint             the statements (by number, rising) that make a
                        variable that may still be unset
  list run              what each `run` and `hand over to` sets

run:
  bool     is_run       yes: a `run` value, then its value's number;
                        no: a `hand over to`, then its statement's number
  uint     number
  list uint             the names it sets, each by its place in the list of
                        names the flow makes, in order

then (version 2):
list lowered          every flow of the project again, in the same order

lowered:
  uint     module       its module's number
  uint     place        its place among the module's declarations
  bool     made         yes: lower.prom lowered it, then its TIR;
                        no: it is left to the Rust lowering, then why
  bytes    tir          (made) how many bytes, then the flow's TIR as
                        §7 writes it (`encode_any_tir`), with four parts
                        left for Rust to fill as it reads it: every
                        register's place in the frame and the frame's size
                        are 0, no input of the bridge has a shape, and each
                        question's shape of answer and document files are
                        made from the project, as for a kept program
                        (`asks_of_project`)
  str      why          (not made) the first thing in the flow lower.prom
                        does not lower; since PROM-179 it lowers every
                        flow, and `no` is kept for what it may not lower
                        in a later version
```

**Numbers.** A flow's values and statements are numbered from 0 in the
order a walk of its body in the parser's tree meets them (`number_stmt`
in `selfhost/lower.prom`): a statement, then its values (each value
before the values in it, a call's flow before its inputs), then the
statements in it. A flow is named by its module and the place of its
declaration among the module's declarations; Rust reads none of the
numbers but those of values, and only for `prom fmt` (`fmt::numbered`
walks the same tree in the same order).

**What reading it checks.** The magic and version, the table as §4 checks
it and against the project's declarations, one flow for each flow of the
project at its place, every type below the table's length, a name set by
a `run` being one the flow makes, and that every byte is used. Rust keeps
of a flow only its inputs, what it gives, its variables, whether it is
unsound and how many of its reads may find no value; the numbers of
values, statements, answers and `run`s are read past (spec/typed.md
§6.97: they were checked against the Rust tree, which is gone), and only
`prom fmt` keeps each value's type. A refusal stops the command
with `prom: lower.prom: <why>` and exit code 101: these bytes come
from prom's own code, so a refusal is a bug, never a user's error.
