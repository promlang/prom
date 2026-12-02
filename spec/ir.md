# The intermediate representation (IR)

> **Internal, not stable.** Nothing in this document is part of the
> language or of any promise in [`stability.md`](stability.md). The IR, its
> instructions, their numbering and the runtime entry points may change in
> any release, without notice. No file format, flag or API exposes it;
> `PROM_IR_DUMP` (§7) prints it for debugging only.

prom has one front end (lexer, parser, checker) and two ways to run a
program:

- the **interpreter**, a virtual machine that runs the IR
  (`src/runtime/vm.rs`), used by `prom run`, `prom test`, traces and
  `prom replay`, `prom serve` and the browser playground;
- the **native engine** (experimental, §9), which compiles the same IR to
  machine code with Cranelift, inside the `prom` process, with the Rust
  runtime as its kernel (`PROM_ENGINE=native`, `prom run --native`); later
  also ahead of time (`prom build`).

So the IR is shaped for both: explicit control flow, registers, operations
typed where the types are known, and every service the code needs from the
runtime behind a small set of entry points (§5), which become the boundary
between native code and the runtime kernel.

The tree interpreter that came before the VM (`src/runtime/code.rs`) is
kept behind `PROM_INTERP=tree`, and `tests/engines.rs` checks that all
engines give the same results.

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

When a flow runs another flow, the values given are placed above the
caller's frame, and the callee's frame is made above them; the frame goes
when the callee returns.

## 2. Operands

| Operand | Meaning |
|---|---|
| `Tmp(r)` | a temporary read once: the instruction **takes** its value, so the temporary holds nothing afterwards (values are shared and copied on write, so taking the only reference lets `+` append in place) |
| `Reg(r)` | a temporary read several times (the subject of a `when`, the list of a loop); an explicit `Clear` lets it go |
| `Var(r, c)` | a variable, input or loop item; when it has no value, the constant `c` (the answer spelled like its name) |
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
table above), the first arm written winning.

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
| `Field dst a name` | a field of a value that is not a variable (`(run f).tree`) |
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
| `UpdateStart dst a`, `UpdateField dst name a` | `a with name: ...` |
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

Lowering knows the type of a value where the flow says it: inputs declared
`integer`, `text` or `yes/no`, numbers and texts written in the program,
the items of `for each n from ... to ...`, what `count`, `length`, `div`
and `rem` give, and variables whose every `set` gives one type. Where both
sides of `+`, `-`, `*` or a comparison are integers it uses the typed
instruction. A typed instruction checks its operands anyway and falls back
to the general one, so a wrong guess costs speed, never correctness. A
native backend may trust the types only where they are proven (an input
of a declared type always has it; a variable may still have no value).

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
| `vm_ask` | `Ask` | asks a question: the request, pretended answers in tests, the answer checked against its type, an answer outside the list going to `otherwise`, the path and the trace (`Runtime::ask_with`, shared with the tree interpreter) |
| `vm_together` | `Together` | runs each branch on its own thread with a copy of the frame (values are shared, never changed), merges values, the path and the trace in written order, the first branch written that fails deciding; in written order, one after the other, with `in_order` and in WebAssembly |
| `vm_builtin` | `Call`, `CallN` | the built-ins (`spec/core.md` §5.10), files read with `read_file` included |
| `vm_record`, `vm_add` | `Record`, `Add` | records and `+` |
| `vm_step` | native code (§9) | runs one instruction as the virtual machine does, and gives the next one, the value returned, or the failure |

Values (`src/value.rs`) are the runtime's: shared, copied on write,
reference counted. Every failure is a `Halt`: an error, `stop with`, or a
question without an answer.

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

`PROM_IR_DUMP=flow1,flow2` prints the instructions of the named flows to
standard error when they are lowered. `PROM_ENGINE` picks the engine:
`vm` (the default), `native` (§9) or `tree` (the tree interpreter;
`PROM_INTERP=tree` too).

For example, this flow:

```prom
flow count_up n as integer, gives integer:
    set total to 0
    for each i from 1 to n:
        if rem(i, 3) is 0:
            set total to total + i
        else:
            set total to total - 1
    finish with total
```

is lowered to the following (`Var(r, c)`: register `r`, else constant
`c`; register 0 is `n`, 1 `total`, 2 the loop item `i`, 3 and 4 the
loop's bounds, 5 a temporary). `set total to total + i` checks whether
`total` has a value (`BrSet`): it appends in place when it does, and works
out `total + i` as written otherwise.

```text
flow count_up (7 registers):
    0  Mov { dst: 1, a: Const(1) }
    1  Mov { dst: 3, a: Const(2) }
    2  NeedInt { a: Reg(3), what: 0 }
    3  Mov { dst: 4, a: Var(0, 3) }
    4  NeedInt { a: Reg(4), what: 1 }
    5  RangeNext { cur: 3, end: 4, item: 2, exit: 15 }
    6  Call { f: Rem, dst: 5, args: [Var(2, 4), Const(5), Const(0)] }
    7  BrCmpInt { op: Eq, a: Tmp(5), b: Const(6), t: 8, f: 13 }
    8  BrSet { slot: 1, t: 9, f: 11 }
    9  AddInt { dst: 1, a: Var(1, 7), b: Var(2, 4) }
   10  Jmp { to: 5 }
   11  AddInt { dst: 1, a: Var(1, 7), b: Var(2, 4) }
   12  Jmp { to: 5 }
   13  SubInt { dst: 1, a: Var(1, 7), b: Const(8) }
   14  Jmp { to: 5 }
   15  Clear { dst: 2 }
   16  Ret { a: Var(1, 7) }
```

## 8. What is stable

Nothing here. What a program does is defined by `spec/core.md`; every
engine follows it, and the IR is one way of doing so. The instructions,
their operands, the entry points and the inlining limit will change as
the native backend is built.

## 9. The native engine (experimental)

`PROM_ENGINE=native` (or `--native` on `prom run`, `test`,
`check --selfhost`, `replay` and `serve`) compiles each flow to machine
code with Cranelift the first time it runs, inside the `prom` process
(`src/runtime/native/`). It gives exactly what the virtual machine gives:
the same values, the same errors with the same messages, the same traces.
`tests/engines.rs` checks it on every example, fixture and checker input.

It is built with the `native` cargo feature (on by default) on 64-bit
hosts, and never for WebAssembly (the playground). Where it is not built,
`PROM_ENGINE=native` runs every flow on the virtual machine.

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
| **Inline**: machine code does the common case without calling the runtime, and calls `vm_step` for the rest (another kind of value, an overflow, a register holding a value that must be freed) | `Jmp`; `Mov` of a constant number, yes/no or `missing`, of a register holding one of those, and of any value out of a temporary; `Clear`, `ClearRange`, `Copy`; `AddInt`, `SubInt`, `MulInt`, `Add`, and `Bin` for `-`, `*` and the comparisons, on whole numbers (overflow checked); `Call` of `div` and `rem` by a positive whole number; `NeedInt`; `Br`, `BrCmp`, `BrCmpInt` on whole numbers, `BrSet`, `BrMissing`; `RangeNext`, `Tick`; `Inputs` when each input is declared `integer`, `text` or `yes/no` |
| **Through the kernel**: one call of `vm_step` (`prom_rt_step` for generated code), then a native jump to the instruction it names | everything else: texts, lists, records, tables, the built-ins, `Index`, `Field`, paths, `Switch`, `BrText`, `BrEq`, `BrIn`, `IterNext`, `Run`, `Ask`, `Ret`, `Stop`, `Fail`, `NoMatch` |
| **On the virtual machine**: the whole flow | `Together` (its branches run on other threads, from inside the flow's code) |

The kernel functions generated code calls are `prom_rt_step` (one
instruction, as `vm_step`) and `prom_rt_clear` (a register lets its value
go). They take the context of the running flow (its registers, the runtime,
the IR) and are the boundary an ahead-of-time build will link against.

`PROM_NATIVE_STATS=1` prints, when `prom` ends, how many flows were
compiled, how many run on the virtual machine and why, how many
instructions were compiled inline and through the kernel, and how long
compiling took.

**Cost.** A flow is compiled when it first runs, every time `prom` starts:
on short runs, compiling can take longer than running. Compiled code is
not cached between runs yet.
