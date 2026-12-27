# The intermediate representations (IR)

> **Internal, not stable.** Nothing in this document is part of the
> language or of any promise in [`stability.md`](stability.md). The IRs,
> their instructions, their numbering and the runtime entry points may
> change in any release, without notice. No file format, flag or API
> exposes them; `PROM_TIR_DUMP` (§7) prints the typed IR for debugging
> only.

prom has one front end (lexer, parser, checker) and one IR, the typed IR.
Until prom 0.17 it had two:

- the **typed IR** (TIR), which the default engines run. Each flow is
  lowered to it from the parse tree and the checker's types; its values
  have fixed layouts, ownership is explicit (moves, copies and drops), and
  it is verified before it runs. It is described where it was designed,
  in [`typed.md`](typed.md):

  | What | Where |
  |---|---|
  | the checker's types, as lowering reads them | typed.md §2.6 |
  | TIR: registers, instructions, blocks, crossings into `Value`s | typed.md §2.7 |
  | layouts of values, `ToDyn`/`FromDyn` | typed.md §3.10 |
  | ownership and counts | typed.md §4.6, §4.7 |
  | calling convention | typed.md §5, §6.2.1 |
  | the typed virtual machine (`PROM_ENGINE=vm`) | typed.md §6.6 |
  | typed native code, its cache and `prom build` (`PROM_ENGINE=native`) | typed.md §6.2.1 |
  | the engines, which is the default, and fallbacks | typed.md §6.9 |

- the **dynamic IR**, the subject of the rest of this document, which ran
  every program before the typed engines became the default (PROM-60).
  It was kept for one release and **removed after prom 0.17** (PROM-157,
  typed.md §6.74), with its engines:
  - the **dynamic virtual machine** (`src/runtime/vm.rs`,
    `PROM_ENGINE=vm-dyn`) ran it; the typed engines also ran on it the
    flows they do not run typed (a flow where the checker warned W0280, and
    every flow that runs one: typed.md §6.6). They now run those flows
    themselves, lowered to the typed IR with every value `dyn`
    (typed.md §6.74);
  - the **dynamic native engine** (§9, `PROM_ENGINE=native-dyn`) compiled
    it to machine code with Cranelift, inside the `prom` process, with the
    Rust runtime as its kernel, and also ahead of time into an executable
    (`prom build` with `PROM_BUILD_DYN=1`).

  `PROM_ENGINE=vm-dyn` and `PROM_ENGINE=native-dyn` are now refused, as
  `PROM_ENGINE=tree` is, and so is `PROM_BUILD_DYN=1` by `prom build`.
  What follows describes the dynamic IR as it was, kept because the
  design of the typed IR (typed.md) refers to it; none of it runs any
  more.

The dynamic IR was shaped for both of those: explicit control flow,
registers, operations typed where the types are known, and every service
the code needs from the runtime behind a small set of entry points (§5),
which are the boundary between native code and the runtime kernel. The
typed IR keeps that boundary for what it does not do itself (kernel
functions, typed.md §6.1).

The tree interpreter that came before the virtual machines was kept
behind `PROM_ENGINE=tree` to compare with until it was removed after prom
0.17 (typed.md §6.72); `PROM_ENGINE=tree` is now refused. `tests/engines.rs`
checks that all engines give the same results: `native`, `vm`, and every
flow lowered with every value `dyn`.

## 1. Flows and frames

Each flow is lowered to IR on its own, the first time any run of the
project needs it (`src/runtime/ir.rs`). The IR is kept in the project and
shared by every later run, by every runtime and by the threads of
`together`.

A running flow has a **frame**: a window of numbered **registers** on the
runtime's register stack. A register holds a value or nothing. The
registers come in this order:

| Registers | What they hold |
|---|---|
| `0 .. inputs` | the inputs, in the order they are declared |
| `.. vars` | the other variables of the flow, one each |
| `.. vars + loops` | the item of each loop (`for each`), one per loop, so an item hides a variable of the same name only inside its loop |
| the rest | temporaries |

A variable that has no value yet reads as the answer of a choice spelled
like its name (`billing`), as in the language.

When a flow runs another flow, the callee's frame is made above the
caller's, and the values given are worked out straight into the registers
of its inputs; the frame goes when the callee returns. The virtual machine
does not call itself for a `run`: it keeps where to come back to (the
caller's IR, frame, next instruction and the register for the value) in a
list of its own and goes on with the callee's instructions, so flows
running each other cost no Rust stack (a flow that runs natively, or has
two inputs of one name, is still run by a call). The IR names only
registers of its own frame, so the loop reaches them by address, without
checking bounds. That is verified once for each flow, when its IR is made
(every register an instruction, operand or table names is in the frame,
every label an instruction; a failure is a panic naming the flow), and
each frame is checked to be on the stack when the loop enters it; an instruction looks at a temporary in place and lets it
go after, rather than moving it out first.

## 2. Operands

| Operand | Meaning |
|---|---|
| `Tmp(r)` | a temporary read once: the instruction **takes** its value, so the temporary holds nothing afterwards (values are shared and copied on write, so taking the only reference lets `+` append in place) |
| `Reg(r)` | a temporary read several times (the subject of a `when`, the list of a loop); an explicit `Clear` lets it go |
| `Var(r, c)` | a variable, input or loop item; when it has no value, the constant `c` (the answer spelled like its name) |
| `Move(r, c)` | `Var(r, c)` read for the last time (§4, *Moves*): the instruction **takes** the value instead of copying it |
| `Const(c)` | a constant of the flow: numbers, yes/no, `missing`, texts, answers, lists written in the program, `table of ...` |
| `Path(p)` | a variable and the fields read from it (`ticket.customer.name`), lent without copying; reading a field of something that is not a record fails as the language says. Each field remembers where it was found last time, so records of one type are read by position |

An operand that can fail (a path) is read where the instruction that uses
it runs, unless a later value of the same instruction has code of its own:
then it is read first, into a temporary, so errors come in the order the
program is written.

## 3. Control flow

Code is a list of instructions; a **label** is the number of an
instruction. A **block** is a run of instructions entered only at its
first one and left by its last one: a jump, a branch, a return or a
failure. Every condition, `if`, `when`, `is one of`, `and`, `or`, `not`,
`value_or` and loop is lowered to branches between blocks; nothing in the
IR is a tree.

After lowering, jumps to jumps go to their target, blocks that cannot be
reached are left out, and so are jumps to the next instruction.

`when` and `is one of` over written texts or answers only become a
`Switch`: one lookup of the text (a short list for up to six texts, a hash
table above), the first arm written winning. A text kept in the value
itself (§5) is compared whole, as two words, and looked up in the table
by those words.

## 4. Instructions

`dst` is a register; `a`, `b` are operands; `t`, `f`, `to`, `exit` are
labels.

| Instruction | Meaning |
|---|---|
| `Mov dst a` | `dst = a` |
| `Clear dst`, `ClearRange from to` | the registers hold nothing |
| `Copy dst src` | `dst` holds what `src` holds, or nothing |
| `Drop a` | reads `a` (which may fail) and forgets it: a statement that is only a value |
| `Fail msg` | fails with a message known when lowering (`no flow`, a field of an answer) |
| `Field dst a name` | a field of a value that is not a variable (`(first of l).tree`) |
| `Index dst a b`, `Has dst a b` | `a[b]` (lists and tables), `a has b` |
| `Neg dst a`, `IsText dst a text eq` | `-a`; `a is "text"` / `a is not "text"` as a value |
| `Bin op dst a b` | the operators that compare, `-`, `*`, `/` |
| `Add dst a b` | `+`: adds numbers, joins texts and lists, in place when `a` is a temporary |
| `AddInt`, `SubInt`, `MulInt` | typed: integers, checked for overflow; any other values fall back to `Add` / `Bin` |
| `Append slot a` | `set x to x + a` when `x` has a value: appends in place |
| `Call f dst a b c` | a built-in with a fixed number of values (`count`, `part`, `div`, `length`, ...) |
| `CallN f dst args` | a built-in given any number of values (an unknown one fails when it runs) |
| `NeedInt a what`, `NeedText a what` | fail unless `a` is a whole number / text, where the language checks a value before working out the next one (`part`, `div`, `for each ... from`, `set t[k] to`) |
| `List dst items`, `Record dst rec` | a list; a record (values in written order, fields in the order of their names) |
| `UpdateStart dst a`, `UpdateField dst upd a` | `a with name: ...`; `upd` names the field and, for a record of a known type, what keeps its shape (*Shapes* below) |
| `NeedRecord a` | fails unless `a` is a record: `x with ...` whose fields read `x` checks `x` first, works the fields out, then reads `x` (so that `x` can be moved) |
| `Push list a`, `SetEntry table key a`, `Remove table key` | `add`, `set t[k] to`, `remove` |
| `Run dst call` | runs another flow (§5) |
| `Ask dst ask` | asks the AI (§5) |
| `Together t` | runs the branches of `together` (§5); each branch is a block of the flow ending with `Ret` |
| `Inputs info` | the start of a flow run in place (§6) |
| `Jmp to` | jumps |
| `Br a t f` | on `a`, which must be yes/no |
| `BrCmp op a b t f`, `BrCmpInt ...` | on a comparison; `BrCmpInt` is typed (two integers, compared as numbers, as the language does) |
| `BrText a text eq t f`, `BrEq a b t f`, `BrIn a b t f` | on `a is "text"`, `a is b`, `a is one of b` (one value after `one of`) |
| `BrMissing a t f`, `BrSet slot t f` | on `a` being `missing`; on the register having a value |
| `Switch a table` | to the label of the text `a` is (§3) |
| `NoMatch a` | fails: no `when` matched `a` |
| `IterStart list at a`, `IterNext list at item exit` | `for each` over a list |
| `RangeNext cur end item exit` | `for each n from ... to ...` |
| `Tick counter limit msg` | one more round of `repeat while`; fails past `max_repeat` |
| `Ret a`, `Stop a` | `finish`; `stop with` |

### Types

Lowering takes the types of values from the checker (`src/check.rs`,
`src/types.rs`; [`typed.md`](typed.md) §2.1): the type of every
expression the checker looks at, the type each record written out is
made as, and for each variable the join of every value it is given and
the reads where it may have no value yet. Where the checker knows nothing
(`unknown`), the types around fill the hole: a variable read where it
surely has a value has its join, a loop item the item type of its list, a
field of a record written without a type the type of that field, `+`,
`-`, `*` of integers an integer. So it knows, for example, inputs
declared `integer`, the fields of a record type (`t.line` of a `token`),
what a `run` gives, what an `ask` answers, an item of a list or a value of
a table of a known type, what built-ins give at their types
(`first of` a `list of integer`), and an optional value checked with
`is not missing`. Where both sides of `+`, `-`, `*` or a comparison are
integers it uses the typed instruction. A typed instruction checks its
operands anyway and falls back to the general one, so a wrong guess costs
speed, never correctness (an optional integer is taken for an integer: it
takes the slower way only when it is `missing`). A native backend may
trust the types only where they are proven (an input of a declared type
always has it; a variable may still have no value).

Debug builds (and `PROM_TYPES_CHECK=1` in a release build) also work out
the types lowering inferred on its own before it had the checker's, and
fail if the checker's type is ever weaker where lowering asks for one
(`tests/types.rs` lowers every flow of the repository that way).

### Shapes

A list, record or table remembers the shape of the type it was last
checked against (`src/value.rs`, `Payload`), so a value given to flows
again and again is checked once (the checks on outside values, §5). Any
change forgets the shape, except one the IR can vouch for: `UpdateField`
on a record of a known type that has its type's shape keeps the shape
when the new value fits the field (a whole number in an `integer` field,
a list that has its shape in a `list of ...` field, any value in a field
the type does not declare). Nothing is trusted: the record must have the
shape before, and the value is checked, so a record given a field of the
wrong type is checked, and rejected, when it is given to a flow, as
before. Checking a record against its shape starts each field where it
was found in the last record checked (records of one type keep their
fields in one order).

### Moves

After lowering, a backward liveness analysis over the instructions
(`src/runtime/ir/live.rs`) finds each variable read for the last time:
no later instruction reads it before it is set again, and the
instruction reads it once. Its operand becomes `Move`: the value is
taken, not copied. Values are shared and copied on write, so a copy
costs a shared count up and down and keeps the value shared, and the
next change (`with`, `add`, `+`, `set t[k] to`) must copy the whole
list, record or table. With moves, `set now to run walk with w: now`,
`finish with w with ty: ...` and `set now to now with ...` change one
record in place all along. The analysis is conservative: an instruction
that may or may not set a register (the item of a loop) is taken not
to, a flow with `together` (whose branches read copies of the frame) is
left as it is, and the values a flow is given by name, `ask`'s inputs and
the inputs of a flow run in place count as reads.

## 5. Runtime entry points

Everything the code needs from the runtime goes through these entry
points (`src/runtime/vm.rs`). For the native backend they are the ABI
between generated code and the runtime kernel.

| Entry point | Called by | Does |
|---|---|---|
| `vm_run` | `Runtime::run` | runs a flow given its inputs by name: the outermost run, on a thread with a large stack |
| `vm_call` | `Run` | works out the values given, moves them into a new frame, then `vm_start` |
| `vm_start` | `vm_call`, `vm_enter` | fails when flows run more than 1,000 levels deep (250 in a browser), when an input has no value, or when an input does not fit its declared type (the checks on outside values); gives each input its declared shape; runs the flow |
| `vm_inputs` | `Inputs` | the same checks for a flow run in place |
| `vm_ask` | `Ask` | asks a question: the request, pretended answers in tests, the answer checked against its type, an answer outside the list going to `otherwise`, the path and the trace (`Runtime::ask_with`, shared with the typed engines) |
| `vm_together` | `Together` | runs each branch on its own thread with a copy of the frame (values are shared, never changed), merges values, the path and the trace in written order, the first branch written that fails deciding; in written order, one after the other, with `in_order` and in WebAssembly |
| `vm_builtin` | `Call`, `CallN` | the built-ins (`spec/core.md` §5.10), files read with `read_file` included |
| `vm_record`, `vm_add` | `Record`, `Add` | records and `+` |
| `vm_push` | `Run` | `run` in the loop of the virtual machine: makes the callee's frame, works the values given into it, makes the checks of `vm_start`, and gives the frame to go on in (§1) |
| `vm_step` | native code (§9) | runs one instruction as the virtual machine does, and gives the next one, the value returned, or the failure |

Values (`src/value.rs`) are the runtime's: shared, copied on write,
reference counted, 32 bytes each. A text of at most 14 bytes (a name, a
keyword, a character, a number written out) is kept in the value itself:
making, copying and dropping it allocates nothing and touches no shared
count; a longer one is a view of a shared string, and a part of it a new
view. The fields of a record are kept in one block of memory with its
count and its shape, each field written straight to its place as the
record is made; a thread keeps a few blocks of each small size it let go
of for the next records (at most 32 of each size up to 12 fields, given
back when the thread ends). The keys of a table are texts too. The names of fields are shared,
one for each spelling the program writes (`value::name`), kept for the
life of the process; names read from data (`value::data_name`) are those
when the program knows them, a bounded number of others are kept too,
and past that a name is owned by its values and freed with them, so data
with ever new keys does not grow memory for good. Names are equal by their
text; `kind`, which tells the option of a choice with fields, is found by
the address of its name first. Every failure is a `Halt`: an error, `stop with`, or a
question without an answer. A failure inside flows run in the loop of the
virtual machine lets go of their frames and puts back how deep flows run.

## 6. Flows run in place

A `run` of a small flow (at most 48 instructions) that runs no other flow,
asks nothing and has no `together` is run in place: its registers become
fresh registers of the caller's frame and its instructions are copied in.
What it does is exactly what a `run` does: the values given are worked out
in written order, then `Inputs` fails as `vm_start` would (too deep, an
input without a value, an input of the wrong shape) and gives the inputs
their shape, then the body runs and `finish` gives the value. Its
registers are let go when it ends.

## 7. Caching and debugging

The IR of a flow is lowered once per project and kept with it (with the
shapes of its record types), so the many runs of `prom test`, of a server
or of the prom checker share it. A runtime keeps its own list of the IR it
has used, by flow number, so a `run` finds its callee without a lock.

`PROM_IR_DUMP=flow1,flow2` printed the instructions of the named flows to
standard error when they were lowered (nothing since the dynamic IR was
removed). `PROM_TIR_DUMP=flow1,flow2` prints
their typed IR ([`typed.md`](typed.md) §2.7), with ownership explicit;
the typed engines run it. `PROM_TYPES_DUMP=flow1,flow2` prints the
checker's type of each input and variable of the named flows, and how
many reads may find a variable without a value. `PROM_ENGINE` picks the
engine: `native` (typed native code, the default where it is built in),
or `vm` (the typed virtual machine, the default elsewhere); typed.md §6.9.
`PROM_ENGINE=tree` (or `PROM_INTERP=tree`), the tree interpreter, and
`PROM_ENGINE=vm-dyn` or `native-dyn`, the engines of this IR, all removed
after prom 0.17, are refused: the command stops with exit code 2 and a
line naming the engines (typed.md §6.72, §6.74).

For example, this flow:

```prom
flow count_up n as integer, gives integer:
    set total to 0
    for each i from 1 to n:
        if i mod 3 is 0:
            set total to total + i
        else:
            set total to total - 1
    finish with total
```

is lowered to the following (`Var(r, c)`: register `r`, else constant
`c`; `Move` the same, read for the last time; register 0 is `n`, 1
`total`, 2 the loop item `i`, 3 and 4 the loop's bounds, 5 a temporary).
`set total to total + i` checks whether `total` has a value (`BrSet`): it
appends in place when it does, and works out `total + i` as written
otherwise. `n` is not read after the loop's bounds are worked out, and
`total` is read last where it is set again, or by `finish`: those reads
are moves.

```text
flow count_up (7 registers):
    0  Mov { dst: 1, a: Const(1) }
    1  Mov { dst: 3, a: Const(2) }
    2  NeedInt { a: Reg(3), what: 0 }
    3  Mov { dst: 4, a: Move(0, 3) }
    4  NeedInt { a: Reg(4), what: 1 }
    5  RangeNext { cur: 3, end: 4, item: 2, exit: 15 }
    6  Call { f: Rem, dst: 5, args: [Var(2, 4), Const(5), Const(0)] }
    7  BrCmpInt { op: Eq, a: Tmp(5), b: Const(6), t: 8, f: 13 }
    8  BrSet { slot: 1, t: 9, f: 11 }
    9  AddInt { dst: 1, a: Move(1, 7), b: Var(2, 4) }
   10  Jmp { to: 5 }
   11  AddInt { dst: 1, a: Move(1, 7), b: Var(2, 4) }
   12  Jmp { to: 5 }
   13  SubInt { dst: 1, a: Move(1, 7), b: Const(8) }
   14  Jmp { to: 5 }
   15  Clear { dst: 2 }
   16  Ret { a: Move(1, 7) }
```

## 8. What is stable

Nothing here. What a program does is defined by `spec/core.md`; every
engine follows it, and the IR is one way of doing so. The dynamic IR,
its virtual machine and its native engine went one release after the
typed engines became the default ([`typed.md`](typed.md) §6.9, §6.74).

## 9. The dynamic native engine

`PROM_ENGINE=native-dyn` (`native` until the typed engines became the
default; `--native` now picks typed native code, typed.md §6.2.1)
compiles each flow to machine code with Cranelift the first time it runs,
inside the `prom` process (`src/runtime/native/`). It gives exactly what
the virtual machine gives: the same values, the same errors with the same
messages, the same traces. `tests/engines.rs` checks it on every example,
fixture and checker input.

It is built with the `native` cargo feature (on by default) on 64-bit
hosts, and never for WebAssembly (the playground). Where it is not built,
`PROM_ENGINE=native-dyn` runs every flow on the virtual machine.

**Frames.** Registers stay where the virtual machine keeps them, on the
runtime's register stack, so native code and the kernel share them, and a
flow can stop on either side. Each value is 32 bytes: a one-byte tag, then
the payload (`Value` is `repr(u8)`; the engine checks the layout once and
compiles nothing if it is not the expected one).

**A flow is native or not, whole.** A flow with an instruction the engine
does not compile runs on the virtual machine, whole. Flows of both kinds
run each other through `vm_call` and `vm_start`, so a native flow can run
one on the virtual machine and the other way around.

**What lowers to machine code.** Every block of the IR becomes a block of
machine code, and every jump a machine jump. Each instruction is compiled
in one of three ways:

| How | Instructions |
|---|---|
| **Inline**: machine code does the common case without calling the runtime, and calls `vm_step` for the rest (another kind of value, an overflow, a register holding a value that must be freed) | `Jmp`; `Mov` of a constant number, yes/no or `missing`, of a register or a field (a path) holding one of those, and of any value out of a temporary; `Clear`, `ClearRange`, `Copy`; `AddInt`, `SubInt`, `MulInt`, `Add`, and `Bin` for `-`, `*` and the comparisons, on whole numbers (overflow checked), fields included; `Call` of `div` and `rem` by a positive whole number; `NeedInt`; `Br`, `BrCmp`, `BrCmpInt` on whole numbers (fields included), `BrSet`, `BrMissing`; `RangeNext`, `Tick`; `Inputs` when each input is declared `integer`, `text` or `yes/no` |
| **Inline, with a helper of the kernel**: machine code reads the operands and branches itself, and calls one small function of the kernel for the part that looks into a value | a field read through a path (`prom_rt_path`: the address of the value, or none when reading fails); `BrText` and `IsText` (`prom_rt_is_text`); `Switch` (`prom_rt_switch`: the instruction to go to); `count` and `length` (`prom_rt_count`); each on any operand but a temporary |
| **Through the kernel**: one call of `vm_step` (`prom_rt_step` for generated code), then a native jump to the instruction it names | everything else: texts, lists, records, tables, the other built-ins, `Index`, `Field`, `BrEq`, `BrIn`, `IterNext`, `Run`, `Ask`, `Ret`, `Stop`, `Fail`, `NoMatch`; and the instructions above when a helper says no (a field that cannot be read, a value of another kind) |
| **On the virtual machine**: the whole flow | `Together` (its branches run on other threads, from inside the flow's code) |

The kernel functions generated code calls are `prom_rt_step` (one
instruction, as `vm_step`), `prom_rt_clear` (a register lets its value
go) and the helpers above, which only look at values and never fail (a
case they do not handle sends the instruction to `prom_rt_step`). They
take the context of the running flow (its registers, the runtime, the IR)
or the address of a value, and are the boundary native code is linked
against: exported C symbols of the kernel, which generated code names
through relocations. The address of a register's value is the register
itself (`Option<Value>` holds a value in the same bytes as `Value`, which
the engine checks with the layout).

**Code without addresses.** Generated code holds no address of the
process that compiled it: it finds the registers, the flow's constants
(`Ir::consts`) and `missing` through the context, names a text of the IR
by its number (`prom_rt_is_text(ctx, value, text)`), and calls the kernel
through relocations. So the same machine code can be kept on disk and
loaded into another process, or written to an object file and linked into
an executable.

`PROM_NATIVE_STATS=1` prints, when `prom` ends, how many flows were
compiled, how many run on the virtual machine and why, how many
instructions were compiled inline and through the kernel, and how long
compiling took.

**Cost, and the cache.** A flow is compiled when it first runs: on short
runs, compiling can take longer than running (about 0.2 s for the 153
flows `prom check --selfhost` runs on `selfhost/` without caches). So
`prom run`, `test`, `check --selfhost`, `replay` and `serve` keep the code
of each flow in `.prom-cache/native/` in the project root, and the next
run loads it instead (`src/runtime/native/jit.rs`):

- An entry holds the flow's machine code and its relocations (the
  offset, the kind, and which kernel function), not an object file. A hit
  is given to Cranelift's JIT module as bytes
  (`Module::define_function_bytes`), which places the code in executable
  memory and applies the relocations against the kernel of the running
  process, as it does for code it has just compiled.
- It is found by a hash of the flow's **fingerprint** and a **key**. The
  fingerprint is what the code is made from: the instructions, the
  registers, the kind of each constant and the value of each number and
  yes/no (the code holds those), the labels of each switch and the inputs
  of flows run in place. The key is the prom version, the fingerprint of
  the sources prom was built from, `PROM_NATIVE_BUILD` (`build.rs`: also
  `Cargo.lock`, so the version of Cranelift, the Rust compiler, the target
  and the profile), the target triple, the code generator's settings and
  the layout of values. Any change to one of them is a miss.
- The entry holds the key and the fingerprint in full and a checksum of
  the code, and is used only when all three match and the code makes
  sense (each relocation of a known kind, naming a kernel function, inside
  the code); anything else is compiled again and the entry written again,
  whole or not at all (written to a file of its own, then renamed), like
  the parse cache. `--no-cache` neither reads nor writes it; outside the
  command line (the library) it is off unless
  `runtime::set_native_cache` names a folder.

On `prom check --selfhost selfhost` (release build, Apple M-series, the
parse caches warm): 134 ms on the virtual machine; on the native engine,
264 ms when it compiles its 87 flows and writes them to the cache, and
148 ms when it loads them (7 ms of loading). In `tests/selfhost_bench.rs`,
compiling the 155 flows the benchmarks run takes 0.28 s, and loading them
from the cache 0.015 s (`PROM_BENCH_NATIVE_CACHE`). Compiling a flow only after
it ran a number of times (tiering by calls) was tried: on the checker,
whose flows run thousands of times, it saved at most 10% of a cold run
and never beat the virtual machine, so it was left out; the cache is what
makes short runs cheap.

**Ahead of time: `prom build`.** `PROM_BUILD_DYN=1 prom build` (core.md
§10; without it, `prom build` compiled the typed IR, typed.md §6.2.1, as
it now always does: `PROM_BUILD_DYN=1` is refused since prom 0.17)
lowered every flow of the project and compiles each with the same code generator, for
the host, as position-independent code, into one object file written
with `cranelift-object` (`src/runtime/native/aot.rs`). The object holds:

- each compiled flow, as a local function whose calls of the kernel are
  left to the linker;
- `prom_flows`: each flow's fingerprint and the address of its code;
- `prom_program`: the project's files (`prom.toml`, the modules, the
  `.md` and `.txt` documents), the flow to run and the build of prom;
- `main`, which calls `prom_rt_main(argc, argv, program, length, flows,
  count, &prom_rt_abi_<build>)`.

The system's C compiler links it against `libprom_rt.a`, the prom library
built as a static library (the `rt/` crate): the virtual machine, the
kernel functions and `prom_rt_main`. Only a runtime of the same build
defines `prom_rt_abi_<build>`, so linking against another one fails
(and the runtime checks the build named in the program again). The
executable loads the project from `prom_program`, lowers the flows as
`prom run` does, and gives each flow the code whose fingerprint matches
its IR; it compiles nothing. (The runtime is the whole prom library, so
the executable still carries Cranelift, about 2.4 MB of it, which it
never uses: a runtime without the compiler would make it smaller.) A
flow without compiled code (`together`) runs on the virtual machine.
`tests/engines.rs` builds the flow of each test of each example and
fixture, runs it with the test's inputs and a provider that answers what
the test pretends, and compares output, messages, exit code and trace
with `prom run` on the virtual machine.

On Apple silicon, a release build makes a 5.0 MB executable for
`examples/reply` (4.1 MB stripped) in 0.08 s, and the same for
`examples/support` (3 flows compiled), linking included. A loop of 10
million additions takes 83 ms as an executable, 84 ms with `prom run`
on this engine (cache warm), and 317 ms on the virtual machine; a run that does
almost nothing takes the same time either way (about 10 ms).
