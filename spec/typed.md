# Typed compilation (M9): design

> **Design, partly implemented.** This document is the plan for milestone
> M9 (PROM-51). T1 (types from the checker, §2.6), T2 (hashed tables,
> PROM-53), T3 (layouts and conversions, §3.10), T4 (the typed IR,
> §2.7), T5 (ownership, §4.6), T6 (the typed virtual machine, §6.6), T7
> (typed native code, §6.2.1), T8 (counts, §4.7), T9 (the typed
> engines by default, `PROM_ENGINE=vm` and `native`, §6.9) and T10
> (toward Rust, §4.8) are implemented; the rest is not yet. Nothing in it is part of
> the language or of any promise in [`stability.md`](stability.md): like
> the IR ([`ir.md`](ir.md)), the typed IR, layouts and calling convention
> below are internal and may change in any release. What a program does stays defined by
> [`core.md`](core.md); typed compilation changes how fast it runs, never
> what it prints.

## 0. Why

prom's goal is to run at least as fast as Rust. Today it does not come
close on the work it does most: walking records and lists. The prom front
end (`selfhost/*.prom`, about 7,300 lines) reads and checks its own source
in about 0.19 s (`prom check --selfhost --no-cache selfhost`, release
build, Apple M1 Max); the Rust front end does the same work in about
0.01 s.

Three rounds of tuning the virtual machine (PROM-42, PROM-45, PROM-50;
see [`ir.md`](ir.md) and the changelog) took the easy costs out. No single
hot spot is left. What is left is the cost of the **representation**:

- Every value is a 32-byte `Value` (`src/value.rs`), a tag and a payload,
  so every operation first looks at the tag.
- Lists, records, tables and long texts are shared through counts of
  holders, and the counts are atomic (`Arc`): every copy and every drop is
  an atomic read-modify-write.
- A record finds a field by its name. Shape hints (`Payload` shapes, the
  position each `Path` remembers) make this cheap, but never free.
- Every `run` checks the values given against the callee's declared
  types (`vm_start`), even when the checker has already proved they fit.
- The native engine (`PROM_ENGINE=native`, `prom build`,
  `src/runtime/native/`) compiles the same IR, calls the same runtime
  functions on the same `Value`s, and so gives no gain on the checker.

prom is statically typed: records are declared with `has`, flows declare
their inputs and what they give, choices are closed, lists and tables have
one item type, `optional` is explicit. And prom values never change in
place (copy semantics; `with` makes a changed copy). These two facts let
the compiler do what Rust does, without the programmer writing any of it:
**fixed layouts** (a field is a load at an offset known when compiling)
and **moves** (a value read for the last time is handed over, not copied
and counted).

The prototype in §8 shows what is at stake: on three kernels shaped like
the selfhost workload, code with typed layouts and moves runs 18 to 28
times faster than today's virtual machine and native engine on record and
list work, within 2 to 5 times of idiomatic Rust (and faster than it on a
table of names, once the table is hashed).

## 1. Overview

```text
source ─► lexer ─► parser ─► checker ─► typed tree ─► TIR ─► ownership ─┬─► typed VM
                                          (§2)        (§2)     (§4)     └─► Cranelift: JIT, prom build
                                                                                     (§6)
```

- The checker already knows the type of almost every expression. It
  records it (§2.1), so lowering no longer guesses types on its own
  (`Ty` in `src/runtime/ir.rs`).
- Lowering makes a **typed IR** (TIR, §2.2): every register has a static
  type, every instruction is specialized for its operands' types. Values
  whose type is not known are of type `dyn`: today's `Value`.
- Each type has a fixed **layout** (§3): `integer` is a machine word,
  a record is a struct, a list holds its items in place.
- An **ownership** pass (§4) decides, from liveness, which reads move and
  which copy, inserts the few count operations that remain, and makes
  `with` and `add` change a value in place when nothing else holds it.
- Flows call each other with a **typed calling convention** (§5): no
  checks of the values given when the checker proved them.
- Both engines run the same TIR (§6): the virtual machine interprets it,
  Cranelift compiles it (inside `prom`, and ahead of time for
  `prom build`). Values cross into the dynamic world (traces, JSON, `ask`,
  providers, `serve`) through one pair of
  conversions per type, so everything observable is made by the same code
  as today and stays byte for byte the same.
- The migration (§7) goes in phases, each shippable with every test
  green; the tickets are listed in §9.

## 2. Typed IR

### 2.1. What the checker gives lowering

The checker (`src/check.rs`) computes a `Ty` for each expression: `Text`,
`Num`, `Int`, `Bool`, `Null`, `List`, `Table`, `Opt`, `Record(i)`,
`Choice(i)`, and `Unknown`. Today it keeps none of them: lowering infers
types again with a weaker lattice of its own (`ir::Ty`: `Int`, `Text`,
`Rec`, `ListOf`, ..., `Any`) and uses them as hints that typed
instructions check anyway (ir.md §4, *Types*).

M9 makes the checker the single source of types:

- A **type table** (`TypeId`, interned, per project): `integer`,
  `number`, `yes/no`, `text`, `nothing`, each declared record, choice and
  choice with fields, `list of T`, `table of T`, `T, optional`, the
  *structural* record types of §2.3, and `dyn`.
- A **typed tree**: a side table from each expression (by an id the
  parser gives every `ast::Expr`; spans are not unique enough) to its
  `TypeId`, plus, for each
  record literal, the type it is made as (its *contextual* type: the
  input, field, `gives` or list it goes into). The checker already
  computes this when it checks a literal against an expected type
  (`check.rs`, the `(ExprKind::Record { ty: None, .. }, Ty::Record(_))`
  arms); it only has to write it down.
- For each variable of a flow: one type for all its `set`s (the join of
  them, §2.3), and whether it is **definitely set** where it is read.
  A variable read where it may have no value reads as the answer spelled
  like its name (ir.md §1); such a variable gets a presence flag and the
  fallback is lowered explicitly.

The checker runs before every run already (a program with errors never
runs), so this costs one map per module and no extra pass.

### 2.2. TIR

TIR keeps the shape of today's IR (ir.md §1-§4): flows lowered one at a
time, blocks and branches, registers of a frame, no trees. What changes:

- **Every register has a type.** A register holds a value of that type's
  layout (§3), not a `Value`. A frame is a block of bytes with each
  register at an offset (8-byte aligned); the typed VM addresses
  registers by offset, Cranelift keeps scalars in machine registers
  (SSA variables) and aggregates in stack slots.
- **Instructions are typed.** `IAdd`, `ISub`, `IMul` on `integer`
  (checked for overflow), `NAdd`... on `number`; `TextEq` (two words for
  short texts, ir.md §3); `Load dst rec field` (an offset); `RecNew dst
  type [regs]`; `RecWith dst src field reg`; `ListGet dst list index`
  (counted from 1, checked); `ListPush`; `TableGet`, `TableSet`,
  `TableHas`; `ChoiceIs`; `OptIs`, `OptGet`; `Call flow [args] dst`
  (§5); the built-ins, each at the types of its arguments.
- **No fallbacks.** Today a typed instruction checks its operands and
  falls back to the general one; a TIR instruction trusts its types,
  which the checker and the TIR verifier (§2.5) prove.
- **Ownership is explicit** after §4: `Move`, `Copy` (with the count
  operations it implies), `Drop`, `Unique` (is this boxed value held
  once?).
- **Conversions are explicit**: `ToDyn T dst reg` and `FromDyn T dst reg`
  (§3.9) are the only places where a typed value meets a `Value`.

`dyn` is a type like the others, whose layout is today's `Value` and
whose operations are today's runtime functions (`vm_add`,
`vm_builtin`, ...). So TIR can lower *every* program from day one: what
is not typed yet stays `dyn` and runs as it runs today, and each phase of
§7 turns more of it into typed code.

### 2.3. Where types are not fully known

| Where | What the type is | Boundary |
|---|---|---|
| A record literal without a type and without a contextual type (`set n to { kind: "if", line: ..., body: ... }`, `selfhost/parser.prom`) | its **structural record type**: exactly its fields, each at the type of its value. The checker gives `Unknown` today; lowering of the typed tree computes it | none: it is a type like any record (§3.5). Giving it where a declared record is expected is a *widening* (§3.5) |
| A variable set to values of different types | their join: `T` and `missing` give `T, optional`; two record types with the same fields give that type; a structural type and a declared type it fits give the declared type; anything else gives `dyn` | `ToDyn` at each `set`; reads are `dyn` operations |
| `ask` answers | the answer type: known statically (the schema of the question) | the answer is checked against the schema as today (`vm_ask`), then `FromDyn` |
| Inputs of the flow a run starts with (`--input`, `prom serve`, tests, `prom replay`, the library's `Runtime::run`) | the declared input types | `FromDyn` at the start, which makes exactly today's checks of outside values (`vm_start`), with the same messages |
| `Schema::Any` (a type name that does not resolve) | never in a program that passed the checker; `dyn` if met | — |
| Tables | fully typed: keys are texts, values `T` | none |
| Generic built-ins (`first`, `last`, `item`, `part` of a list, `sort`, `value_or`, `count`, `keys`, `length`, `text_of`) | the type at the call: `first of` a `list of token` is a `token` | none: each is instantiated at its types (§6.1) |
| Fields of a record that its type does not declare (records are open, core.md §4.4) | carried, never read (the program can only read declared fields) | kept as `dyn` in the record's extra fields (§3.5) |
| `together` branches | typed like the rest of the flow | values are marked shared between threads (§4.5) |

So the boundary between typed and dynamic values is small and fixed:
the start and end of a run, `ask`, the values the trace records, the
error messages that show values, the few variables whose sets disagree,
and flows a phase has not typed yet.

### 2.4. Soundness gaps the checker leaves today

The checker does not check everything the runtime checks: a variable
holding an untyped literal (`Unknown`) can be given to an input of a
record type, and the runtime checks it when the flow is run (ir.md §5,
`vm_start`). With structural types (§2.3) most of these become static
widenings. Where the widening cannot be proved (a field missing, or of
another type), TIR keeps a **checked widening**: the same check, at the
same point, with the same message, as today. So no program that runs
today changes behaviour, and the checker can be made stricter later, on
its own schedule (E-codes are a language change, not part of M9).

### 2.5. Verification

As `Ir::verify` does today (ir.md §1), each flow's TIR is verified once,
when it is made: every register named is in the frame, every operand has
the type its instruction needs, every block ends, every path from a
`Move` to a later read sets the register again, counts balance on every
path (§4.4). A failure is a panic naming the flow. Release builds verify
too: it is linear and runs once per flow.

### 2.6. Types from the checker, as built (T1)

T1 (PROM-52) builds §2.1 and the structural types of §2.3; lowering uses
them in place of its own inference. What was decided on the way:

- **Where they live.** `src/types.rs`: the type table (`Types`, `TypeId`,
  `Type`), interned per project. The checker fills it as it walks the
  flows (`check::types`) when the runtime first lowers a flow of the
  project (`Runtime::checked_types`), and the project keeps it
  (`Project::shapes`, next to the shapes of the runtime). `prom check`
  does not record types, so it costs nothing there; `prom run` and
  `prom test` walk the flows a second time (tests and summaries are left
  out), about 5 ms on the 7,300 lines of `selfhost/`. The checker's own
  types, and so its diagnostics, `prom check` and `--json`, are
  unchanged: the table is a record of what it worked out, plus the
  structural types it did not.
- **Expressions are found by address**, not by an id the parser gives
  (§2.1). The trees of a project never move or change while it lives; the
  runtime already keeps the shapes of record types by the address of
  their declarations. No parser, tree reader (`ast_read`) or cache format
  changes. When `--selfhost` replaces a project's trees with the prom
  parser's, the types kept are dropped with them.
- **What each expression gets.** The type the checker gives it; for a
  value written out and checked against a type (a record, a list, an
  answer of a choice, a record given for a table), that type, its
  contextual type; for a record written without a type and without a
  contextual one, its structural type (`Type::Structural`, its fields
  sorted by name).
- **Variables.** For each flow, each variable made by `set`, `ask` or
  `add` gets the join (§2.3) of every value it is given; besides the rules
  of §2.3, an integer and a number give `number`, lists, tables and
  optional values join what they hold, two structural records with the
  same fields join field by field, and `[]` takes the item type of the
  other lists. PROM-63 made the join sharper (§6.6, *Made faster*): two
  records of different fields join to the declared type both widen to,
  `[]` written as a field fits a list of any type, and a variable of one
  record shape that a declared type has exactly takes that type. Definite assignment marks each read of a variable that may
  find it without a value (a branch that does not set it, a loop that may
  not run).
- **Holes.** Where the checker says `unknown` (most often a value made
  from a record written without a type), the types around fill the hole:
  a variable read where it surely has a value has its join, a loop item
  the item type of its list, a field of a structural record (or of a
  declared one) its type, `x with ...` of a structural record that record
  with the fields given, an item of a list its item type, `+`, `-`, `*` of
  integers an integer. Variables refer to each other (`set cx to cx with
  ...`), so this is a least fixed point: holes start as nothing known and
  rise each round until no variable's join changes, then are written; a
  flow whose types keep growing (`set x to [x]`) after 16 rounds keeps
  its holes. Only `unknown` is ever replaced, by a type every value there
  has.
- **`--selfhost`.** The checker written in prom gives no types. When a
  flow of a project it checked is first lowered, the Rust checker works
  the types out on the prom parser's trees, its diagnostics left out
  (`check::types`), once per project. The selfhost programs themselves
  (`selfhost/*.prom`, run by `prom check --selfhost`) are typed the same
  way, once per process: about 5 ms, which every `--selfhost` command
  pays once (keeping these types with the prebuilt trees of the selfhost
  programs would take it away; left for later). Making
  `selfhost/checker.prom` produce types is left for later too; nothing in
  T3-T10 needs it before the selfhost front end replaces the Rust one. (T56 made it, §6.56: the prom checker
  now gives these very types, and the front end written in prom no longer
  runs the Rust checker.)
- **What lowering takes from them** is what it took from its own
  inference: whether both sides of `+`, `-`, `*` or a comparison are
  integers, and the record type of `x with ...` (the shape kept, ir.md
  §4). An optional value is taken as its type there (a typed instruction
  checks and falls back, so `missing` only takes the slower way). The IR is
  otherwise the same; over every program of the repository (36 programs,
  2,565 flows) it has 3,063 `AddInt` instead of 2,633, 4,210 `BrCmpInt`
  instead of 4,161, 636 `SubInt` instead of 627, 38 `MulInt` instead of
  35, and the same 1,995 `UpdateField`s that keep a shape.
- **Measured** (Apple M1 Max, release build; `tests/selfhost_bench.rs
  phases`, best of 9, two runs): on `selfhost/`, lexer 58.2 → 58.8 ms,
  parser 85.8 → 83.5 ms, checker 31.2 → 29.6 ms, the three in one process
  183.1 → 176 ms (−4%). A whole `prom check --selfhost --no-cache
  selfhost` takes 2.28 billion instructions before and 2.35 after (+2.7%;
  202 → 209 ms, best of 15), and each of the 9 example projects about
  5 ms more (123 → 167 ms for the 9 commands): typing the selfhost
  programs once per process costs more than the typed instructions save
  in one short run. `prom check` (Rust) is unchanged (169 → 167 million
  instructions).
- **Checked.** Debug builds (and `PROM_TYPES_CHECK=1`) still work out the
  old inference beside the checker's types and panic, naming the flow and
  the place, wherever the checker's type is weaker than the old one.
  `tests/types.rs` lowers every flow of `examples/`, `tests/fixtures/`,
  `selfhost/` and `bench/` that way, on the Rust parser's trees and on the
  prom parser's, and keeps `PROM_TYPES_DUMP` and `PROM_IR_DUMP` of
  `tests/fixtures/typed/lowering.prom`.
- **Soundness.** The expression types are the checker's, with the gaps of
  §2.4: a variable's type where it is read is the checker's type there,
  which a later `set` of an `unknown` value can belie. T1 only uses them
  as hints that typed instructions check; T4 must type registers with the
  joins and definite assignment above and keep checked widenings (§2.4).

### 2.7. TIR, as built (T4)

T4 (PROM-55) builds §2.2-§2.5: every flow can be lowered to TIR and
verified. No engine runs it yet, so it is made only when asked:
`PROM_TIR_DUMP=flow1,flow2` prints the TIR of the named flows when they
are first lowered (next to `PROM_IR_DUMP`), and tests make it for every
flow. Nothing a program does changes.

**Where.** `src/runtime/tir.rs` (the instructions, the verifier, the
dump, the counts), `src/runtime/tir/lower.rs` (lowering) and
`src/runtime/tir/bridge.rs` (bridges). It sits in the runtime, next to the
IR, because lowering resolves names (flows, modules, options of choices)
as the runtime does, and both engines that will run it (T6, T7) are
there.

**How instructions are represented.** One shape for both engines:

- A flow is a list of **blocks**; block 0 is where it starts. A block is a
  list of instructions (`Inst`), which may fail but never jump, then one
  **terminator** (`Term`): `Jmp`, `Br` on a yes/no, `Switch` (to the
  block of a text or an option, a table of cases, the first written
  winning), `Ret`, `Yield` (the end of a branch of `together`), `Stop`,
  `Fail` (a message known when lowering), `NoMatch`. Blocks no jump
  reaches are left out, and jumps to blocks that only jump go on to
  where those jump. Cranelift makes one block of machine code per block,
  with a cold failure block for each instruction that may fail; the
  interpreter runs a block's instructions, then its terminator.
- **Operands are registers, nothing else.** Constants are loaded by
  `Const`, fields read by `Field`, so every operand has the type of its
  register, and the verifier checks each against its instruction.
  Instructions are flat and `Copy` (at most 24 bytes): registers, small
  numbers, and indices into the flow's tables (constants, texts, lists of
  registers, records, calls, questions, switches, the branches of
  `together`). Variable-length operands (the values of a call, a record,
  a list, a kernel function) are a list of registers in a table.
- **Registers are typed slots, not SSA values.** Each register has a
  `TypeId` and so a layout; the frame is a block of bytes, each register
  at an offset (8-aligned) worked out when lowering (`RegInfo::at`,
  `Tir::frame`). A register may be written more than once (a variable, a
  loop counter, a value worked out by two branches); the interpreter
  addresses it by its offset, Cranelift declares it a `Variable` (scalars,
  made SSA by `cranelift-frontend`) or a stack slot (aggregates). Inputs
  come first, then the variables, then the presence flags; loop items and
  temporaries follow in the order lowering makes them. Each temporary has
  a register of its own; packing them by liveness is left to later
  passes.
- **An instruction reads all its operands before it writes its
  destination**, which may be one of them (`set w to w with depth: 1`
  is `With w, w, depth, r`; `set total to total + i` is `Int Add total,
  total, i`).
- **Field reads carry the field's number** in the type's body; its offset
  is in the layout (`Body::fields`), and the dump shows both
  (`field r5.col@56`). A record kept in place is read at its register's
  offset plus the field's; a boxed one through its block.

**The instructions.** Typed: `Const`, `Copy`, `Convert` (never fails:
`integer` to `number`, `T` to `T, optional`, and widenings, below),
`Narrow` (`T, optional` to `T`, checked), `Int` (`+ - *` checked for
overflow, `div`, `rem`), `Num` (`+ - * /`), `Neg`, `ICmp`, `NCmp`, `Eq`
(today's `is` on two values of one type, by layout), `Not`, `IsMissing`,
`IsOption`, `Len` (`count`, `length`), `Kernel` (built-ins and text
operations, each at fixed types: `kernel_result` is both lowering's and
the verifier's table), `Record` (a record or an option of a choice with
fields, its fields in the body's order, a field left out marked so),
`Field`, `OptionField` (a field of a choice with fields: checked against
the option, or not when every option has it at one offset), `With` (one
field; `x with a: 1, b: 2` is two), `List`, `Index` (from 1, checked),
`ItemAt` (from 0, unchecked: only loops use it, after comparing with the
length), `Push`, `TableGet` (gives `T, optional`), `TableHas`,
`TableSet`, `TableRemove`, `Call`, `Together`, `Tick` (a round of `repeat
while`). Boundary: `ToDyn`, `FromDyn` (checked; `Why` says which of
today's messages a failure gives: a condition, a value a built-in checks
first, an input of a flow, an answer, ...), `Ask` (its values and answer
are `dyn`: `vm_ask` checks the answer, then `FromDyn` adopts it). On
`dyn`: `Dyn` (today's operations: a field, `[]`, `has`, `+`, the other
operators and comparisons, a built-in, a record, a list, `with`, `add`,
`set t[k]`, `remove`), and `Switch` on a `dyn` value. Since T10 (§4.8):
`Lift` (a field of a boxed record, handed over when the record is held
once) and `Deep` (where a flow is run in place, the depth check of its
call).

**Lowering.** From the tree and the checker's types (§2.6):

- **Registers take the checker's types**: an input its declared type, a
  variable the join of what it is given, a loop item the item type of
  its list, a temporary the type its instruction gives. Where the type
  an operation gives and the type its place holds differ, the conversion
  is explicit: `Convert` where it cannot fail, `Narrow` and `FromDyn`
  where it can (a checked widening, §2.4), `ToDyn` into a `dyn` place,
  and through `dyn` (`ToDyn` then `FromDyn`) where the types do not
  reconcile.
- **Widening** (§3.5) is wider than `Types::fits`: a record, declared or
  structural, widens to a declared record type when it has each of that
  type's fields (an optional one may be left out), each widening to the
  field's type; the fields the type does not declare go to its `extra`
  word. Lists, tables and optional values of such widen too (`widens`).
  This is how the selfhost parser's records written without a type
  (`{ kind: "if", line: ..., body: ... }`) become `node`s without a
  check.
- **Presence flags.** A variable that some read may find without a value
  (§2.1), the list or table of an `add`, `set t[k]` or `remove` that may
  have none, or a variable given by name to a flow where it may have none
  gets a yes/no register set at each `set`. A read that may find none is
  lowered as both cases: the value (as `dyn`), or the answer spelled like
  the name. The checker now records, for each `run`, which variables are
  surely set there, and for each `add`, `set t[k]` and `remove`, whether
  its target is.
- **Narrowing.** Where the checker says a value of `T, optional` is a `T`
  (after `is not missing`), lowering reads it with `Narrow`; reading a
  field of an optional record narrows with today's message (``cannot read
  `.f` of a missing value``). Inside `when s is circle:` and after `if s
  is circle` (and in the rest of an `and`), the option of a choice with
  fields is known, so its fields are read at that option's offsets;
  `set s` and loops whose body sets `s` forget it, as the checker does
  (core.md §5.13).
- **Calls** (§5): the values after `with` are worked out in written order;
  then, as `vm_start` checks them, every input must have a value (inputs
  given by name come from variables of that name, with their presence
  flag checked), then each is converted to its input's type in order
  (statically, or with `FromDyn` and today's ``input `x`: `` message).
  The callee's input types and result type are recorded with the call:
  the convention of §5.1 is a function of the layout (`passing`: a word,
  nothing, or the address of a slot). A flow run in place stays a `Call`
  (§5.2's inlining is T10's).
- `when` and `is one of` on written texts or answers become one `Switch`
  (options by number for a choice, texts for a text); other values, a
  chain of typed comparisons. `for each` is a counted loop over a copy of
  the list's register (`Len`, `ICmp`, `ItemAt`); `for each ... from ...
  to` stops at the last number before adding one, so it never overflows;
  `together` is one instruction and a block per branch, each ending with
  `Yield`.
- **Bridges** (§5.3): each flow has a `Bridge`, its signature with the
  shape today's runtime checks each input against. A dynamic caller
  enters a typed flow through `Bridge::enter` (missing inputs and
  `FromDyn` with today's checks and messages, in today's order) and gets
  its result back with `leave` (`ToDyn`); a typed caller runs a flow on
  the dynamic engine with `call_out` (`ToDyn`) and adopts what it gives
  with `back`.

**Verification** (§2.5), on every flow when it is made (release builds
too): every register named is in the frame, every operand has the type
its instruction needs (including constants, fields at their types, the
values of records, calls and kernel functions, a switch's cases), every
block ends and every jump goes to a block, each branch of `together`
yields a value of its register's type. A failure panics, naming the flow,
with its dump. The count balance of §4.4 is checked there too once
ownership is explicit (T5, §4.6).

**Gaps left to the engines** (settled by T6, §6.6: flows the checker
warned W0280 in run on the dynamic engine). Two checks have no counterpart today. A
`Narrow` where the checker says the value is there fails if it is not:
today such a value (a program that ignored warning W0280) is read as
`missing` by the next operation, which may give it on or fail with
another message. And a `FromDyn` of a value whose operation was not typed
fails when the value is not of the checker's type, where today the value
goes on. T6 decides, with `tests/engines.rs`, whether they fail with
today's message of the next operation or fall back.

**Types, refined.** T4 made the checker's types sharper in two places:
the structural type of a record written without a type now has the types
its values were found to have, where the checker left a hole (`{ at:
s.at + 1, errors: s.errors }` was `{ at: dyn, errors: dyn }`); and the
scalar types and `list of text`, `list of dyn` and `integer, optional`,
`number, optional`, which built-ins give, are always in the table. The
IR's typed instructions over the repository (37 programs, with the new
fixture): 3,165 `AddInt`, 4,214 `BrCmpInt`, 640 `SubInt`, 51 `MulInt`.

**What is typed.** Over every flow of the repository (38 programs counting
`selfhost/` as one, 2,892 flows, 153,886 instructions and terminators):
99.2% are typed, 0.8% cross the boundary, 0.1% work on `dyn`. Of the
selfhost project alone (308 flows, 16,803): 16,685 typed (99.3%), 103 at
the boundary, 15 on `dyn`. What is not typed, and why (all programs):

| How many | Why |
|---|---|
| 79, 77 | `ask`: the values it is asked about and its answer are `dyn` by design |
| 423, 405 | variables whose values join to `dyn` (T1's join: two records of different types, `{ at: 1, errors: [] }` joined with a `spot`, whose `[]` is a list of `dyn`): `FromDyn` where such a value goes into a typed place, `ToDyn` where a typed value goes into one |
| 162 | operations on those `dyn` values (a field, `+`, a comparison) |
| 36 | types the checker does not reconcile, converted through `dyn` (a checked widening) |
| 27 | `with` that makes a record of another type (a structural record given a field it lacks) |
| 9 | a variable read where it may have no value (the answer spelled like it) |

So the selfhost programs are all but entirely typed; what remains comes
from joins of variables, which a later refinement of §2.6 can take on.

**Cost.** TIR is made only by `PROM_TIR_DUMP` and tests, so `prom run`,
`prom test` and `--selfhost` pay nothing for it: they could not use it
yet. Making and verifying the TIR of every flow of the selfhost project
takes about 12 ms (308 flows, the layouts of its types included; 19 ms
with the checker's types worked out first; Apple M1 Max, release build).
What every command does pay is the checker's extra records (the
variables surely set at each `run`, the refined structural types, a few
more types): `prom check --selfhost --no-cache selfhost` takes 2.328
billion instructions before and 2.330 after (+0.1%), 195 ms both (best
of 15); `prom check` itself records no types and is unchanged.

**Tested.** `tests/tir.rs` makes and verifies the TIR of every flow of
every program of `examples/`, `tests/fixtures/`, `selfhost/` and `bench/`,
on the Rust parser's trees and on the prom parser's, prints the counts
above, and holds the selfhost project to at least 98% typed and at most 1%
on `dyn`; keeps `PROM_TIR_DUMP` of `tests/fixtures/typed/tir.prom`
(records, lists, tables, a choice with fields, optional values, `with`,
loops, `when`, `run`, `ask`, `together`) in `tir.dump`; and gives every
flow's bridge values made from its types (right ones come back the same
as today's check gives them; a missing input and a wrong one are refused
with the runtime's message). Unit tests (`runtime::tir::tests`) check
that the verifier refuses a register out of the frame, an operand of
another type, a field of another type, a jump out of the flow and a
result of another type.

## 3. Layouts

### 3.1. Principles

- A value of a type has one **layout**: a size, an alignment, the offset
  of each part, and where its counted pointers are (its *pointer map*).
  Layouts are computed once per project from the type table.
- **Immutable values may be stored in place.** Since no prom value is
  ever changed while another name can see it, whether a record lives in
  place (in a register, a list item, a field) or behind a pointer is
  invisible to the program. The compiler picks.
- **Small values have no count.** Integers, numbers, yes/no, choices,
  short texts and small records of those are copied as bytes.
- **Layouts are fixed per build**, written into the native code's cache
  key (ir.md §9) like the layout of `Value` today.
- **A word is 8 bytes on every target.** Pointers (blocks, the string of
  a text, the `missing` of a text) live in 8-byte words,
  whatever the width of a pointer. Where pointers are 32 bits (the
  browser playground, `wasm32`), a pointer is written with the high half
  of its word zero (`typed::mem::wr_ptr`), so code that reads the word as
  a `u64` (null, `missing`, options) sees the address; a text
  (`value::Text`) is 24 bytes there too, its last 4 bytes
  zero; lengths and room of lists are `u64` words. Before PROM-143 the
  32-bit build wrote 4-byte pointers and 20-byte texts into these words:
  a lookup of a key a table of texts did not have could read as an empty
  text, and texts were sorted 20 bytes apart. `scripts/wasm-vm.sh` (CI)
  runs the offline tests of every project, the bench programs and the
  selfhost lexer and parser on the typed VM built for `wasm32-wasip1` (in
  Node 24: Node 22's V8 crashes in its garbage collector during long
  WebAssembly calls, Chrome's does not) and natively, and the two must
  print the same, line for line.

### 3.2. Scalars

| Type | Layout | Size |
|---|---|---|
| `integer` | `i64`, checked for overflow as today | 8 |
| `number` | a tag (whole or not) and 8 bytes (`i64` or `f64`): a `number` keeps whether it is whole, which shows (`2` and `2.0` print differently) | 16 |
| `yes/no` | one byte, 0 or 1 | 1 (8 in a register) |
| a choice without fields (declared, or `one of` on an `ask` line) | one word: the number of the option, or, for an answer outside the list that went to `otherwise` (core.md §5.4), a pointer to its text (the low bit tells them apart) | 8 |

A choice compares with a written answer by its number, so `when` on a
choice is a jump table; it compares with a text (`is` between an answer
and a text, core.md §8) through the option's name.

### 3.3. Texts

A text keeps today's representation (`value::Text`, 24 bytes): a text of
at most 14 bytes is kept in place (no allocation, no count, compared as
two words), a longer one is a view of a shared string. Two changes:

- The layout is made fixed (`#[repr(C)]`, the tag in a known byte), so
  generated code reads a text's length and characters and compares short
  texts inline instead of calling the kernel (`prom_rt_is_text`).
- The shared string's count moves to the scheme of §4.5 (not atomic
  unless shared between threads).

### 3.4. Optional values

`T, optional` uses a **niche** of `T` where it has one, so it is no
larger than `T`:

| `T` | `missing` is |
|---|---|
| a pointer (list, table, boxed record, choice with fields) | the null pointer |
| `text` | a tag `Text` never uses |
| `yes/no` | 2 |
| a choice | a reserved option number |
| `number` | a third tag |
| `integer` | no niche: a word for the flag, then the `i64` (16 bytes) |
| a record in place | a flag byte after the fields |

### 3.5. Records

A record type, declared (`has`) or structural (§2.3), is a struct:

- **Fields at fixed offsets**, ordered by alignment then by declaration
  (not by name: the order of names is what the dynamic world shows, and
  `ToDyn` restores it, §3.9). `t.line` is one load.
- **In place or boxed.** A record is kept **in place** (in its register,
  in the list item, in the field of the record holding it) when its type
  does not hold itself (directly or through other records in place) and
  it is at most 8 words. Otherwise it is **boxed**: a pointer to a
  counted block (a count, then the fields). The limit is tuned by
  measuring in phase 4; the prototype (§8) keeps `token` (2 texts and 2
  integers, 64 bytes) and the parser's `parsed` result in place.
- **Extra fields.** Records are open: a record given as a `node` keeps
  the fields `node` does not declare and passes them on (core.md §4.4).
  A record type that can receive such a record has one more word,
  `extra`: null, or a pointer to the extra fields as `(name, Value)`
  pairs sorted by name. Giving a record of a wider type (a structural
  type with more fields, or a declared type with more fields) where `T`
  is expected is a **widening**: `T`'s fields are moved into place, the
  others into `extra`. A whole-program pass marks the types that never
  receive a wider record and are never read from outside (§2.3) as
  **closed**; they have no `extra` word. As built (§6.35): a type is
  open when a value made of a `Value` inside the program (`FromDyn`,
  what a flow on the dynamic engine gives) can be of it, at any depth, or
  when a value of an open type or of a type with more fields is widened
  to it; every other record type is closed. A value given to a run from
  outside that holds a field a closed type does not declare makes that
  run run on the dynamic engine.
- **Equality** (`is`) is generated per type: field by field, then the
  extra fields as values, with today's rules (a field left out is
  `missing`; `62` and `62.0` are equal).

### 3.6. Lists and tables

- `list of T`: a pointer to a counted block: the count, the length, the
  capacity, then the items **in place**, each with `T`'s layout. A list
  of tokens is one array of 64-byte structs; a list of integers an array
  of `i64`. The empty list is one static block, never freed (no
  allocation for `[]`).
- `table of T`: a pointer to a counted **hash table** from texts to `T`.
  Its keys are sorted only where the language shows an order: `keys of t`,
  JSON, printing, the trace. Before T2 a table was a sorted tree
  (`BTreeMap<Text, Value>`); the prototype measures the hash table 4.4
  times faster on a table of names (§8). This change does not need
  types, so it was made in the dynamic runtime first (§9, T2): there
  `value::Entries` is a hash table, keyed SipHash-1-3 with random keys
  (tables come from untrusted JSON under `prom serve`, so the hasher
  resists hash flooding), and the virtual machine runs *names* in 65 ms
  instead of 103.

### 3.7. Choices with fields

A choice with fields (core.md §5.13) is boxed: a pointer to a counted
block holding the option's number, then that option's fields at fixed
offsets. A field every option has, with the same type (`s.line`), is
placed at the **same offset in every option**, so reading it needs no
branch. An option without fields, or whose fields are all missing, is a
static block (no allocation). Options that are small and not recursive
may later be kept in place like records; it is not needed for M9. As built
(§6.25), a choice whose options hold only integers, numbers and yes/no
is kept in place: its option word, its `extra` word, then the option's
fields.

### 3.8. `dyn`

`dyn` is today's `Value`, 32 bytes, with today's operations. It is the
type of whatever §2.3 cannot type, and the type of the extra fields of
open records.

### 3.9. Crossing into the dynamic world

Each type has two conversions, generated from its layout:

- `ToDyn T`: a typed value to a `Value`. Records get their fields in the
  order of their names, extra fields merged in; optional fields that are
  missing are left out or `missing` exactly as today; choices become
  their answer; numbers keep whole or not.
- `FromDyn T`: a `Value` to a typed value, with exactly today's checks of
  outside values (`vm_start`, `vm_inputs`, the checks of `ask` answers)
  and their messages.

Everything observable already goes through `Value` and stays there:

| Where | What happens |
|---|---|
| The result of a run, `prom run` output, `expect result` | `ToDyn` of the result, then today's printing and comparison |
| Traces, `prom replay` | the trace records the run's inputs, its outcome and each `ask`'s values and answer: `ToDyn` at those points only; flows running each other record nothing |
| `ask` and providers | the values a question sees: `ToDyn`; its answer: checked as today, then `FromDyn` |
| `prom serve` | request JSON: `FromDyn` of the inputs; response: `ToDyn` |
| Error messages that show a value (no `when` matched, the checks of inputs) | made on the failure path, from `ToDyn` of the value, by today's code |
| The tree interpreter (`PROM_ENGINE=tree`, removed after prom 0.17, §6.72) | ran only on `Value`s (§6.4) |
| A flow that a phase does not type yet, or that runs on the old virtual machine | a **bridge** per flow signature: `ToDyn` of the values given, `vm_call`, `FromDyn` of the result |

`ToDyn` and `FromDyn` are the only code that knows both worlds, so their
tests (§9, T3) are where "byte for byte the same" is proved.

### 3.10. Layouts, as built (T3)

T3 (PROM-54) builds §3.1-§3.9 in `src/typed/`, used by no engine yet. What
was decided on the way, where the sections above left it open:

- **Where.** `typed::Layouts::new(&Types)` gives every `TypeId` of the
  table (§2.6) a `Layout`: size, alignment (1 or 8), a `Kind` with the
  offsets of its parts, and its **pointer map** (`Ptr`: a text, a `dyn`, a
  block of a type, a choice's word, an `extra` word, or the pointers of a
  record in place inside `T, optional`, behind its flag). Records in place
  inside other records have their pointers flattened into their holder's
  map. Copy, drop and compare are driven by these tables, one routine for
  every type (`src/typed/mem.rs`): generated code will do the same work
  at the same offsets, and these routines are its reference. The checker
  now also keeps the fields of each option of a choice with fields
  (`Types::variant`), which layouts need and the type table did not have.
- **Texts** (§3.3). `value::Text` is `#[repr(C)]`, 24 bytes: 16 bytes of
  head, then the address of the shared string at `TEXT_DATA_AT` (16). The
  tag is that word, not a byte: null for a text kept in place (head: the
  length in bytes, the length in characters, the bytes, then zeros), else
  the shared string (head: the view's byte range and character range,
  four `u32`). Two texts kept in place are equal when their first two
  words are. A text never has `1` there, which `text, optional` uses for
  `missing`. All zero bytes are the empty text. Generated code may rely on
  this layout; the shared string starts with its count, the signed count
  of §4.5 (as built: §4.7).
- **Optional values** (§3.4). As the table of §3.4, with: a choice's
  `missing` is the null word (option numbers are odd, `(n << 1) | 1`, and
  an answer outside the list is the address of a counted block holding
  its text, so neither is null), not a reserved option number; `integer,
  optional` is a flag byte at 0 and the `i64` at 8; a record in place has
  its flag byte after its fields, and only then are the pointers inside it
  looked at (`Ptr::Guarded`).
- **A field left out is not a field that is `missing`.** Today a record
  made without an optional field (`ticket { title: "x" }`) and one made
  with it `missing` print differently (`"due": null` or nothing) and are
  not equal (`is`). So a record keeps one bit per optional field, after
  its `extra` word, set when the field is left out; `ToDyn` leaves such a
  field out, and `FromDyn` sets the bit for an optional field the value
  does not have.
- **Records** (§3.5). Every record type, declared or structural, has the
  `extra` word in T3: which types never receive a wider record is the
  closed-type analysis of T10. Fields are placed by alignment (8 before
  1), then as declared; the `extra` word and the bits come after them; a
  record's alignment is 8. A record is **in place** when it does not hold
  itself through records in place (directly, or through `optional` fields
  of records in place: lists, tables, choices with fields and boxed
  records are pointers and break the chain) and its fields take at most
  8 words (64 bytes), the `extra` word and the bits on top: `token` (two
  texts, two integers) is 72 bytes in place. Over the 36 programs of the
  repository, 646 record types are in place and 483 boxed. A boxed record
  is a block: the count, then the same body. (Since T32 the limit is 10
  words, 80 bytes: §6.32.)
- **Lists** (§3.6): a block of the count, the length, the room, then the
  items in place, each the size of its layout (which is a multiple of its
  alignment). The empty list is one static block whose count is
  **immortal** (at or above `IMMORTAL`, never changed); `[]` allocates
  nothing.
- **Tables** (§3.6): a counted block holding a hash table (SipHash keyed
  at random, as `value::Entries`) from each key to the number of its
  item, and the items in place, in the order they were added. Keys are
  sorted only by `ToDyn`, through `Entries`, which shows them sorted.
- **Choices with fields** (§3.7): a block of the count, the option number
  (a word), then that option's fields, its `extra` word and its bits. A
  field every option has, with the same type and both optional or not,
  is at the same offset in every option. An answer outside the list (an
  `ask` whose `when` has `otherwise`, core.md §5.13) is the option number
  `u64::MAX`, then its text, then the `extra` word. Each option without
  fields has one block made with the layouts, its count immortal, given
  for every value of it without extra fields (no allocation); an option
  whose optional fields are all left out is allocated as any other (left
  for T10).
- **Counts** were atomic (`AtomicUsize`, as `Arc`'s) until T8; they are
  signed since (§4.7), immortal blocks at zero.
- **`ToDyn`** makes exactly today's `Value`: fields sorted by name with
  the extra fields merged in, a field left out left out, `missing` kept,
  whole or not kept, answers as `Value::Choice`, a choice with fields as a
  record with its `kind`.
- **`FromDyn`** comes in two forms. `Layouts::from_dyn` (outside values:
  inputs of a run, `prom serve`, tests) runs today's check itself,
  `Schema::conform` with the shape of the type (`typed::schema_of`, the
  shape `Runtime::schema` makes for the type as written), so the values
  it accepts, the value it gives (an absent optional field becomes
  `missing`, a text given for a choice becomes the answer, ...) and its
  messages are today's by construction; `from_dyn_input` adds today's
  ``input `name`: `` before them. Then the value is made typed.
  `Layouts::adopt` makes typed a value known to have the type (made by a
  typed flow, or an `ask`'s answer once `vm_ask` has checked it, which
  may be an answer outside the list: an input never takes one, as
  today). A value of another shape is an error, never undefined
  behaviour. Types today never checks (`dyn`, structural records,
  optional values) are adopted as they are. One pass that checks and
  makes the typed value at once can replace `conform` later, if the
  boundary ever shows in a profile.
- **Compare** (`is`) is today's `==` per type, including its corners:
  integers compare as numbers (as `f64`), `62` is `62.0`, a field left
  out is not a field that is `missing`, extra fields compare in order of
  their names. A stricter `same` (whole or not, the bits of numbers, how
  each field is there) is what the round trips are checked with.
- **Safety.** All zero bytes are, for every layout, a value that dropping
  frees nothing for (a null block, an empty text, the `Value`
  `Text("")`), so `FromDyn` fills zeroed memory, links each block in as
  soon as it is made, and on a failure drops what was made. A typed value
  must not outlive its `Layouts` (the blocks of options without fields
  are theirs).
- **Tested.** `src/typed/tests.rs` builds a table of types by hand (every
  niche, records in place and boxed, recursive records and choices with
  fields, a structural record, lists and tables of each) and checks the
  layouts, the round trips, `is` against `==`, copies and drops, and
  `from_dyn` against `conform`, on values made from the types
  (`typed::values::Gen`: integers at their extremes, `2.0` kept a
  number with a fraction, empty, 14- and 15-byte, non-ASCII and long
  texts and views of longer ones, optional fields left out and `missing`,
  extra fields, answers outside the list, recursion to a depth, and
  values made wrong in one place). These run under Miri (`cargo +nightly
  miri test --no-default-features --lib typed::`, also with
  `-Zmiri-strict-provenance`): no undefined behaviour, no leak.
  `tests/typed_layouts.rs` runs the same properties on every type of
  every program of the repository (36 programs, 2,049 types, about
  82,000 values; `from_dyn` against `conform` on 32,000 values, 20,000 of
  them refused), and, for every input of every flow, gives the runtime
  values `from_dyn` refuses: the runtime refuses each (18,571) when it
  starts the flow, with the same message.

## 4. Ownership

The model is the one of Lean 4 ("Counting Immutable Beans", Ullrich and
de Moura, 2019) and Koka's Perceus (Reinking et al., 2021): reference
counting made precise by the compiler, with values changed in place when
they are held once. prom's existing pieces fit it: values are immutable,
`src/runtime/ir/live.rs` already finds last reads, and copy on write
already exists.

### 4.1. What needs a count at all

Only values with a pointer: lists, tables, boxed records and choices with
fields, long texts, `dyn`, and records in place that hold one of those.
Integers, numbers, yes/no, choices, short texts and records of only those
have an empty pointer map: copying is copying bytes, dropping is nothing.
On the selfhost workload most fields read (`line`, `col`, `at`, `kind`,
`ok`) are of this kind, and so is the `place` a flow like `end_of` gives.

### 4.2. Owned and borrowed

Each register of a flow is **owned** (the flow must drop or give away its
value) or **borrowed** (someone else keeps it alive for as long as the
flow can read it).

- **Inputs are borrowed** unless the flow *consumes* them: stores them in
  a record, list or table it makes, gives them as its result, gives them
  to an owned input of another flow, or changes them (`with`, `add`,
  `set t[k]`). Inferred per flow, to a fixed point over each group of
  flows that run each other (Lean's borrow inference). `cur` in the
  selfhost parser is only read: borrowed, never counted. `after` (the
  `spot`) is consumed: owned, and moved along.
- **A field read from a borrowed record is borrowed** for as long as the
  record is (a `Path` today lends without copying; this generalizes it).
- **Loop items** (`for each t in tokens`) are borrowed from the list.

### 4.3. Moves, copies and drops from liveness

After lowering, a backward liveness analysis (today's `live.rs`,
generalized to typed registers):

- A read of an owned register that is its **last use** is a **move**:
  the value is handed over, no count changes, the register is dead.
- For records in place, liveness tracks **field paths** (`left.next.errors`,
  `inner.node`): a field can be moved out while the record's other fields
  are still read, as Rust allows partial moves.
- Any other read that must produce an owned value (it is stored, given,
  or changed) is a **copy**: for a value with pointers, one count up per
  pointer in its map (one for a boxed value).
- An owned register whose value is not moved on some path is **dropped**
  where it dies on that path (Perceus-style precise drops), not when the
  frame ends.

A move is never visible: no prom value changes in place while another
name can see it, so whether a read moved or copied cannot be observed.

### 4.4. In place when held once

- `x with f: v`: if `x` is moved in and is a record in place, the field is
  written in place (it is a local copy). If it is boxed and its count is
  1, the field is written in place; otherwise the block is copied first.
- `add v to l`, `l + [v]`, `set t[k] to v`, `remove`: the same test on the
  list's or table's block (today's `Append`, `Rc::make_mut`).
- **Reuse** (a later optimization, §9 T10): when a boxed value dies just
  before a value of the same size is made (`set left to { ok: yes, next:
  right.next, ... }`), its block is reused instead of freed and allocated.

The verifier (§2.5) checks that counts balance: on every path, each owned
register is moved, given or dropped exactly once.

### 4.5. What still needs counting, and atomicity

Counting remains where sharing is real: a value stored in two places (a
list item read and kept while the list is kept; a record given to two
records), a borrowed value that must become owned (stored or returned),
values held by both branches of `together`, and `dyn` values.

Counts are **not atomic** by default. A count is a signed word; a
negative count means the value is shared between threads and is changed
atomically (Lean's scheme). Before `together` hands the frame to its
threads, the values the branches can read are marked shared (a walk that
stops at values already marked). The constants of the IR (shared by every
runtime and thread of a project, ir.md §7) are **immortal**: a count that
is never changed. The prototype measures atomic counts at 27% to 38% more
time on record and list work (§8, `typed/arc`). As built: §4.7.

### 4.6. Ownership, as built (T5)

T5 (PROM-56) builds §4.1-§4.4 as a pass over the TIR of every flow of a
project (`src/runtime/tir/own.rs`) and the count balance of §2.5
(`src/runtime/tir/balance.rs`). No engine runs TIR yet: `PROM_TIR_DUMP`
and tests make it with ownership explicit. What was decided on the way:

- **Explicit in TIR**, so that T6's interpreter and T7's Cranelift follow
  it without an analysis of their own. Five instructions: `Dup r` (one
  more count of each pointer of `r`'s value, by its layout's pointer map,
  §3.10), `Drop r`, `DropField r.f` (one field of a record kept in place,
  or its `extra` word), `Move dst, src` and `Take dst, src.f` (a value, or
  a field of a record kept in place, handed over). `Narrow` and
  `Convert` to `T, optional` say `move` when they hand their value over.
  Every other instruction has a fixed convention for each operand: it is
  **given** the value (one count, now the instruction's: the values of a
  record or list, both operands of `with`, the list and value of `add`,
  the table and value of `set t[k]`, the table of `remove`, the inputs a
  callee takes, the value of `finish`, `yield`, `stop` and of a `when`
  that matches nothing) or **lent** it for its length (all the rest).
  `Copy`, `Field`, `ItemAt`, `Index`, `TableGet`, `OptionField`, `Narrow`
  and `Convert` to optional make **views**: the bytes, no count. So a
  view and a move are the same bytes to an engine; only `Dup`, `Drop` and
  `DropField` change counts. Each register has its `Own` (bytes, owned,
  borrowed); each call records which inputs the callee takes (§5.1).
- **Unwinds.** Each instruction that may fail has an unwind: the parts
  the flow holds there, less what it gives the instruction (an
  instruction that fails drops what it was given; a `together` that fails
  drops what its branches that ended gave). Failures are returned, never
  unwound (§5.1): the engine drops the unwind's parts and returns.
- **Parts.** Liveness follows each register with pointers as a whole, and
  a record kept in place by each field with pointers and its `extra` word
  (§3.5): a field is moved out (`Take`) while the others are still read,
  and what is left is dropped field by field (`Drop` of the whole when
  every part dies at once). A field of a boxed record, an item and a
  table's value are views inside a block: copied (`Dup`) when kept.
- **Borrowed registers.** A register is borrowed when every value it is
  given is a view (a constant, a field, an item, a copy, an input the flow
  borrows) and it is never given away: it is never counted. A view's
  **roots** are the owned parts it is a view of; a use of a borrowed
  register is a use of its roots, so they live as long (and are dropped
  after it). Where a root is set again, or changed in place, while a view
  of it is still live, the view is made owned instead (a `Dup` where it is
  made). So loop items, the fields of a borrowed input, the `last` of a
  loop that keeps the last value made, and `cur` walking a list are never
  counted.
- **Inputs** are borrowed unless the flow gives them away (stores them,
  gives them as its result, gives them to an input another flow takes) or
  the rule above makes them owned (prom inputs are never changed in
  place: E0243). Worked out per flow from the inputs of the flows it runs;
  each flow is looked at again when one of those changes, and since inputs
  only ever go from borrowed to owned, this ends.
- **Moves, copies and drops**, from a backward liveness of parts (a
  branch of `together` reads, at `together`, what it uses of the flow). A
  value given where it is dead after is moved, else copied (a `Dup`
  before); a value given twice to one instruction is copied once, and one
  both lent and given to one call is copied (the callee may change what it
  takes in place). A view into an owned register is a move (`Move`,
  `Take`, `move`) when its source dies there, else a `Dup` after. A part
  is dropped right after its last use; on an edge to a block where it is
  not live, at the start of that block when the edge is its only way in,
  else in a block added on the edge; before a block that ends the flow. A
  register an instruction both reads and writes (`set s to s trimmed`) is
  written to a temporary first, so that its old value can be dropped
  between; where nothing comes between, the temporary is folded back.
- **Nothing to count.** A part is **empty** where it holds nothing a drop
  would free: a constant without pointers or immortal (numbers, `[]`,
  texts of at most 14 bytes, `missing`, options), the `extra` word of a
  record the flow made, a view of an empty part. A must-analysis finds the
  parts empty on every path; they are never copied, dropped or unwound.
  So a record of integers the flow makes is never counted, and constants
  are never counted (§4.5). A longer text constant is a view of the flow's
  constants (a `Dup` where it is given, until T8 makes such texts
  immortal: since then they are empty parts too, §4.7); `table of ...`
  makes a table, so it is owned.
- **In place** (§4.4). `with`, `add`, `set t[k]` and `remove` change the
  value they are given in place when its block is held once, and copy it
  first otherwise. They say `once` when that is known: the value was made
  by the flow (a boxed record, a list of items, a table, or one of these
  changes) and since only moved, never copied, lent to a call, a kernel
  function or `together`; a record kept in place always is. The others
  test the count.
- **`together`.** Each branch borrows what the flow holds (a `Dup` where
  it gives it on), drops what it makes, and gives its value to the flow.
- **Verification** (§2.5): an abstract run of each flow over the state of
  each part (empty, moved or dropped, held *n* times, or a view of given
  parts) refuses a part read after it was moved or dropped, one given or
  dropped twice, a borrowed value dropped or given without a `Dup`, a part
  set while it holds a value, a value still held where the flow ends, two
  paths that reach a block in different states, a view read after one of
  its roots was dropped, given or set, and an unwind that is not exactly
  what the flow holds; each call's modes are checked against the callee's.
- **Counts** (instructions in the code, not instructions run). The
  selfhost project (308 flows): 870 `Dup` (2.8 a flow), 2,867 `Drop` and
  296 `DropField`, 283 moves; a naive scheme (a copy at every read of a
  register with pointers, a drop of every such value made) has 14,261
  copies (46.3 a flow) and 9,277 drops: 94% fewer copies, 66% fewer
  drops. 540 inputs are borrowed, 151 owned; of the registers with
  pointers, 3,414 are borrowed, 4,828 owned; 81 changes in place are known
  held once, 304 test the count; 263 blocks were added on edges. Every
  program of the repository (2,932 flows): 7,935 copies against 130,213.
- **Cost.** Made only by `PROM_TIR_DUMP` and tests; nothing else pays
  for it. For the selfhost project (Apple M1 Max, release build): about
  12 ms for the inputs' modes, 14 ms for the pass and 9 ms to verify,
  after the 24 ms of lowering. T6, which will make it for every run, may
  keep the modes of the last round instead of working them out again.
- **Tested.** `tests/tir.rs` makes ownership explicit on every flow of
  every program of the repository (on the Rust parser's trees and the
  prom parser's) and verifies its balance, and prints the counts above.
  `runtime::tir::own_tests` keeps the TIR of the hand-written cases of
  `tests/fixtures/typed/own.prom` (moves, copies, partial moves of
  fields, values live across loops and `when`, early `finish`, `stop` and
  failures, `together`, `with` held once and shared, a recursive flow, a
  view kept while its variable is set again) in `own.dump`; makes the
  verifier refuse hand-made TIR whose counts do not balance (a leak, a
  double drop, a borrowed value dropped or given, a read after a move, a
  view of a dropped value, paths that disagree, a wrong unwind); and runs
  flows on a reference interpreter of TIR over typed memory
  (`runtime::tir::reference`, tests only), with every block counted
  (`typed::track`): a block freed twice or counted after it was freed
  panics before its memory is touched, and a run must end with no block
  left. The hand-written cases run with their results checked, and so do
  1,228 flows of the repository (those whose instructions it runs: no
  `ask`, `dyn` or numbers), three times each on values made from their
  input types (3,684 runs): no leak, no double free, and every input a
  flow borrows is as it was.

### 4.7. Counts, as built (T8)

T8 (PROM-59) builds §4.5. What was decided on the way:

- **One scheme, one place.** `value::count` holds it, for the blocks of
  typed memory (`typed::mem`: records, lists, tables, choices with
  fields, answers outside the list, `extra` words) and for the strings of
  long texts (`value::Text`, whose string now starts with its count, as a
  block does, instead of being an `Arc`). The count is a signed word:
  above zero, the block is one thread's and the count is changed with a
  plain load, add and store; below zero, the block is shared between
  threads, `-n` is `n` holders, and the count is changed atomically (an
  acquire fence before a block is freed); zero, the block is immortal and
  never changed or freed by a count. So a copy is a load, a sign test and
  a store; a drop the same, a test for 1 freeing. The plain store is a
  non-atomic write: two threads changing the count of a block that is not
  shared is a data race that ThreadSanitizer and Miri report, rather than
  a count silently wrong.
- **Generated code** (§6.2.1) does the same inline: a copy is a load, a
  signed compare and a store, the shared and immortal cases in cold
  blocks; a drop tests for more than 1 (load, subtract, store), then 1
  (freed through the kernel), then the cold cases. A long text's string
  is counted inline the same way (the kernel function that copied texts
  is gone); a drop of an immortal string is nothing, of another one
  through the kernel, which may free it. The typed VM's operations
  (`DupBlock`, `DropBlock`, `DupText`, `DropText`, `Dup`, `Drop`) call the
  same Rust, inlined.
- **In place.** A block is changed in place only when its count is
  exactly 1: a shared block held once is copied first, so that what a
  shared block holds is always shared and marking can stop at shared
  blocks. A text's string (which holds no other counted block) is
  appended to in place when held once either way.
- **Marking.** `Layouts::share_value` walks a value by its pointer map:
  each block counted above zero is made negative and what it holds marked
  in turn (record fields, list items, a table's items and keys, a choice
  with fields' option, an answer's text); it stops at blocks already
  shared or immortal. `dyn` values and the extra fields are `Value`s,
  whose counts were always atomic.
- **Texts are always shared.** Every string a `Text` is made with starts
  shared (`-1`), never one thread's: a text goes into `Value`s freely,
  and the dynamic world hands `Value`s to other threads without marking
  them (its `together` gives each branch a copy of a frame of `Value`s,
  and values are kept between runs and runtimes). Only
  the typed engine could make texts of one thread, and each way such a
  text leaves typed memory (`ToDyn`, table keys, the kernel's calls of
  built-ins, traces) would have to mark it: not done, as the gain is
  small (a typed run of the selfhost check changes about 237,000 text
  counts against 1.1 million block counts, most of them where values are
  converted, which would mark them anyway).
- **Immortal constants.** The empty list and the blocks of options without
  fields were immortal already (a count of zero now). Long text constants
  of TIR are made immortal by lowering (`Text::constant`): made once per
  process in a table of them (a `Value` made from one may outlive the
  program, so they are never freed, and making a program again takes no
  more memory), never counted. Ownership (§4.6) now takes them as empty
  parts, so `Dup`s of them are gone from TIR: on the selfhost project 873
  → 793 `Dup`s; on every program of the repository 7,969 → 7,237. `dyn`
  constants are `Value`s and still counted (atomically, as today).
- **`together` runs typed.** A flow with `together` used to run on the
  dynamic VM unless its branches ran in turn; it now runs on the typed VM
  either way (it is still not compiled: the flows it runs are). Ownership
  records, for each `together`, the registers its branches read
  (`Tir::together_reads`, from its liveness). Before the branches start,
  the values in those registers are marked shared; then each branch runs
  on a thread of its own, as the dynamic VM's do, with a runtime of its
  own and a copy of the frame (views of the flow's values, which it
  borrows and only reads), its own values counted without atomics. A
  branch's value (its bytes) is given to the flow when the branch has
  ended and its runtime let go of its counts; on a failure, the values of
  the branches that ended are dropped and the traces kept as the dynamic
  VM keeps them. Debug builds count the blocks of the branches' threads
  too (`track::snapshot`, `start_with`, `take`, `merge`): blocks made on
  a branch's thread and freed on the flow's are not leaks.
- **Threads elsewhere** need nothing: typed blocks were and are seen by
  one thread only (each branch of the dynamic VM's `together` has a typed
  stack of its own; the crossings a program keeps between runs go from
  one runtime to the next under a lock, whole).
- **Tested.** `value::count` alone; `typed::tests` copies values of every
  type, marked shared, on several threads at once and drops the copies on
  other threads (under Miri too, with `-Zmiri-strict-provenance`);
  `runtime::tvm::tests::values_shared_by_branches_that_run_at_once` runs
  a flow whose `together` gives five branches lists, records, tables,
  choices with fields and long texts of the flow that they read, copy into
  values of their own and drop, thirty times over, on the typed VM (both
  ways: at once and in turn) and on compiled code, against the VM, blocks
  counted. Under ThreadSanitizer (nightly `-Zsanitizer=thread -Zbuild-std`
  on macOS arm64) it and the typed VM's, layouts' and values' tests run
  clean, and so does `tests/engines.rs` (`the_engines_agree`: every
  example and fixture, `together` ones included, on every engine);
  without the marking the same test reports data races on the counts (and
  then fails). The code Cranelift generates is not instrumented: it is
  covered by the counts of blocks and by the same tests.
- **Measured** (Apple M1 Max, release build, best of 11, before and after
  on the same machine one after the other). The estimate of §9 (20-30% of
  what is left of record and list work) is not met: nothing measurable
  on the selfhost check, up to 5% on the kernels. Uncontended atomics on
  this processor cost a few cycles more than a plain add, and what the
  typed engines spend their time on is elsewhere (§6.2.1, §6.6: the loop
  of the VM, conversions, widening, allocation): a typed run of the
  selfhost check changes about 1.1 million block counts and 0.24 million
  text counts in all. On compiled code the counts' code is larger (the
  shared and immortal cases are blocks of their own), so compiling
  executes about 5% more instructions; compiling takes as long (42-50 ms).

  | `prom check --selfhost --no-cache selfhost` | before | after |
  |---|---|---|
  | `vm` | 203.5 ms, 2.348 G instructions | 204.6 ms, 2.265 G |
  | `typed` | 201.5 ms, 2.678 G | 200.2 ms, 2.657 G |
  | `typed-native` (`PROM_NATIVE_BACKGROUND=0`) | 174.8 ms, 5.060 G | 176.5 ms, 5.317 G |

  | `tests/typed_proto.rs` (two runs each) | `typed` before | after | `typed-native` before | after |
  |---|---|---|---|---|
  | *scan* (n = 200,000) | 31.2, 30.5 ms | 30.5, 30.5 ms | 6.87, 6.76 ms | 6.49, 6.50 ms |
  | *descend* (n = 20,000) | 40.5, 40.8 ms | 40.4, 39.8 ms | 12.09, 12.08 ms | 11.86, 11.84 ms |
  | *names* (n = 200,000) | 46.1, 45.4 ms | 46.0, 45.7 ms | 29.6, 29.3 ms | 29.5, 29.3 ms |

  The `vm` (whose texts now count their strings this way too, shared)
  executes 3.5% fewer instructions, in the same time. What T8 gives is
  mostly what it enables: `together` on the typed engines, and counts
  that T9 and T10 can rely on being cheap.

### 4.8. Toward Rust, as built (T10)

T10 (PROM-61) takes the levers of §9's T10 row one at a time, measures
each and keeps what pays. A profile of the native engine on the selfhost
front end before it (`prom check --selfhost --no-cache selfhost`, Apple M1
Max): the generated code about 38% of the samples; the typed VM's
functions for the instructions the code generator does not inline about
27% (`k_slow`: `add` past a list's room, tables, `split`, lists written
out, options of choices with fields, `list + list`); freeing
(`free_block`, `drop_ptrs`: lists of tokens, the parser's `parsed`
records) about 17%; `malloc` and `free` about 15%. The checker's own run
was the worst: 59% of its samples in `k_slow`.

What was built, in the order it was measured, each step on top of the
ones before (the lexer, parser and checker in one process,
`Session::once().check`, and the checker's run alone, given what the
parser read; best of 60, wall time):

| Step | front end | checker |
|---|---|---|
| before (`origin/main`, 0.8.0) | 52.6 ms | 20.6 ms |
| blocks freed kept for the next block of their size | 49.8 | 20.6 |
| `a + [x]` adds in place | 50.0 | 20.7 |
| fields lifted out of records held once | 49.5 | 20.4 |
| `split`, `lines`, `trim`, `join` typed; `+` of an empty list shares; `add` and tables through functions of their own | 46.4 | 18.8 |
| small flows run in place | 43.7 | 18.8 |
| options of choices with fields made inline | 42.9 | 18.5 |
| Cranelift's `speed` for flows with a loop | 42.0 | 18.4 |

- **Reuse of dying blocks (§4.4), dynamically.** The blocks a run makes
  were counted first: about 250,000 a run of the front end, 81,000 of them
  the parser's `parsed` record (248 bytes), made by nearly every flow of
  the parser and read once by its caller, which then makes its own. A
  block whose last count goes is now kept on a list of its size (up to 64
  words, at most 64 blocks of each size, a thread's own:
  `typed::mem::reuse`) and given, zeroed, to the next block of that size
  made on the thread, without the allocator. 52.6 → 49.8 ms. A reuse the
  ownership pass makes explicit (Perceus' reset and reuse: `Drop x;
  Record y` of one size reusing `x`'s block in place) was not built: the
  cache already takes the allocator out of every such pair, in one flow
  and across flows (a callee's `parsed` dropped by its caller, the next
  made by another callee), and what is left of a pair (the cache's
  thread-local list, about 1.5% of the samples, and zeroing the block)
  bounds what an explicit reuse could add at about 2%; its cost would be
  a reset instruction, the verifier's balance of tokens, and every engine
  taught both. `PROM_BLOCK_CACHE=0` turns the cache off (for
  AddressSanitizer, which then sees every block freed); it is off under
  Miri unless `PROM_BLOCK_CACHE=1`. Debug builds count a block given to
  the cache as freed and one taken from it as made (§4.6), so a use of a
  block after its last count still panics.
- **In place when held once, more often.** Two shapes of the selfhost
  programs copied a list or a table on every change:
  - `set xs to xs + [x]` made a new list of every item of both (`list +
    list` lends its values, §4.6). Lowering now makes `a + [x, y]` a copy
    of `a` then an `add` of each item, so `xs`'s list grows in place when
    nothing else holds it (as the dynamic IR's `Append` does, ir.md). This
    found a bug of `add`: a list held twice was copied with twice the room
    of the list it was copied from, not of its items, so a list copied on
    every `add` doubled its room each time (after 40, an allocation of
    2^41 items failed): it is now twice its items.
  - `set vars to w.vars; set vars[k] to v; finish with w with vars: vars`
    (the checker's `with_var`, `report_one`, `check_run`, ...) read a field
    of a boxed record and copied it (`Dup`), so the table was held twice
    when changed, and copied whole every time. A pass after ownership
    (`tir/lift.rs`) makes such a read a `Lift`: when the record's block is
    held once, the field is handed over and left zero bytes (which
    dropping frees nothing for), else copied as before. As far as counts
    go, a lift is the read and the `Dup`, and the verifier checks it so.
    The pass makes one only where, on every path from it, nothing reads
    the record but its other fields until a `with` of that field is given
    it, or it is dropped (a `with` of another field gives the record it
    makes, which is followed instead), where no copy or view of the whole
    record is made anywhere in the flow, and where the field is read
    nowhere else. 112 in the selfhost programs (after flows are run in
    place, below). The tables still copied are those another value really
    holds too (the checker keeps the names known before a loop, to restore
    them after it).

  Little alone on time (50.0 and 49.5 ms), but they take out a cost
  quadratic in the length of the list or table.
- **Fewer trips through the typed VM.** The code generator now calls
  functions of their own (no spill of every register, no lookup of the
  instruction) for `add` past a list's room (which grows a list held once
  with `realloc`), `table[key]` and `has`, and makes an option of a choice
  with fields inline, as a boxed record; the kernel makes `split`,
  `lines`, `trim` and `join` of typed texts directly (they went through
  `Value`s), shares the other list of `a + b` when one is empty, and
  hashes a key once in `set t[k]`. 49.5 → 46.4 ms, then 43.7 → 42.9 ms;
  the checker 20.4 → 18.8, then 18.5 ms.
- **Small flows run in place (§5.2), before ownership**
  (`tir/inline.rs`). A flow of at most 24 instructions that runs no other
  flow (once those it ran were put in place), asks nothing, has no
  `together`, nothing on `dyn`, changes nothing in place (`with`, `add`,
  `set t[k]`, `remove`), whose types hold (no W0280, no value never of its
  type, §6.6) and whose inputs have distinct names is put in place in
  every flow that runs it (but one with `together`): its registers become
  the caller's, an input it never sets is read where the value given is,
  the register every `finish` gives becomes the call's, and each `finish`
  goes on after the call. A new instruction, `Deep`, first fails as the
  call would where flows already run each other 1,000 levels deep.
  Ownership then works on the whole: what the flow only read is borrowed,
  the record it gives is made in the caller's register. The selfhost
  programs: about 960,000 calls a run of the front end before (`peek`
  192,000, then `code_of`, `nothing`, `place_of`, `end_of`, `is_keyword`,
  `is_name`, `text_at`); 453 calls put in place, the TIR 17,217 → 24,344
  instructions. 46.4 → 43.7 ms; the checker the same. Two settings were
  measured and left: putting in place the flows that change a value in
  place too made the checker 2% slower (a `with_var` put in place loses
  its lift: the caller holds the walk too); 12, 16, 40 and 48 instructions
  instead of 24 gave 45.5, 44.2, 43.3 and 43.9 ms, the code growing 35% to
  51% (41% at 24).
- **Cranelift's level per flow (§6.2.1).** `speed` for every flow made the
  code about 1.5% faster and compiling 25-40% slower; `speed` for the
  flows with a loop (a block that jumps back) and `none` for the others is
  the default now (`PROM_NATIVE_OPT=loops`; `none` or `speed` set every
  flow): 1.2% on the front end, compiling the selfhost programs 46-55 →
  52-62 ms, on threads, and not at all once the code is in the user's
  cache. The cache names an entry compiled at `speed` apart.
- **Closed records (§3.5): not built here; built in T35 (§6.35).** Its bound was measured by leaving
  the `extra` word out of every record's pointer map (unsound in general;
  built only for the measure): 42.4 → 41.1 ms on the front end, the
  checker the same. The types that would gain most are the lexer's tokens
  and the parser's nodes, and those are exactly the ones values cross into
  from outside (the reads of `.prom-cache/selfhost/` made typed, the
  inputs of a run), which may bring fields a type does not declare: a
  sound analysis leaves them open, and the gain with them. (T35 closed
  them anyway: a value from outside does not open a type; one that holds
  a field a closed type does not declare sends the run to the dynamic
  engine, §6.35.)
- **Bounds checks hoisted: not built.** Loops over a list's items already
  read them unchecked (`ItemAt`); leaving out every check of `[i]` that is
  left (built only for the measure) changed nothing measurable (42.1 →
  42.0 ms). Constant folding and common subexpressions in TIR were not
  tried: the generated code is about a third of a run, spread thin over
  the flows.

**Tested.** `tests/engines.rs` on every engine, blocks counted, now with
`tests/fixtures/offline/in_place.prom` (walks changed in place and some
kept, lists added to and some kept, a flow run in place at the depth
limit and one level past it, texts cut into pieces short and long, ASCII
and not); `runtime::tir` and `tvm` tests (the dumps, the verifier on hand-
made TIR, kept programs of the new format, 2, with `Lift` and `Deep`);
`typed::tests::blocks_freed_are_made_again_zeroed`; under Miri
(`typed::`, `tvm::tests::miri`, and the new test with the cache on) and
under AddressSanitizer with the cache off (the TIR, typed and typed VM
tests, and `the_engines_agree`); `--selfhost=compare` with `native` and
`vm` on every example and `selfhost/`, cold and warm, with and without
`--no-cache`; `scripts/native-smoke.sh`.

**Measured** (Apple M1 Max, release build, best of 15 wall time unless
said; before is `origin/main` at 0.8.0, run alternately with after on the
same machine):

| | before | after |
|---|---|---|
| `prom check --selfhost --no-cache selfhost`, user cache filled, `native` | 72.6 ms | 65.3 ms |
| the same, `vm` | 142.6 ms | 134.2 ms |
| `prom check --selfhost selfhost`, warm, `native` | 35.7 ms | 33.9 ms |
| the same, `vm` | 46.5 ms | 43.9 ms |
| `--no-cache`, no user cache (`PROM_CACHE_DIR=`), `native` (best of 7) | 119-124 ms | 127-128 ms |
| `--no-cache`, an empty user cache made and written (best of 7) | 135 ms | 141 ms |
| 9 examples, `prom check --selfhost --no-cache` (best of 7 each, summed) | 141-144 ms | 156-158 ms |
| 9 examples, `prom test --offline`, warm | 39 ms | 38-39 ms |
| in one process (`selfhost_bench phases`): lexer, parser, checker; the three in one session; the command | 28.2, 29.6, 21.1; 53.1; 76.5 ms | 24.4, 25.0, 18.7; 42.8; 64.7 ms |

So the front end's own run is 20% faster and the checker's 11%, but a
command gains less: what is around the run grew. The selfhost programs'
typed program is 41% larger, so making its operations once it is read
from the user's cache takes 2.6 ms instead of 1.9, and every short
`prom check --selfhost` of a small project (which runs on the typed VM
before the machine code is loaded) about 1.5 ms more (10%); a run that
makes the typed program and compiles it (no user cache) about 4% more,
the passes having more to do (ownership on larger flows, about 4 ms more
on threads, and compiling at `speed`).

**The gap to Rust.** The Rust front end checks `selfhost/` in 17.5 ms as a
command (`prom check --no-cache selfhost`, 3.2 ms of it starting the
process), about 13 ms in the process. Against it, the prom front end is
3.7 times as slow without its caches (65.3 ms), 1.9 times with them
(33.9 ms), and 3 times in one process (42.8 ms). A profile after: the
generated code about 38% of the samples; freeing 18% (`drop_ptrs` alone
13%: the end of a run drops the lexer's tokens, their copies in the
parser's chunks and cursor, and the trees, item by item through the
layouts' tables); the typed VM's functions 14% (down from 30%); `malloc`
and `free` 8% (from 15%); texts cut by characters (`k_part_text`, the
lexer's `characters col to col of line`) 5%; building the character index of a
long non-ASCII text 3%. Warm, the run is about 15 ms of the 34; the rest
is the process (3 ms), reading `.prom-cache/selfhost/` (about 8 ms) and
making the largest file's read typed (about 5 ms), which keeping the
reads typed in the cache would take away. What would close more of the
gap is less the levers of this ticket than the shape of the programs and
of their values: texts kept as views cut by bytes rather than by
characters, tokens that are not copied into every list that holds them,
and dropping a structure that dies whole at once.

## 5. Calls

### 5.1. Calling convention

Each flow compiles to one function:

```text
status flow_f(ctx, in_1, ..., in_n, out)
```

- `ctx`: the running flow's context (the runtime, the depth, the failure
  slot, the constants), as today.
- **Inputs by type**: a scalar (`integer`, `yes/no`, a choice, a pointer
  to a boxed value) in a machine register; a value of more than one word
  (a `number`, a text, a record in place) by the address of the caller's
  slot. A borrowed input's slot stays the caller's; an owned input's slot
  is given away (the caller does not drop it).
- **Result**: in a machine register when it is a scalar, else written
  through `out`, the address of the caller's slot for it.
- **Status**: 0 when the flow finished; otherwise it stopped, failed or
  is waiting (a `Halt`, kept in `ctx`), and the caller returns it at once
  after dropping what it owns. Failures are returned, never unwound.
- The depth of flows running each other is counted in `ctx` (1,000
  levels, 250 in a browser, with today's message).

### 5.2. No checks of statically checked calls

A `run` whose values the checker proved to have the input types (with
§2.4's widenings) makes **no check** of them: `vm_start`'s checks of
outside values, the shapes given to inputs and the input-checking part
of `Inputs` all go. They stay only where values come from outside
(`FromDyn`, §3.9) and on checked widenings (§2.4).

Inputs given by name (`run peek with at: i`, the others taken from
variables of the same name, core.md §5.6) are resolved when lowering, as
today. A flow run in place (ir.md §6) stays a lowering-time inlining of
TIR; it gives the code generator straight-line code to optimize across.

### 5.3. Flows on other engines

During migration, a typed flow can run a flow that is not typed yet (or
the other way around): the call goes through the callee's bridge (§3.9),
which converts the values given and the result. A flow with `together`
compiles like any other (its branches are functions given to the
runtime's `together`).

## 6. Code generation and engines

### 6.1. Built-ins and the kernel

The built-ins and the operations too large to inline (texts: `part`,
`+`, `characters`, `split`, `lower`...; lists: growing, `sort`; tables;
conversions; failures with their messages) are functions of the runtime
kernel, as today. They take typed values and, for the generic ones, the
**layout** of the items (size, alignment, pointer map, and the generated
copy, drop and compare functions): generic over layout, not over type, so
one `sort` serves every list. Generated code calls them directly with
their typed arguments; there is no `vm_step` for typed code.

### 6.2. Cranelift (JIT and `prom build`)

The native engine compiles TIR instead of the IR:

- Field reads are loads at fixed offsets; integers stay in machine
  registers; overflow is `sadd_overflow` and a branch to a cold failure
  block; a short text compared with a written one is two word compares;
  `when` on a choice is a jump table; a list item is a bounds check and a
  load.
- A `run` is a direct call of the callee's function (§5.1).
- Flows are still compiled on first use and kept in `.prom-cache/native/`;
  the cache key gains the layouts of the project's types (any change of
  a layout is a miss). `prom build` compiles every flow ahead of time, as
  today; its code still holds no address of the compiling process.
- Code is compiled with Cranelift's `speed` level where it pays. Today
  the engine uses `none`; on the prototype's typed loop both give the
  same code (§8), so the level is a measured choice, not a requirement.

#### 6.2.1. Typed native code, as built (T7)

T7 (PROM-58) builds §6.2 as a second engine, then called
`PROM_ENGINE=typed-native`, not the default; `PROM_ENGINE=native` still
meant the dynamic native engine, and `prom build` compiled from TIR only
when asked (`PROM_BUILD_TYPED=1`). Since T9 (§6.9) it is
`PROM_ENGINE=native`, the default, and `prom build` compiles from TIR
unless `PROM_BUILD_DYN=1`. The code is in `src/runtime/tvm/tnative.rs` (the
runtime side: context, frames, kernel functions, compiling, the cache,
ahead of time) and `src/runtime/tvm/tnative/codegen.rs` (Cranelift from
TIR). What was decided on the way:

- **The typed VM's frames.** Compiled code runs on the frames of §6.6: each
  register at the offset lowering gave it, holding its type's layout. So
  an instruction the code generator does not compile runs on the same
  frame through the typed VM's own function for it (`t_inst`), and a flow
  it does not compile runs on the typed VM. Registers of one word or one
  byte (integers, yes/no, choices, the addresses of blocks) are kept in
  machine registers (Cranelift variables); they are written to the frame
  only before a kernel function reads them there (an instruction run by
  the typed VM, an unwind, a `switch` the kernel decides), and read back
  after one may have written them (`Tir::defs_uses`). Everything else is
  loads and stores at fixed offsets.
- **Calling convention** (§5.1, adapted to frames). A flow's code is
  `status f(ctx, env, frame, out)`. The caller pushes the callee's frame on
  a stack of its own (a bump of a pointer in chunks that never move, a call
  of the kernel only when a chunk is full), copies each value given into
  the callee's input register (an input the callee borrows stays the
  caller's, one it takes is its, as the ownership pass decided), and calls
  through the callee's `Env`. The callee checks and counts the depth
  (today's limit and message), zeroes the registers some path reads before
  it writes them (`ops::zeroed`, §6.6), writes what it gives through `out`
  and returns 0; or drops what its unwind says it holds and returns 1, the
  failure in the context. Failures are returned, never unwound. Inputs are
  not passed in machine registers: the caller writes them where the
  callee reads them, which keeps the typed VM and compiled code on one
  frame layout and makes the fallback free. (Since T20, §6.20: the values and the
  depth are given in machine registers, what a flow gives returned in one
  when it is a word, and each flow makes its own frame, or none.)
- **No address in the code.** The kernel functions are found in a table in
  the context; the flows a flow runs, its frame size and the constants
  that hold pointers (long texts, `dyn` values) through its `Env`, made in
  the process that runs it; the empty list's block through the context.
  Short texts, numbers, options and `missing` are immediates. So the code
  has no relocation at all: the same bytes are kept in the cache and
  written into executables, and a call of another flow is an indirect call
  through its `Env` (where the code of a flow not compiled is a function
  that runs it on the typed VM, or on the dynamic VM under the W0280 rule
  of §6.6, from the frame the caller made).
- **Inline**: constants, copies and moves, integers (`+ - *` with
  `sadd_overflow` and friends, `div` and `rem` rounded down, each to a cold
  block failing with today's message), comparisons (as numbers, or exactly
  for loop counters), `not`, `is missing` and `Narrow` by niche, `is` on
  texts (two words when both are kept in place, else the kernel), integers
  and yes/no, `IsOption`, `Len` of lists and texts, field reads (fixed
  offsets, through the block of a boxed record), `OptionField`, records
  (kept in place: stored; boxed: a block from the kernel, then stored),
  `with` (in place; a boxed record held once changed in place, else the
  typed VM copies it), `add` (in place when the list's block is held once
  and has room), `[i]` (a bounds check and a load), loop items, `Tick`,
  `Dup`, `Drop` and `DropField` (each pointer of the layout counted inline:
  a block's count, signed (§4.7), changed by a plain load, add and store
  when above zero, atomically when below, not at all at zero, the block
  freed by the kernel on its last count; a text only when shared, its
  string's count copied the same way inline, dropped through the kernel
  unless immortal; the
  `extra` word, a choice's answer outside the list and a `dyn` value
  through the kernel), `when` on a choice (on the option word, a jump table
  by `cranelift_frontend::Switch`) or a choice with fields (on its option),
  on a text kept in place (two-word compares; a shared text through the
  kernel), and a structural record widened to a declared one whose fields
  are moved (§3.5; through `widen_copy` otherwise). `part`, `starts_with`,
  `ends_with`, `contains`, `+` of texts and the character tests (one ASCII
  character inline) call kernel functions directly. Everything else
  (tables, lists made whole, `ToDyn`, `FromDyn`, `ask`, `dyn`, numbers,
  the other built-ins) runs through the typed VM's function. For the
  selfhost programs: 16,657 TIR instructions inline, 1,085 through the
  kernel.
- **Which flows are compiled**: every flow the typed VM runs typed
  (`Mode::Typed`); a flow with `together` runs on the typed VM (since T8
  with its branches on threads of their own, §4.7), the flows it runs
  compiled.
- **Compiling.** On the first run on the engine, every such flow of the
  project is compiled on threads (as TIR is made, §6.6) and loaded into one
  `JITModule`; by default on a thread of its own, the program starting
  meanwhile on the typed VM and moving to compiled code as it calls flows
  once the code is in place (each `Env`'s code is swapped atomically;
  `PROM_NATIVE_BACKGROUND=0`, or `prom::runtime::compile_in_background`,
  compiles first; tests do). Cranelift's level was chosen by measuring:
  `none` and `speed` give code of the same speed on the selfhost programs
  (106 against 115 ms in one process), and `none` compiles faster (46-52
  ms against 64-68 ms for the 308 flows), so `none` (`PROM_NATIVE_OPT`
  picks). Since T10 (§4.8) the default is `speed` for the flows with a
  loop and `none` for the others (`PROM_NATIVE_OPT=loops`). The backtracking register allocator is kept: the single-pass one
  halves compiling but makes the code about 20% slower.
- **The cache** (`.prom-cache/native/`, as today's native engine; off with
  `--no-cache`): one entry per flow, named by a fingerprint of what the
  code generator reads of its TIR (registers, instructions, constants,
  records, switches, unwinds, the inputs of the flows it runs, the
  registers to zero), under a key naming the build of prom, the target,
  the code generator's settings, the kernel table and a hash of the layouts
  of every type of the project (any change of a layout is a miss). For the
  selfhost programs it takes compiling from about 50 ms to about 5 ms;
  since PROM-64 their code is kept in the user's cache, `--no-cache` or
  not (§6.7).
- **`prom build`** (the default since T9; `PROM_BUILD_TYPED=1` before): the object holds each compiled
  flow's bytes as they are and the table of their fingerprints; the
  program is marked typed, so the executable runs on the typed native
  engine and finds each flow's code by the fingerprint of the TIR it makes
  again (no code is compiled in the process; a flow not found runs on the
  typed VM).
- **Tested.** `tests/engines.rs` runs every example, fixture and checker
  input on `typed-native` too, twice (compiling, then from the cache, every
  flow found there), blocks counted (debug builds: a run that leaves one or
  frees one twice panics); `prom run` of each test's flow gives the same
  output, messages, exit code and trace as on the VM; and each test's flow
  built from TIR does what `prom run` does.
  `runtime::tvm::tests` runs every case it runs on the typed VM on compiled
  code too and compares the two. `prom check --selfhost=compare` gives the
  same document on every example and on `selfhost/`. `tests/typed_proto.rs`
  is now a benchmark of the real engines against the hand-written model.
  The kernel functions are plain Rust over the typed VM's own (tested
  under Miri there); the generated code itself cannot run under Miri, and
  is checked by the block counting above and by a run of the engine's
  tests under AddressSanitizer.

**Measured** (Apple M1 Max, release build, a busy machine; best of 11,
wall time).

| | `vm` | `typed` | `typed-native` |
|---|---|---|---|
| `prom check --selfhost --no-cache selfhost` | 201.5 ms, 2.34 billion instructions | 235.1 ms, 3.14 billion | 183.1 ms (191.1 ms compiling first), 5.68 billion (0.61 s of processor time on 8 threads) |
| the lexer, parser and checker in one process (`selfhost_bench phases`, compiling left out) | 53.9 + 83.2 + 29.1 = 168.3 ms | 59.3 + 90.9 + 44.4 = 196.5 ms | 29.9 + 42.7 + 32.0 = 106.3 ms |
| compiling the 308 flows | — | — | 46-52 ms (about 300 ms of processor time); about 5 ms from the cache |
| *scan* (`bench/typed/kernels.prom`) | 53.9 ms | 53.1 ms | 24.0 ms (hand-written model 2.4 ms) |
| *descend* | 65.0 ms | 42.4 ms | 12.1 ms (2.1 ms) |
| *names* | 56.5 ms | 46.4 ms | 29.8 ms |

So the estimate of §7 (6-10×, 20-35 ms) is missed by far. Compiled code
runs the selfhost front end 1.6 times as fast as the VM once compiled
(5.4× on *descend*), but a whole `prom check --selfhost --no-cache`
gains only about 10%: compiling costs about as much as it saves in one
short run (the cache, off with `--no-cache`, removes 90% of it; nine
example projects, each a short command, take 726 ms against 167 ms on the
VM, compiling each time), and what is left is not dispatch. A profile of
the compiled front end: the generated code itself about 14% of the
samples, conversions between typed values and `Value`s (the `dyn` joins
of §2.7, the values each phase is given and gives back) about 25%,
allocation and freeing about 15%, counts and drops of values done by the
kernel (blocks freed, records widened by name, `widen_copy`) most of the
rest. The kernels show the same: a list of structural records widened to
`list of token` item by item (*scan*), counts kept atomic (T8). What would
move it: fewer `dyn` joins and structural types (§2.6, PROM-63), counts
not atomic (T8), reuse and closed records (T10), and less code per flow
(1.2 MB of machine code for the selfhost programs, about 13 Cranelift
instructions per TIR instruction), which would make compiling cheaper.

### 6.3. The virtual machine gets typed instructions

The virtual machine interprets TIR directly: frames of typed slots,
typed instructions (`IAdd` reads two `i64` at two offsets), the same
kernel functions as native code. So:

- the browser playground (WebAssembly, no Cranelift) gets the gains of
  layouts, moves and unchecked calls, if not those of machine code;
- **both engines run one IR**, made and verified once: they can only
  differ in how an instruction is carried out, which is small and
  tested instruction by instruction;
- a flow the native engine cannot compile runs on the typed VM with the
  same frames, as today's native engine falls back to the VM.

The dynamic IR and its VM stay, behind `PROM_ENGINE=vm-dyn`, for one
release after the typed engines become the default, then go. (They went
after prom 0.17, §6.74.)

### 6.4. The tree interpreter

The tree interpreter (`src/runtime/code.rs`, `PROM_ENGINE=tree`) stayed
dynamic: it was the reference, small and obviously right, and the most
independent check on the typed engines. It never saw a typed value. It
was removed after prom 0.17 (§6.72), as the first step of moving
lowering into prom: the four engines left are compared with each other,
`vm-dyn` the reference (until it went too, §6.74: `native` and `vm` are
compared with each other and with every flow run with every value
`dyn`).

### 6.5. Staying byte for byte the same

`tests/engines.rs` already runs every example, fixture and checker input
on every engine and compares output, messages, exit codes and traces. It
gains the typed engines. Because every observable value goes through
`ToDyn` and today's printers (§3.9), a difference can only come from a
typed operation computing a different value or failing differently;
those are tested at the source:

- each typed instruction against the dynamic operation it replaces, on
  generated values (property tests);
- `FromDyn`/`ToDyn` round trips on every type of every program in the
  repository, with values generated from the types;
- the selfhost programs (`--selfhost=compare`), which exercise records,
  lists, tables and choices with fields at scale.

### 6.6. The typed virtual machine, as built (T6)

T6 (PROM-57) builds §6.3: `PROM_ENGINE=typed` (`vm` since T9, §6.9)
runs flows on a virtual machine of TIR (`src/runtime/tvm.rs` and `tvm/`).
It was not the default until T9. What was decided on the way:

- **Made once per project.** The first run on the engine lowers every
  flow of the project to TIR, makes its ownership explicit and verifies
  it (§2.7, §4.6), then makes each flow's code; the project keeps it
  (`Project::shapes`, next to the IR) and every run of the project uses
  it. Lowering, ownership (the inputs' modes in rounds, each flow of a
  round on its own) and verification run on threads, one flow at a time
  (at most 8; one in WebAssembly). For the selfhost project (308 flows)
  that is about 25 ms after the checker's types (13 ms, which the virtual
  machine pays too), against about 60 ms on one thread. TIR was not kept
  on disk then: with the passes on threads it was a small part of a run
  (below); since PROM-66 the selfhost programs' is kept in the user's
  cache, with the type table it names (§6.10).
- **The engine's code.** Each flow's TIR becomes one flat list of
  operations (`tvm::ops::Op`, at most 24 bytes) whose operands are
  offsets in the frame, with what the layouts say worked out once: the
  size of each copy, the offset of each field read (in the register for a
  record kept in place, in the block for a boxed one), how `missing` is
  told (a null word, a byte, a text's data word), which values hold one
  block or one text (so `Dup` and `Drop` are one count). Constants are
  words written in place (a long text or a `dyn` constant as a view of
  the flow's constants, §4.6). An integer comparison and the branch on it
  are one operation; a jump to the next block is none. Instructions that
  need more (records, `with`, `add`, tables, kernel functions, `ask`,
  `dyn`) keep their TIR form and run in a function of their own.
- **Frames.** A frame is a run of words on the engine's stack (chunks
  that never move). It is not zeroed: a forward analysis
  (`tvm::ops::zeroed`) finds the registers some path reads, drops or
  unwinds before writing them (a variable that may have no value yet, its
  presence flag) and only those are zeroed, zeroes being a value of every
  type that dropping frees nothing for (§3.10). Debug builds fill the rest
  with a pattern no value has.
- **Calls** (§5.1). A `run` of a flow that runs typed does not recurse
  into the interpreter: the caller's place is kept and the loop goes on in
  the callee, as in today's virtual machine. The values given are copied
  into the callee's frame: those it borrows stay the caller's, those it
  takes are its. A failure is returned, never unwound: the flow that fails
  drops what its unwind list holds, then each flow it ran in drops what
  its `Call` held. The depth is counted with today's limit and message.
- **Bridges.** A run starts through the flow's bridge: today's checks of
  the values given (`vm_start`, in its order, with its messages), then
  the values made typed; what the flow gives goes back through `ToDyn`. A
  typed flow runs a flow that does not run typed (below) with its values
  made `Value`s, on the dynamic virtual machine, and adopts what it
  gives. A flow the dynamic machine runs runs every flow it runs there.
- **Which flows run typed.** All, except: a flow where the checker warned
  of a value that may be missing and is used unchecked (W0280, below), a
  flow that runs one of those (transitively), a flow with two inputs of
  one name (the last one is kept: left to the dynamic machine). Until T8,
  a flow with `together` ran here only when its branches run one after
  another (`Runtime::in_order`: the playground, WebAssembly), else on the
  dynamic machine, which runs them at the same time (the trace of a block
  that fails holds the questions of every branch, so running them in turn
  would differ); since T8 its branches run here at the same time too
  (§4.7). `PROM_TYPED_STATS=1` prints which flows run where
  and why, and the time the program took to make.
- **The gaps of §2.7 (W0280).** A `Narrow` where the checker says the
  value is there, and a `FromDyn` of a value whose operation was not
  typed, can fail where today's runtime goes on, with `missing` or a value
  of another type, until the next operation fails with its own message or
  takes it. Both happen only where the checker's types do not hold, and
  the checker's types fail to hold only where it warned W0280 (a value
  that may be missing, used without a check): the other gaps of §2.4 are
  checked widenings, which fail exactly where today's checks do. So the
  checker now notes each flow it warned W0280 in (`Types::is_unsound`),
  and such a flow, and every flow that runs it (its result may then not
  be of its type either), runs whole on the dynamic virtual machine:
  observably as today, by construction, with no deferred failures to
  reproduce. A program without the warning runs typed. Were one of the two
  checks to fail all the same (a checker bug), the run fails with a
  message that names the broken assumption (`a value the checker found is
  there is missing`, `a value of another type than the checker's`)
  rather than going on with a value of the wrong layout.
- **Crossings.** A `dyn` variable (the join of two record types, §2.7)
  makes typed values cross into `Value`s and back again and again; the
  selfhost checker gives its `scene` (all the books and symbols) through
  one to every flow it checks. A conversion that copies the whole value
  each time makes that quadratic (`walk` took 580 ms). So the values that
  crossed are kept (`typed::Crossings`): a list, table, boxed record or
  choice with fields made into a `Value` gives the same `Value` the next
  time it crosses (with the shapes it remembers, so today's check of it
  is one look), and that `Value` made typed gives the same block. Each
  entry holds a count of its block and a clone of its `Value`, so neither
  changes in place while kept (the engine therefore tests the count where
  TIR says `once`); an entry is the same value both ways (§3.10's round
  trip). They are kept from one run of a project to the next (the lexer's
  tokens are the parser's input), at most 131,072, and let go with the
  project. (PROM-63 keeps fewer: see *Made faster* below.)
- **Widening** (`Conv::Widen`) is done on typed memory: fields moved into
  the places of the declared type, the others into `extra`, an optional
  field left out marked so, item by item for lists and tables; what
  `FromDyn(ToDyn(x))` makes, without the `Value`s (a choice with fields
  still goes through them).
- **Kernel functions** on texts that the selfhost programs use most
  (`part`, `starts_with`, `contains`, `is_letter`, `+`, `text_of` of an
  integer) and on lists (`first`, `last`, `+`, `part`, `is one of`,
  `keys`, `characters`) work on typed values; the others make `Value`s of
  their values and call today's function (`text_builtin`, `sort`, ...),
  so their results and messages are today's by construction. Operations
  on `dyn` values are today's (`binary`, `compare`, `add`, `item`, the
  built-ins by name as `vm_builtin` runs them).
- **Corrections to T4.** Loops compare their counter as integers, as
  today's loops do (`ICmp` with `exact`); comparisons the program writes
  compare as numbers (`f64`), as today. The message of a key of `remove`
  that is not text names `remove ... from`, as today. Each `ask` keeps the
  documents given with `with`.

**Tested.** `tests/engines.rs` runs every example, fixture and checker
input on the typed engine too (the outcome of each test, failure messages
included; the document of the checker written in prom, and the tests on
its trees), with every run's blocks counted (debug builds: a run that
leaves a block, frees one twice or touches a freed one panics), and `prom
run` of the flow of each test of each example and fixture, with a provider
answering what it pretends, gives the same output, messages, exit code and
trace on both engines. `runtime::tvm::tests` runs a flow for each typed
instruction and kernel function (integers at their extremes, numbers whole
and not, texts short, long and non-ASCII, records kept in place and boxed,
optional fields left out and `missing`, extra fields, lists, tables, a
choice and a choice with fields, structural records widened, calls,
recursion past the depth limit, `repeat while` past its limit, `stop`,
`together`) on values made from its input types (`typed::values::Gen`, 30
seeds; 600 in a longer run, 40,000 runs) and by hand at each instruction's
edges, against the virtual machine: the same values, the same failures
and messages, no block left. (The one difference found: `-` of the least
integer, which the virtual machine's debug build panicked on and its
release build gave back; since PROM-63 every engine fails it with `number
too large`, as `+`, `-` and `*` past the integers do, and
`tests/fixtures/offline/overflow.prom` checks it on each.) `prom check --selfhost=compare` gives the same
document as the Rust checker on every example and on `selfhost/` with
`PROM_ENGINE=typed`. The playground builds for WebAssembly, takes an
engine (`set_engine`, or `"engine": "typed"` in a run request), and its
tests run the picker's examples on both engines. The engine's tests run
under AddressSanitizer, and a few flows of each kind under Miri
(`cargo +nightly miri test --no-default-features --lib tvm::tests::miri`,
also with `-Zmiri-strict-provenance`): frames and constants copy words as
`MaybeUninit<u64>` and read pointers as pointers, so pointers keep their
provenance.

**Measured** (Apple M1 Max, release build; best of 11, wall time), as T6
left it; PROM-63's numbers are below.

| | `vm` | `typed` |
|---|---|---|
| `prom check --selfhost --no-cache selfhost` | 204 ms, 2.34 billion instructions | 243 ms, 3.15 billion instructions |
| of which: the checker's types of the selfhost programs (both) | 7 ms | 7 ms |
| of which: TIR, ownership, verification and code of its 308 flows | (IR lowered as flows run) | 22 ms (on threads) |
| peak memory | 53 MB | 125 MB (the crossings kept) |
| *scan* (`bench/typed/kernels.prom`, n = 200,000) | 65.6 ms | 62.8 ms |
| *descend* | 659 ms | 433 ms (1.5×) |
| *names* | 61.7 ms | 53.2 ms |

(The native engine, for comparison: 379 ms on the selfhost check, its
compiling included.)

**Where the time goes**, from a profile of `prom check --selfhost
--no-cache selfhost` on the typed engine: the loop of the engine itself (dispatch of
about 23 million operations; the commonest are copies of a word, branches,
constants, integer comparisons fused with their branch, text comparisons,
calls and drops of texts) about 25% of the samples, the functions that run
the instructions it does not inline (records, `add`, tables, kernel
functions) 15%, making the program (on threads, so more samples than its
22 ms of wall time) 11%, conversions between typed values and `Value`s
(the `dyn` joins of the selfhost programs, and the values a run is given
and gives back: the lexer's tokens, the parser's trees) about 12%, and
allocation and freeing (records, texts, lists) about 10%.

So the typed engine is not yet the 2-3× of §7's estimate on the selfhost
front end. The representation's gains are there where the work is records
and lists (*descend*), but they are eaten by what TIR still does that the
dynamic machine fused long ago (a field read, a constant, a count, a
comparison and a branch are each an operation; the dynamic IR reads `a.b.c`
as one operand), by the conversions at `dyn` joins (§2.7: 423 of them in
the repository), and by allocation in records and texts. What would move it:
fewer `dyn` joins (a sharper join of record types, §2.6), constant operands
and fused operations in TIR, records reused when they die (T10), and the
counts made not atomic (T8); and native code from TIR (T7), where an
operation is a few machine instructions instead of a dispatch.

**Made faster (PROM-63).** Each lever measured on its own; kept where it
paid. Numbers: Apple M1 Max, release build, best of 11 wall time of `prom
check --selfhost --no-cache selfhost` (a machine shared with other work,
so ±3 ms), instructions retired, peak resident memory; before is
`origin/main` with T7 (PROM-58), after is this ticket.

- **Sharper joins (§2.6), in `src/types.rs`.** The checker's own types and
  diagnostics are unchanged; what changes is the table lowering reads:
  - two records of different fields join to the declared record type
    both widen to (`Types::widens`, extra fields kept in `extra`), the one
    with the most fields when several do (the parser's
    `{ kind: "name", ... }` and `{ kind: "list", items: ... }` join to
    `node`);
  - `[]` written as a field (`{ at: 1, errors: [] }`) is a list of
    `nothing`, which fits and joins a list of any type (so that record
    joins with `spot`);
  - a variable that only ever holds records of one shape, which exactly
    one declared type has (same field names, each value fitting), and
    lists, tables and optional values of such, takes that declared type,
    and a record written out where such a type is wanted is made of it at
    once (`lower::record`), not made structural and widened;
  - holes also take the join of a variable whose checker type merely holds
    `dyn` (`list of dyn` for a list made with `add`), a list written out
    whose items are records written without a type, and `first of xs`,
    `last of xs`.

  What is typed (`tests/tir.rs`, 40 programs with the new fixture): before,
  99.1% typed, 1,185 instructions at the boundary, 135 on `dyn`; after,
  99.7%, 375 and 36. The selfhost project: 103 at the boundary and 15 on
  `dyn` before, 13 and 4 after (99.9% typed); `walk`'s `scene`, the
  parser's `spot` and `node` variables are typed now. What is left is a
  variable given two unrelated types (`add_statement`'s `value`: a record
  or what `expression` gives), `ask`, and `with` that adds a field.
  Alone this took the check from about 230 to 210 ms and 3.13 to 2.88
  billion instructions (timed to 10 ms then). The test now holds the selfhost project to 99.8% typed
  and 0.1% on `dyn`.
- **Fewer, fatter operations (`tvm::ops`), from a count of the operations
  run and of pairs of them** (a temporary counter, not kept): 22.6 million
  operations before, the commonest pairs a text constant then a text
  comparison then a branch (1.2 million), a jump to a block that only
  tests and branches (0.8 million), a constant then an integer comparison
  or `+`, a field of a record kept in place copied out only to be compared.
  The code step now fuses, with no change to TIR: a comparison of texts,
  integers or `is_letter`/`is_numeric`/`is_mark` with the branch on it
  (`BrTextEq`, `BrICmp`, `BrCharTest`; the yes/no is not written when only
  the branch reads it); a constant operand into the operation
  (`IAddK`, `ISubK`, `BrICmpK`, `TextEqK`) when its register is written
  once, by that constant, and the constant's own write when nothing else
  reads it; a copy (a field of a record kept in place, a variable) read
  once, by the next operation, which then reads the original in place; and
  a jump to an operation that branches, returns or jumps, which takes its
  place (the test of a loop at its end). 17.0 million operations run after
  (−25%). Alone: 210 → 200 ms, then 190 ms with the forwarding of copies.
  Folding `Dup` and `Drop` into moves was not done: T5 already makes a
  move where a value dies, and the counts show no hot `Dup`/`Drop` pair
  with a copy (the drops left, 0.9 million of texts, mostly test a short
  text and do nothing).
- **Conversions and memory.** The bridges' shapes are now the project's
  shared ones (`Runtime::shared_schema`), as `vm_start`'s are: one shape
  per record type, so a value checked for one flow is known to fit all,
  and lowering no longer builds a fresh shape tree for every input of
  every flow (that alone was 18 MB and a few ms). The crossings keep only
  lists and tables at the top of a value converted or right inside it
  (`KEPT_DEPTH`: the tokens a run of the lexer gives back, found again when
  the checker is given them), and nothing of what a run is given; a run
  drops the `Value`s it was given once they are typed, and
  `Runtime::run` drops its map of inputs. With the joins sharper, the
  conversions a run makes inside itself are few, so this costs nothing
  measurable; peak memory 123 → 79 MB. A cache bounded more tightly, or
  none (tried: 220-240 ms, 73 MB), is slower. The rest of the memory is
  the program (about 9 MB: TIR, code, types) and the trees the checker is
  given, held twice while it runs: as the parser's `Value`s and as the
  checker's typed records (the parser's `node`s are not the checker's
  `declaration`s, so they are converted, not shared).
- **Build cost.** The passes keep each flow's slots and regions across
  the rounds of ownership, the effects of an instruction are worked out
  without allocating (`own::Few`), and a round of few flows runs on the
  calling thread: ownership 11 → 9.5 ms, verification 2.9 → 2.4 ms;
  making the program 22 → about 17 ms after the checker's types (7.5 ms,
  which both engines pay). A cache of verified TIR on disk was not made:
  `--no-cache` (what is measured) would not read it, and the type table
  whose ids TIR names would have to be kept too; making the program on a
  thread of its own while the project loads was tried and gave nothing
  (the run waits for it almost at once).

| `prom check --selfhost --no-cache selfhost` | before | after |
|---|---|---|
| `vm` | 197.5 ms, 2.335 G instructions, 55 MB | 198.3 ms, 2.344 G, 55 MB |
| `typed` | 232.1 ms, 3.123 G, 121 MB | 196.7 ms, 2.668 G, 79 MB |
| `typed-native` (`PROM_NATIVE_BACKGROUND=0`) | 188.0 ms, 5.374 G, 146 MB | 169.6 ms, 5.047 G, 107 MB |

| `bench/typed/kernels.prom` | `vm` | `typed` before | `typed` after |
|---|---|---|---|
| *scan* (n = 200,000) | 64.9 ms | 63.2 ms | 39.5 ms |
| *descend* (n = 200,000) | 661.6 ms | 433.4 ms | 417.4 ms |
| *names* (n = 200,000) | 62.6 ms | 53.2 ms | 52.0 ms |

Tested as T6 is (`tests/engines.rs` on every engine, `typed-native`
included, blocks counted; `--selfhost=compare` with `typed` and
`typed-native` on every example and `selfhost/`); `runtime::tvm::tests`
has a flow `fused` that takes every fused operation both ways, on
generated values and by hand at the integers' edges, also under Miri
(with `-Zmiri-strict-provenance`) and AddressSanitizer.

So the typed engine now runs the selfhost check as fast as the virtual
machine, not the 1.5× faster PROM-63 aimed at, and in 1.45× its memory,
not 1.2×. A profile after: the engine's loop 38% of the run (17 million
operations at about 3 ns), widening the parser's records to `node` 8%
(their extra fields made `Value`s: the parser builds every node twice),
the conversions where runs begin and end 12% (the project's trees checked
against their shapes and made typed for the checker, its result made a
`Value`), kernel functions and records 6%, making the program 6%. What is
left needs more than this engine: native code (T7, now faster too:
188 → 170 ms) where an operation is not a dispatch, a checker whose input
is the parser's typed trees (no conversion between runs), and records
reused when they die (T10).

### 6.7. One typed run for the front end, as built (PROM-64)

PROM-64 keeps values typed across the phases of the front end written in
prom, so the typed engines no longer convert the lexer's tokens and the
parser's trees into `Value`s and back between phases. Each step was
measured on its own and kept where it paid. Numbers: Apple M1 Max, release
build, a machine shared with other work (±3 ms), best of 11 wall time of
`prom check --selfhost selfhost`; before is `origin/main` with PROM-63.
Measured again on top of PROM-59 (T8), the same within the noise:
before 203.5 / 200.5 / 158.2 ms (`vm` / `typed` / `typed-native`,
`--no-cache`), after 219.6 / 161.9 / 90.5 ms; cached, before 80.8 /
104.7 / 95.9 ms, after 71.0 / 75.7 / 64.2 ms.

- **The parser makes the checker's tree.** The checker's types of the tree
  (`checker.tree`, `declaration`, `type_node`, `expectation`, the records
  `field_decl`, `option`, `input`, `test_input`, `pretend_line`,
  `expect_result`, `argument`; `statements.statement`, `when_arm`;
  `values.expr`, `field_value`) now list every field of every kind of node
  the parser gives (`end_line` and `end_col` everywhere, `with` and
  `prompt` of `ask`, `description` of fields and options, and a `kind`
  field in the records), and `selfhost/parser.prom` makes its nodes as
  values of those types: a record written out where one of them is wanted
  (`run read_statement with n: { kind: "if", ... }`) is made of it at once
  (§2.6). Its results (`parsed`) keep what they read in a list of its sort
  (`exprs` and `statements` always there, the rarer sorts optional), and
  where it starts and ends in a small closed record (`node`), so no node is
  widened to a declared type with its other fields made `Value`s in
  `extra` (§3.5). The tree's `Value` (`ToDyn`, what `tree_of`, `ast_read`,
  `--selfhost=compare` and `tests/selfhost_parser.rs` read) is the same as
  before, field for field. The selfhost programs' TIR: 88 widenings before
  (most of them to the parser's `node`), 12 after, none in the parser; 7
  instructions at the boundary and 1 on `dyn` (13 and 4 before). The
  number token's value is read with `... as number otherwise 0.0`: a
  number token always reads as a number, and the checker's type is not
  optional.
- **One run.** `checker.check_sources` takes the project and the text of
  each file, reads each file with `parser.read_of` and checks the project
  in one run (`crate::selfhost::Session::check`), so the tokens and trees
  go from the parser to the checker as typed values. Rust gives texts in
  and reads the report out; what was read is given back (`give_reads`, made
  `Value`s) only when it is kept: by a session that keeps reads in memory
  (`Session::new`, `prom lsp --selfhost`), for the files the cache of
  `.prom-cache/selfhost/` did not have, or when the trees are wanted
  (`--selfhost` on `run`, `test`, `serve`, `build`, and the LSP).
  `prom check --selfhost --no-cache` uses `Session::once`, which keeps
  nothing. A file the cache has is given with what it holds (`read`), so
  the checker takes it without reading the file again.
- **Native code of the selfhost programs in the user's cache.** The machine
  code of the selfhost programs' flows is kept in the user's cache
  (`cache::user_dir`: `PROM_CACHE_DIR`, else `~/Library/Caches/prom`,
  `%LOCALAPPDATA%\prom`, `$XDG_CACHE_HOME/prom` or `~/.cache/prom`; in
  `.prom-cache/native/` there), with or without `--no-cache`, for
  `typed-native` and `native` alike (`Shapes::keep_code_in`): an entry is
  found by the build of prom, the target, the code generator's settings,
  the layouts of every type and a fingerprint of the flow's TIR (§6.2.1),
  so it is the same for every project the selfhost programs check and can
  never be another program's; `--no-cache` is about the project's own
  cache. It was not built at build time instead: `build.rs` only includes
  the lexer, the parser and the codec of the parse cache (it cannot run
  the crate it builds), so making TIR and Cranelift code there would need a
  second build of prom inside the build. `PROM_CACHE_DIR=` (empty) turns it
  off: that is the cold number below.
- **Made while the project loads.** `Runtime::prepare` makes what the
  engine needs before the first flow runs (the checker's types; for the
  typed engines the program; for `typed-native` its code), and the front
  end calls it on a thread of its own as soon as it starts, while it loads
  the project and reads what `.prom-cache/selfhost/` kept (about 25 ms for
  the selfhost files); the run waits for what is not ready (the project
  keeps all of it in `OnceLock`s). With `--no-cache` there is little to
  overlap (the project loads in about 1 ms); with the cache it hides the
  typed program (about 26 ms) behind the reading.
- **Values given by the front end are not checked first.** What
  `crate::selfhost` gives a run is its own (texts, records it builds, and
  what the selfhost programs gave before), so the typed engines adopt it
  without today's check of outside values (`Runtime::trusted`); a value of
  another type still fails the run, never undefined behaviour. With the
  cache this was about 5 of the 17 ms of making the cached tokens and trees
  typed. The dynamic engines check as always.
- **Kernel functions.** A value a built-in just made (`split`, `lines`,
  `sort`, numbers, the values of `widen` done through `Value`s) is made
  typed without the crossings (§6.6), which looked it up and kept it for
  nothing (`t_adopt_made`); `lines` and `split` write their list of texts
  directly; `normalize` of an ASCII text is the text.

| `prom check --selfhost selfhost` | before | after |
|---|---|---|
| `vm`, `--no-cache` | 201.1 ms, 2.404 G instructions, 58 MB | 212.3 ms, 2.590 G, 58 MB |
| `typed`, `--no-cache` | 198.3 ms, 2.733 G, 84 MB | 160.8 ms, 2.280 G, 41 MB |
| `typed-native`, `--no-cache` (`PROM_NATIVE_BACKGROUND=0`) | 160.9 ms (173.1 ms), 5.10 G, 111 MB | 90.2 ms (91.9 ms), 1.67 G, 45 MB |
| `typed-native`, `--no-cache`, no code cached (`PROM_CACHE_DIR=`) | 158.9 ms (173.0 ms) | 123.2 ms (133.8 ms) |
| `vm`, cached | 79.7 ms | 71.2 ms |
| `typed`, cached | 103.9 ms | 75.6 ms |
| `typed-native`, cached | 96.6 ms | 65.0 ms |

Step by step (`--no-cache`; `typed-native` with its code cached from the
step that keeps it in the user's cache on):

| Step | `vm` | `typed` | `typed-native` | cached: `vm` / `typed-native` |
|---|---|---|---|---|
| before | 198.3 ms | 194.3 ms | 154.6 ms | 78.0 / 94.2 ms |
| the selfhost programs' code in the user's cache | 197.3 | 196.3 | 129.5 | 77.2 / 93.5 |
| the parser makes the checker's types, one run | 221.3 | 168.4 | 97.4 | 81.2 / 97.6 |
| `Runtime::prepare` on a thread | 221.0 | 168.5 | 96.3 | 72.7 / 71.8 |
| the rare sorts of `parsed` optional | 216.7 | 167.3 | 95.5 | 72.6 / 73.0 |
| built-ins' values not kept as crossings | — | 163.8 | 92.6 | — |
| `split`, `lines`, `normalize` | — | 161.3 | 89.5 | 70.1 / 69.7 |
| values from the front end not checked first | 214.5 | 162.0 | 90.3 | 70.6 / 65.4 |

In one process (`selfhost_bench phases`, compiling left out; lexer,
parser, checker, then the three in one session as the command runs them):
`typed-native` 28.2 + 37.1 + 28.7, 94.4 ms in one session before; 25.9 +
30.7 + 20.8, 53.4 ms after. `typed` 166.1 → 127.4 ms. `vm` 170.6 →
186.6 ms.

What did not pay, or costs:

- **The virtual machine is slower on `--no-cache`** (201 → 212 ms, +8%
  instructions): it gains nothing from typed trees (its values are shared
  `Value`s either way), and the parser now makes, for each node, the node,
  a small record of where it is and a list of one, and checks each node
  against its option when it is given to `read_expr` and the like. With
  the cache it is faster (80 → 71 ms), from `Runtime::prepare`. Making
  `parsed` carry every sort as a list that is always there was worse
  still (221 ms): most of them are now optional.
- **Without the code cache** compiling the selfhost programs is still
  about 40 ms of work on threads (the run starting on the typed VM
  meanwhile): 123 ms against 90 ms.
- Reading what `.prom-cache/selfhost/` keeps (about 25 ms for the selfhost
  files, `value_codec` on one thread) and making it typed (about 12 ms)
  are now most of the cached run besides the checker (about 16 ms); a
  file whose tree is cached is still made typed from `Value`s. Decoding on
  several threads would make both engines faster there; it was not done
  here (PROM-65 did it: §6.8).

Tested as before (`tests/engines.rs` on every engine with blocks counted;
`tests/selfhost_parser.rs`, `tests/selfhost_tree.rs`,
`tests/selfhost_checker.rs`; `--selfhost=compare` with `vm`, `typed`,
`typed-native` and `native` on every example and `selfhost/`, with and
without the cache), and the typed engine's tests and
`tests/selfhost_checker.rs` on `typed-native` under AddressSanitizer.

### 6.8. Loading `.prom-cache/selfhost/`, as built (PROM-65)

PROM-65 takes reading what `.prom-cache/selfhost/` keeps off the critical
path of a cached `prom check --selfhost` on every engine. Numbers: Apple
M1 Max, release build, best of 11 wall time of `prom check --selfhost
selfhost`; cold is with `selfhost/.prom-cache/selfhost/` removed before
each run (the selfhost programs' machine code stays in the user's cache),
warm with it filled; before is `origin/main` with PROM-64.

| `prom check --selfhost selfhost` | cold before | cold after | warm before | warm after |
|---|---|---|---|---|
| `vm` | 238.4 ms | 221.6 ms | 71.5 ms | 56.1 ms |
| `typed` | 198.8 ms | 182.6 ms | 75.8 ms | 60.6 ms |
| `typed-native` | 127.3 ms | 110.9 ms | 65.4 ms | 50.1 ms |

`--no-cache` is unchanged (216.8 / 160.7 / 89.8 ms before, 219.0 / 160.1
/ 89.1 ms after).

- **Entries read on several threads.** `SelfhostCache::get_all` reads and
  decodes the entries of the files of a project on as many threads as
  there are cores, the largest first; `put_all` encodes and writes the new
  ones the same way. Decoding the selfhost files took about 25 ms on one
  thread, now about 6 ms. The format stays the one of `value_codec` (it
  was already binary: LEB128 numbers, each field name written once per
  entry); a record is now decoded in place instead of through a list of
  its fields first.
- **A faster checksum, a new version.** An entry's checksum was FNV-1a, a
  byte at a time (about 4 ms over the 3.3 MB of the selfhost entries); it
  is now `bytes::sum`, eight bytes at a time in four lanes, and a change
  of any one word always changes it. The first line of every entry is now
  `prom-cache 2`: entries written by an earlier prom (`.prom-cache/ast/`,
  `selfhost/`, `native/` and the user's cache) are misses and are written
  again. The payload is no longer copied out of the file read. Keys,
  invalidation and the rule that anything but a whole entry for exactly
  this key and text is a miss are unchanged. A value nested deeper than
  an entry may be (4,000) is no longer written at all, so the threads
  encoding and decoding need a bounded stack (64 MB).
- **Made typed while the typed program is made.** The typed engines spent
  about 12 ms making what was read typed (`FromDyn`) at the start of the
  run, after the typed program (about 28 ms, `Runtime::prepare`) was
  ready. The layouts of the project's types are now made first and kept
  apart (`Shapes::layouts`, shared with the `Program` as an `Arc`), and
  `Runtime::adopt_ahead` makes each file's `parser.file_read` typed on two
  threads as soon as the layouts exist, while the flows are lowered on
  the other cores (more threads made lowering slower than it gained); the
  parts the crossings remember (the `tokens` and `problems` lists and the
  `tree`) are then kept among the crossings of the program's runs
  (`Crossings::keep_made`), so the run finds each made when the same
  `Value` is given (`FromDyn` of a value that crossed before, §3.10). A
  part that does not have its type is left out and the run fails on it as
  before. It is done only while the typed program is being made, never
  when blocks are counted, and on no other engine. The run's own `FromDyn`
  of the sources went from about 12 ms to about 10 µs.
- **Let go on another thread.** The million `Value`s read from the cache
  (and the reads written to it) are dropped on a thread of their own
  rather than before the command ends (about 4 ms).

What is left of a warm `typed-native` run is the typed program (about
27 ms: the Rust checker's types of the selfhost programs 9 ms, lowering
15 ms, the rest 3 ms) then the checker's run (about 17 ms); the cache's
part is hidden behind the first. So the target of 40 ms is not reached by
loading the cache faster: it needs the typed program made or kept faster
(a cache of the selfhost programs' types and TIR in the user's cache, as
their machine code is) or a faster checker. On `vm`, decoding (6 ms) is
now hidden behind making the checker's types (12 ms).

Tested: `cargo test --workspace` (with a test that a cut, changed or
old-version entry is a miss on `vm`, `typed` and `typed-native`, gives the
same report as `--no-cache` and is written again; a cut entry with a
checksum made for what is left does not decode), and `--selfhost=compare`
with `vm`, `typed` and `typed-native` on every example and `selfhost/`,
with a cold and a warm cache.
### 6.9. The typed engines by default, as built (T9)

T9 (PROM-60) makes the typed engines the default. What was decided on
the way:

- **Names.** `PROM_ENGINE=vm` is the typed virtual machine (§6.6) and
  `PROM_ENGINE=native` (and `--native`) typed native code (§6.2.1); their
  names before, `typed` and `typed-native`, still work. The dynamic IR's
  engines stay for one release as `vm-dyn` and `native-dyn` (`native-dyn`
  costs nothing to keep: its code is the one the W0280 rule needs anyway,
  plus its code generator), then go with the dynamic IR (they went after
  prom 0.17, §6.74). `tree` was unchanged (until it was removed after
  prom 0.17, §6.72). In the library they are `Engine::Vm`, `Native`,
  `VmDyn` and `NativeDyn` (and `Tree` until then; `Vm` and `Native` only
  since §6.74); `Engine::standard()` is the default.
- **The default, by measuring** (below): `native` where prom is built
  with the `native` feature (the default features, and the release
  binaries since PROM-67, below), and `vm` where it is not (a build with
  `--no-default-features`, and the playground, WebAssembly). Typed native code is the fastest on
  everything that runs many flows (the selfhost check: 2.4 times as fast
  as the dynamic VM once its code is in the user's cache, 1.6 times with
  an empty cache, a little faster cached; 28% less per keystroke in `prom
  lsp --selfhost`); on the short commands of user programs (`prom run`,
  `check`, `test` of the examples) every engine is within the noise, since
  their flows are few and are compiled on a thread while the run starts
  on the typed VM. The typed VM alone is faster than the dynamic one on
  the selfhost check without caches and within a few milliseconds
  elsewhere (a cached selfhost check 58 → 60 ms), so builds without the
  feature do not get meaningfully slower.
- **What is slower.** Making the typed program of the selfhost programs
  (types, TIR and ownership of 320 flows, the passes on threads) costs
  about 14 ms more than the dynamic VM's lazy lowering, once per process:
  `prom check --selfhost` of a small project takes about 32 ms instead of
  18, and opening a file in `prom lsp --selfhost` about 30 ms instead of
  19. Most of it is the ownership pass in rounds (about 10 ms); keeping
  TIR in the user's cache, or making it lazily, would remove it (PROM-66
  keeps it: §6.10).
- **`prom build`** compiles from TIR (§6.2.1); `PROM_BUILD_DYN=1` compiles
  the dynamic IR, for one release (refused since §6.74). An executable runs the engine it was
  built for unless `PROM_ENGINE` names another.
- **Falling back.** A flow the typed engines do not run typed (W0280, two
  inputs of one name, §6.6) runs on the dynamic virtual machine, which
  every build keeps (since §6.74, on the typed engines with every value
  `dyn`). Making the typed engines the default ran the rest of
  the test suite on them for the first time (`tests/run.rs` drives the
  runtime directly), which found four places where they differed from the
  dynamic engines on programs the checker accepts, now fixed and kept in
  `tests/fixtures/offline/gaps.prom`, which `tests/engines.rs` runs on
  every engine:
  - an `ask` without `about` in a loop whose item hides an input of the
    same name was asked about the input, not the item (lowering read the
    input's register);
  - a value that can never be of the type the checker gives its place (a
    text given to an integer field with `with`; a record without a field
    its type needs; `Types::never_widens`) failed where it was converted,
    with the message of a broken assumption, where the dynamic engines
    fail later, where the value is next checked: such a flow now runs on
    the dynamic VM, as for W0280, and so does every flow that runs it
    (`tvm::NEVER_FITS`). No flow of the repository's programs is one;
  - a record written for an input of a flow, holding a value of no known
    type (`run size with h: { items: items }`, `items` a `list of dyn`),
    was made typed field by field, failing on a bad item with the message
    of a broken assumption; it is now made as a `dyn` record and checked
    as the input it is, with today's message (input `h`: items: ...);
  - an optional field left out of a record stayed left out on the typed
    engines when the record was given to a flow, where the dynamic
    engines' check of the inputs added it as `missing`, so the record
    printed with `"note": null` on one and without it on the other. The
    dynamic engines now keep it left out too (`Schema::conform`): both
    read it as `missing`, and a record shows the fields it was given
    (core.md §4.4). That changes what `prom run` prints for such a
    record, from any engine; it is in the changelog.
- **The release binaries** (PROM-67) are built with the `native`
  feature on every platform they are made for: Linux x86_64 and arm64
  (musl, static), macOS arm64 and x86_64, Windows x86_64. Until then they
  were built without it, and the native engine had run only on macOS
  arm64 and Linux x86_64 (glibc). The `native` job of CI runs `cargo test
  --workspace`, `scripts/native-smoke.sh` (the selfhost check with every
  flow compiled, into an empty cache, then from it, then in the
  platform's user cache) and `--selfhost=compare` of the examples and
  `selfhost/` with `PROM_ENGINE=native` on macOS arm64, Linux arm64
  (glibc), both musl targets and Windows; the release workflow runs the
  smoke check on each binary it builds, and `scripts/release-macos.sh` on
  both macOS binaries (x86_64 under Rosetta 2, where the whole suite was
  also run once by hand). The code generator needed no change: it already
  took the calling convention of the target (`isa.default_call_conv()`:
  Windows fastcall on Windows, matching `extern "C"`), the code holds no
  relocation, and Cranelift's JIT memory works on each. What did change:
  - on musl, `libprom_rt.a` carries the toolchain's `libunwind.a`
    (`rt/build.rs`) and `prom build` links with `musl-gcc -static` (the
    system compiler's unwinder is for glibc); on macOS it passes `-arch`
    for the machine prom was built for (an Intel prom under Rosetta 2
    linked for arm64);
  - project roots on Windows are canonical paths without the `\\?\`
    prefix (`project::canonicalize`), so `prom check --json` shows the
    root relative to the current folder and `prom lsp` finds the files
    it is given;
  - `Runtime::prepare` writes the typed program (§6.10) before the
    machine code is made, not after.

  The binaries grow by 2.9-6.2 MB (release build, not stripped, bytes of
  `prom`; the native engine is larger on x86_64):

  | target | without `native` | with |
  |---|---|---|
  | `aarch64-apple-darwin` | 5,866,640 | 8,741,952 |
  | `x86_64-apple-darwin` | 6,210,032 | 12,043,992 |
  | `aarch64-unknown-linux-musl` | 6,304,480 | 9,342,240 |
  | `x86_64-unknown-linux-musl` | 6,681,480 | 12,869,968 |
  | `x86_64-pc-windows-msvc` | 6,635,008 | 12,200,448 |

  `prom build` is still not supported on Windows (it says so); the
  release archives do not hold `libprom_rt.a`, so it needs prom built
  from source on every platform.
- **CI** times `prom check --selfhost --no-cache selfhost` on the default
  engine in a release build, best of 11 after a run that fills the user
  cache (`scripts/bench-selfhost.py`), against a baseline per operating
  system of the runner (`bench/selfhost-baseline.json`), and fails above
  1.5 times it.

**Measured** (Apple M1 Max, release build, on top of PROM-65, a machine
shared with other work; best of 5 wall time; `vm-dyn` is the engine that
was the default until now; the 9 example projects are those CI checks,
timed one command each and summed; "cold" has an empty user cache and no
`.prom-cache/` in the project, "warm" both filled by an earlier run; `prom
run` answers through a provider script, about 25 ms of each run, so its
row is noise; `prom lsp` measured before PROM-65, which it does not use).

| | `vm-dyn` (the default until now) | `native` (default) | `vm` (typed; the release binaries until PROM-67) |
|---|---|---|---|
| `prom check --selfhost --no-cache selfhost`, user cache empty | 213.9 ms | 135.5 | 160.0 |
| the same, user cache filled | 211.5 | 89.2 | 160.6 |
| `prom check --selfhost selfhost`, cached | 58.0 | 51.7 | 60.3 |
| 9 examples, `prom run`, cold / warm | 281.4 / 271.6 | 289.3 / 274.3 | 281.2 / 275.4 |
| 9 examples, `prom check`, cold / warm | 39.7 / 34.4 | 40.1 / 35.5 | 40.8 / 37.1 |
| 9 examples, `prom test --offline`, cold / warm | 43.6 / 37.7 | 50.7 / 40.4 | 44.3 / 39.6 |
| 9 examples, `prom check --selfhost`, cold / warm | 193.6 / 161.7 | 306.2 / 285.8 | 295.3 / 287.7 |
| `prom lsp --selfhost`, `examples/support/support.prom`: open / per keystroke (median of 40) | 18.3 / 1.4 | 29.9 / 1.1 | 30.8 / 1.3 |
| the same, `selfhost/checker.prom` | 220.2 / 74.7 | 141.0 / 54.2 | 193.4 / 76.2 |

The playground (WebAssembly in Node, the typed VM against the dynamic
one, best of 10): the tests of the 9 example files 1.6-2.3 ms against
2.9 ms; the kernels of §8 (*scan* 20,000, *descend* 2,000, *names*
20,000) 11.4 → 8.5, 13.6 → 11.3 and 15.3 → 14.0 ms.

### 6.10. The typed program in the user's cache, as built (PROM-66)

PROM-66 keeps the selfhost programs' typed program in the user's cache,
as their machine code already is (§6.7), so that a process that finds it
does not make it: neither the Rust checker's types of the 320 flows nor
their TIR, ownership and verification. The code is in
`src/runtime/tir/keep.rs` (the format) and `src/runtime/tvm.rs`
(`Runtime::program_types`, `kept_program`, `keep_program`).

- **What is kept.** One entry, `.prom-cache/typed/` in the user's cache
  (`cache::user_dir`; `PROM_CACHE_DIR=` turns it off), with or without
  `--no-cache`, in the format of every entry (`prom-cache 2`, the key and
  source text in full, the checksum of `bytes::sum`, written to a file of
  its own then renamed): the type table the TIR names, without the types
  of expressions and variables (those are found by the addresses of one
  process's trees, and only lowering reads them), then for each flow, in
  the order the project declares them, its TIR as the engines run it
  (ownership explicit and verified), the signature the ownership rounds
  gave it, and whether the checker warned W0280 in it. Constants are
  written as their texts and numbers (`dyn` constants in `value_codec`'s
  form) and made again as lowering makes them (`Text::constant`); the
  shapes of the bridges are made again from the project
  (`Runtime::shared_schema`). A program that asks is not kept (a question
  names the trees of the project); the selfhost programs never ask.
- **The key** names the build of prom (its version and the hash of its
  sources, the selfhost programs among them), what `PROM_NATIVE_BUILD`
  names (the compiler, the locked crates, the target and the profile: the
  layouts depend on them), and the hash of the selfhost sources; the
  payload starts with the version of its own format. So the ids of the
  table are those the TIR of the same entry names: the table and the TIR
  are written together and read together, never one with another
  process's other, and no id needs to be stable across processes (the
  checker gives the same ids for the same trees, as the native code cache
  already relies on, but nothing here depends on it).
- **What is not kept**: the typed VM's operations (`tvm::ops`) and the
  frames' zeroing. They hold addresses of the constants of the process
  (texts, `dyn` values) and the slots of the flows they call; made again
  from the TIR read, on threads, they take about 2 ms. Neither are the
  schemas of the inputs (made again from the project, as the bridges').
- **Read in two steps.** The type table (and its layouts) is read first,
  as soon as the selfhost project is loaded (about 1 ms): values read from
  `.prom-cache/selfhost/` are made typed with its layouts
  (`Runtime::adopt_ahead`, §6.8) while the flows are read. With the
  program ready sooner, that now runs on up to 8 threads, not 2. The
  flows are read on threads (about 2 ms), then verified (about 3 ms).
- **Trusted, and checked.** Anything but a whole entry for exactly this
  key is a miss: a missing, cut, unreadable or changed file (checksum),
  another version of the format or of entries, another build. What a
  whole entry holds is still checked before it is used, so that bytes
  changed with a checksum made for them (no prom writes such an entry)
  never reach the engines: the table must be one `Types::intern` could
  have made (each type once, every id it names in it), every record and
  choice it names declared where it says in the project, each record type
  with its fields; the flows must be the project's flows, in order; each
  call must run one of them with a value for each input; and every flow's
  TIR passes the verifier again (§2.7), its count balance and the
  ownership of its calls included (`Runtime::verify_owned`, the very
  check of a program made in the process). The verifier is about 3 ms on
  threads, off the critical path (the values made typed ahead take
  longer), so it stays: a kept program is as verified as one made. What
  the verifier cannot tell (a constant or a message changed, a program of
  the same shape that does something else) is what the checksum and the
  key exclude: an entry is only ever written by the same build of prom
  for the same sources, whole.
- **A miss** makes the program as before (the checker's types, lowering,
  ownership, verification) and writes it again: by `Runtime::prepare`
  once the program is made (on its thread, while the run goes on; for
  `native`, before the machine code is made, so a run that ends first does
  not leave the writing to a thread the process does not wait for, which
  CI's slower runners showed: PROM-67), or,
  where nothing prepares it (`prom lsp --selfhost`), by the first run, on
  a thread of its own. When the table reads well but its flows do not
  (the one case where values were made typed ahead with a table not used
  after), those values are let go and the program is made of the
  checker's types, with layouts of its own (`Program::layouts`, not the
  project's).
- **User projects** are not kept, though `Shapes::keep_program_in` takes
  any project: their programs ask (questions would need the trees' types
  kept too), they are small (the typed program of the 9 examples is about
  1-3 ms each to make), and the key would have to name every source of
  the project; left for when a user project's program costs as much.

Tested: `runtime::tvm::keep_tests` (a program read back is the program
made, its TIR, modes, zeroing and native fingerprint the same, and runs
the same on values made from its inputs' types; an entry cut, emptied,
changed, of the version before, of another key or with bytes added is a
miss, the program made again and written again byte for byte; payload
bytes cut anywhere, of another format or of another project are not
read, bytes changed with a right checksum never make it panic; a flow
whose `gives`, input type, frame or count balance is changed and written
with a right checksum is refused by the verifier; values made ahead with
a table whose flows are refused are let go and the program made again);
`tests/cache.rs` (`bad_typed_program_entries_are_misses`: the same report
from `prom check --selfhost` on `vm` and `native` with the entry missing,
broken in eight ways and kept, the entry written again each time); and
`--selfhost=compare` with `vm`, `native`, `vm-dyn` and `native-dyn` on
every example and `selfhost/`, cold and warm.

**Measured** (Apple M1 Max, release build, best of 11 wall time, a
machine shared with other work (±2 ms); before is `origin/main` with
PROM-60 (T9)). "Warm" has `.prom-cache/selfhost/` and the user cache
filled; "cold" has `.prom-cache/selfhost/` removed before each run, the
user cache filled (as in §6.8); "no user cache" is `PROM_CACHE_DIR=` (the
program made each time, nothing written); "fresh" removes the kept
program before each run (made and written each time).

| | before | after |
|---|---|---|
| `prom check --selfhost selfhost`, warm, `vm-dyn` | 56.9 ms | 56.6 ms |
| the same, `vm` | 59.7 ms | 45.5 ms |
| the same, `native` | 50.4 ms | 35.6 ms |
| cold, `vm` / `native` | 182.1 / 111.9 ms | 166.2 / 93.9 ms |
| no user cache, `vm` / `native` | 60.1 / 66.1 ms | 60.9 / 66.6 ms |
| fresh, `vm` / `native` | 181.8 / 111.4 ms | 181.5 / 111.5 ms |
| `prom check --selfhost examples/support`, warm, `vm-dyn` / `vm` / `native` | 19.2 / 31.9 / 32.3 ms | 18.7 / 14.4 / 14.5 ms |
| 9 examples, `prom check --selfhost`, warm (best of 7 each, summed), `native` / `vm` | 289.4 / 284.6 ms | 129.0 / 132.5 ms |
| `prom lsp --selfhost`, opening `examples/support/support.prom` (to its diagnostics, a new server each time), `native` / `vm` / `vm-dyn` | 29.2 / 28.4 / 17.9 ms | 12.7 / 11.9 / 18.8 ms |
| the same, `selfhost/checker.prom`, `native` | 116.3 ms | 100.0 ms |

The typed program of the selfhost programs is now made in about 8 ms
instead of 27 (`PROM_TYPED_STATS=1`: the table 1 ms, the flows read 2 ms
and verified 3 ms, the operations 2 ms). So T9's regression on short
commands is gone (a small project 32 → 14 ms, opening a file in the
language server 29 → 13 ms, below the dynamic VM's 19 and 18), and the
warm selfhost check is 15 ms faster on both typed engines; cold commands
are not slower (the entry is written on the thread that made the
program, while the run goes on).

The targets of the ticket for the warm selfhost check (`native` ≤ 30 ms,
`vm` ≤ 40 ms) are not reached: 35.6 and 45.5 ms. With the program off the
critical path, what is left of a warm run is: the process (about 3 ms,
`prom --version`), loading the project and reading
`.prom-cache/selfhost/` on threads (about 8 ms to the last entry), making
the largest file's read typed (`adopt_ahead`, about 5 ms for
`parser.prom`'s tokens and tree: one value, one thread), then the
checker's run itself (about 16 ms on `native`, 27 ms on `vm`). The next
steps are there, not in the program: keeping the reads typed in
`.prom-cache/selfhost/` (or splitting a boxed record's adoption across
threads, its lists made first), and a faster checker (the first is §6.11).

### 6.11. `.prom-cache/selfhost/` kept typed, as built (PROM-69)

PROM-69 keeps what the prom parser gives for each file in a form the
typed engines load straight into typed memory, and hands it to the run
typed, so that no `Value` is made of it on the way in or out. The code is
in `src/typed/mem/image.rs` (the format), `src/selfhost.rs` (the session)
and `src/runtime/tvm.rs` (`GivenTyped`, `TakenTyped`).

**Profiled first.** A warm `prom check --selfhost selfhost` on `native`
before (times from the start of the front end, after about 3 ms of
process): the project loaded at 0.7 ms; the eight entries of
`.prom-cache/selfhost/` read by 9.6 ms (each read in 0.1-0.3 ms, decoded
into `Value`s in 1-5 ms: decoding, not reading, was the cost); made typed
ahead (`adopt_ahead`, §6.8) by 14-15 ms, mostly `parser.prom` on one
thread; the typed program ready at about 13 ms (§6.10: the selfhost
programs loaded at 2.8 ms, their kept flows read by 5.6 and verified by
9.3, the operations made by 12-13); its machine code ready at 18 ms; the
run over at 29 ms. So the run waited about 2 ms for the cache, and the
cache's threads (8, decoding then adopting) slowed the program that was
made alongside. Taking the cache off the critical path entirely could
save only those 2 ms and the contention: the program and the run are
what is left, as below.

- **Typed images.** An image is the value's own bytes and those of every
  block it holds, each block once, children before the blocks that hold
  them, with each pointer written as the offset of its block in the image
  and each long text's string as its number in a table of strings (the
  empty list, and the block the layouts keep for an option without
  fields, as words of their own). Loading copies the blocks into one
  allocation, makes each string once, and walks the value by its layouts,
  turning each offset into an address in place. Every block is immortal
  (its count 0, §4.5): never counted, never changed in place (a change
  copies it, as for constants), never freed; the allocation and the
  strings are kept for the rest of the process (one check, or one
  `prom run --selfhost`). `dyn` values, tables, extra fields and values
  nested deeper than 4,000 levels are not written (the read is then kept
  as before); the reads of the selfhost programs and of every example
  have none. The images of `selfhost/` are 9.2 MB (the `Value` entries,
  3.2 MB: records are laid out with room for every field of every kind of
  node, §6.7); the largest, `parser.prom`'s, loads in about 2.5 ms on one
  thread.
- **The check that stands for verification.** The walk that fixes the
  pointers is also a check that the bytes are a value of the type, so
  that no image, however made, reaches the engines unless it is one: each
  offset is inside the image, aligned, and below the block that holds it
  (so no block holds itself, and the walk ends); no two blocks share a
  word unless they are the same block taken as the same type (a block
  met again is not fixed twice); a list's length is its room; each word
  of a choice is one of its options, or a block of an answer outside them;
  each option of a choice with fields is one of its options; each byte of
  `yes/no` and each tag of a number is one they may be, and each flag of
  an optional record in place; a field left out is `missing`; every text
  kept in place is UTF-8 with its length and characters counted right,
  zeros after; every view of a string is a range of whole characters of
  it, its characters counted as `Text` counts them; no `extra` word is
  set. The image also starts with the version of its format and a
  fingerprint of the layouts of its type and every type it holds (by
  structure, not by id: the table kept with the program, §6.10, and the
  checker's give the same), so it is only loaded with layouts it was
  written for. Anything else is not loaded (the strings made for it are
  freed) and the file is read by the prom parser and written again. What
  the walk cannot tell, a value of the type that is not the one written,
  is what the entry's checksum and key exclude, as for every entry: an
  entry is only ever written whole, by the same build of prom, for the
  same selfhost programs and the same text.
- **Given typed.** The run is given each file as a `Value` without its
  `read`, and the images loaded as `GivenTyped` (`Runtime::give_typed`):
  once the typed engine has made `sources` typed, each image is copied
  into the `read` field of its item (`Layouts::give_fields`, which checks
  that the item's block is held once and the field left out). Where the
  run does not take them typed (the dynamic engines, a flow that runs on
  the dynamic VM, a program made again with layouts of its own after its
  kept flows were refused) they are made `Value`s and put in the items
  first, so the run sees the same items either way.
- **Taken typed.** When the run reads files (a cold check, or a file
  changed), `checked.reads` is taken out of what it gives typed
  (`Runtime::take_typed`, `Layouts::take_list_field`): each read copied
  into memory of its own, the field left the empty list, so the run no
  longer makes those reads `Value`s; they are written as images from
  there on threads, and let go on a thread of their own. A read kept as a
  `Value` (from `.prom-cache/selfhost/`, written by an earlier prom or
  another engine) is made typed and written as an image too.
- **Where.** The images are in `.prom-cache/selfhost-typed/`, an entry per
  file as `.prom-cache/selfhost/` (the key, the source text in full, the
  checksum, written to a file of its own and renamed). The typed engines
  use them for `prom check --selfhost` (and `--selfhost=compare`); the
  dynamic engines, `prom run --selfhost` and `prom test --selfhost`
  (which want the trees as `Value`s) and `prom lsp --selfhost` (which
  keeps them in memory) use `.prom-cache/selfhost/` as before. The
  version of every entry is now `prom-cache 3`: entries of `prom-cache 2`
  (every kind, the user's cache included) are misses and are written
  again.
- **The selfhost programs loaded on threads.** Loading the selfhost
  programs decodes the trees built into prom (`ParseCache::prebuilt`),
  one file after the other: about 2 ms of the typed program's critical
  path. Their files are now decoded on a thread each
  (`project::from_memory` with more than 64 KB of `.prom` files), about
  1 ms sooner; every command of `--selfhost` gains it.

**Tried and dropped.** Fewer threads for loading the images (1 to 8: within
0.5 ms of each other; 8 is kept). **Not done**, the next steps, measured:
the machine code of the selfhost programs is ready about 5 ms after their
program (§6.10), and the run spends that time on the typed VM: 320 entries
read from the user's cache (about 14 ms of threads' time) and a
fingerprint of each flow, written out with `Debug` and hashed (about 9 ms;
7.6 ms on one thread). Machine code ready with the program would save up
to 2.7 ms of a warm run (the run on `native` alone takes 11.7 ms instead
of 14.5). Verifying the kept flows (3.5 ms) and making their operations
(2.3 ms) one after the other could overlap, flow by flow.

**Measured** (Apple M1 Max, release build, best of 11 wall time, `origin/main`
and this branch alternated; a machine shared with other work, ±1 ms).
"Warm" has both caches filled; "cold" removes `.prom-cache/selfhost/` and
`.prom-cache/selfhost-typed/` before each run; "no user cache" is
`PROM_CACHE_DIR=` with the project's cache filled.

| `prom check --selfhost selfhost` | before | after |
|---|---|---|
| warm, `native` | 33.9 ms | 30.6 ms |
| warm, `vm` | 44.1 ms | 39.9 ms |
| cold, `native` / `vm` | 86.1 / 155.2 ms | 67.7 / 136.5 ms |
| `--no-cache`, user cache filled, `native` / `vm` | 65.3 / 139.9 ms | 64.6 / 139.0 ms |
| no user cache, `native` / `vm` | 65.9 / 62.9 ms | 64.0 / 60.8 ms |
| `examples/support`, warm, `native` / `vm` | 16.7 / 16.6 ms | 15.5 / 15.7 ms |
| 9 examples, warm (best of 7 each, summed), `native` / `vm` | 141.1 / 139.9 ms | 134.4 / 132.4 ms |
| peak memory, warm, `native` | 75.0 MB | 56.4 MB |

The warm check is 3.3 ms (`native`) and 4.2 ms (`vm`) faster: the cache
is off the critical path, and its threads no longer slow the program
made alongside; 1 ms of it is the selfhost programs loaded on threads,
which every `--selfhost` command gains (a small project, `--no-cache`,
no user cache). A cold check is 18-19 ms faster: the run no longer makes
its reads `Value`s, nor the session writes them as `Value`s. `vm-dyn` and
`prom check` without `--selfhost` are unchanged (55.3 and 14.6 ms). What
costs more: the images take 9.2 MB on disk for `selfhost/` (3.2 MB as
`Value`s), and the first check after updating prom reads every file
again (`prom-cache 3`).

What is left of a warm run on `native`, from the start of the front end
(the process takes about 3 ms before it): the project loaded at 0.7 ms,
the images loaded by about 7.5 ms (off the critical path), the typed
program ready at about 11 ms, its machine code at about 16 ms, the run
over at about 26 ms. The checker's run itself (about 14.5 ms, the first
5 of them on the typed VM) and the typed program (about 11 ms) are now
all of the critical path.

Tested: `typed::tests` (an image of a value of every type of the table of
those tests loads back as the value, its copies counted as any value;
another fingerprint is not loaded; a block held twice is one block of the
image, loaded once; an image cut anywhere or lengthened is not loaded, one
with any byte changed in three ways is not loaded or loads as a value of
its type, and nothing panics); `runtime::tvm::keep_tests` (values given
typed are the values given, on `vm`, `native`, `vm-dyn` and with layouts
of their own, and a value given in place of a field that is there fails
the run; what is taken typed is what the run gives, and nothing is taken
where the run is not typed); `tests/cache.rs` (entries of
`.prom-cache/selfhost-typed/` cut, changed or of `prom-cache 2` are misses,
the report the same, as for `.prom-cache/selfhost/`); `--selfhost=compare`
on every example and `selfhost/` with `native` and `vm`, cold, warm and
`--no-cache`, and with `vm-dyn`, `native-dyn` and `tree` on `selfhost/`
and two examples.

### 6.12. The kept program and its code ready sooner, as built (PROM-70)

PROM-70 makes the typed program kept in the user's cache (§6.10) and its
machine code ready sooner in a warm `prom check --selfhost`. The code is
in `src/runtime/tir/balance.rs` (the count balance), `src/runtime/tvm/ops.rs`
(the frames' zeroing), `src/runtime/tir/keep.rs` (reading the kept flows)
and `src/runtime/tvm/tnative.rs` (fingerprints, the pack).

**Profiled first.** A warm `prom check --selfhost selfhost` on `native`
before, with marks printed from the start of the process (a build made
for the measure; medians of 15 runs): the selfhost programs loaded at
1.9 ms, the kept types read by 2.7 ms, the kept flows read by 5.0 ms and
verified by 8.2 ms, their operations made by 10.6 ms (the program ready),
the machine code in place at 16.0 ms, the run over at 26.1 ms. Thread time
summed over all threads in those runs: reading the flows 11-22 ms,
verifying them 16-29 ms (21 ms of it the count balance), making the
operations 3.5-4 ms and the frames' zeroing 12-14 ms; the code's
fingerprints 9-12 ms and reading the 320 entries of code 12-17 ms. On one
thread, alone, for the 320 flows: verifying 11.8 ms, the zeroing 8.0 ms,
the fingerprints 7.5 ms, reading about 3 ms, the operations about 2 ms.
And the threads scaled badly: 8 of them verified in 2.2 ms what one did in
8 ms, most of their samples in `malloc` and `free`. So the program was
late because of the verifier and the zeroing, and their allocations, more
than because its passes ran one after the other; and the code was late
because of the fingerprints and the 320 files.

- **The count balance (§4.4) without allocating.** Its state was a `Vec`
  of each part's state, a view holding the `Vec` of what it is a view of:
  each block cloned them all, each part dropped or moved scanned every
  part for views of it, each instruction that may fail scanned every part
  for what it holds, and each instruction made a hash map and vectors.
  The lists views are of are now kept once per flow and named by a number
  (a state is 8 bytes, copied as such); the parts held and the views are
  also sets of bits, which those scans go through instead; the work list is
  a heap; an instruction's few states are small arrays. The verifier also
  wrote a message for every constant and conversion that passed (`format!`
  of a constant and its type); now only for those that fail. One thread:
  11.8 → 7.0 ms; 8 threads: 2.2 → 2.0 ms alone, far better in the process,
  where the threads no longer wait on the allocator for each other.
- **The frames' zeroing (§6.6) with sets of bits.** What is surely
  written where each block starts was a `Vec<bool>` per block, worked out
  in rounds over every block, with the registers each instruction reads
  and writes collected in new `Vec`s: now 64 registers to a word, a work
  list, nothing allocated per instruction. One thread: 8.0 → 1.1 ms.
- **Read and verified in one pass.** Each kept flow is verified as soon
  as it is read, on the thread that read it (`Runtime::verify_one`, what
  `Runtime::verify_owned` checks of each flow); the calls are still
  checked against the flows they run once all are read. The threads take
  the largest flows first (`par_each_costed`), here, in `verify_owned`,
  and for the operations, so that a long flow is not left to the end.
- **Fingerprints fed by `Hash`.** A flow's fingerprint was two SipHash-1-3
  of the `Debug` text of what the code generator reads; it is now two
  SipHash-1-3 of the bytes `Hash` feeds for the same parts (each number at
  its width, each slice after its length, each variant after its number;
  constants as their kind then their bits or bytes), written to one buffer
  and hashed once. One thread: 7.5 → 1.0 ms.
- **The code of the whole program in one entry, its pack.** Once the code
  of every flow compiled is in place, it is also written to one entry of
  `.prom-cache/native/`: its key is the key of each flow's entries (the
  build of prom, `PROM_NATIVE_BUILD`, the target and Cranelift's
  settings, the kernel, the size of the context, the fingerprint of the
  layouts), its text a fixed one (so one pack per cache root and key,
  written over when another program is compiled there), its payload the
  fingerprint of the program (of each flow, whether it is compiled, its
  fingerprint and its level), then each flow compiled, in order: its
  number, fingerprint, level and code. A warm process reads that file
  (2.3 MB for the selfhost programs) instead of 320. When the pack is
  missing, broken or not the program's, each flow's own entry is looked
  for as before, the flows missing compiled, and the pack written again.
- **Read ahead.** On `native`, when the typed program is read from the
  user's cache, its types' layouts are known about 5 ms before its flows
  are verified: `Runtime::prepare` then reads the pack and loads its code
  on a thread of its own (`Runtime::read_code_ahead`), and the code is put
  in place as soon as the program is made, if the pack is the program's;
  else its memory is freed and the code found as above. About 0.4 ms of a
  warm check (measured with and without, alternated).

**Why the code is never another program's.** A flow's code is put in
place from a pack only when (1) the entry is whole and for exactly the key
the flow's own entry would have, compared in full (`read_entry`): the same
build of prom, `PROM_NATIVE_BUILD`, target, Cranelift settings, kernel,
context and layouts (the pack read ahead is used only when the program was
made with the very layouts its key was made from, `Arc::ptr_eq`); (2) its
program fingerprint is the program's; and (3) its list of flows compiled
is the program's, flow for flow: the same number, the same fingerprint,
the same level (`pack_is_for`). The fingerprint is of exactly the parts
the `Debug` one was of (the slots, inputs, `gives`, frame and
`max_repeat`; each block's instructions, end and unwinds; the constants,
lists, records, switches and unwinds; the zeroing; each call's arguments
and where the flow it runs keeps its inputs), and the bytes fed are a
prefix-free encoding of them, so two flows feed the same bytes only when
those parts are the same: what the old fingerprint told apart, the new
one does (up to a collision of 128 bits, as before). So a flow gets code
from a pack only where its own entry would have given it, and then only
in the same place of the same program.
`fingerprints_tell_flows_apart_as_their_text_did` checks that two flows of
the selfhost programs and of the tests have the same fingerprint exactly
when they had the same `Debug` one, flows changed in one part each
(a slot, the frame, the zeroing, a constant) included.

**Still verified.** Every kept flow passes the same verifier as before
(§6.10) before the program is used, now flow by flow as each is read; the
program is made again if any fails. The count balance was rewritten for
speed, not changed in what it accepts: while it was rewritten, the checker
before was kept beside it and gave the same verdict and the same message
on every flow of the selfhost programs and of the ownership fixture, each
with one count changed (each drop and copy taken out, each made twice,
each move made a copy: 7,526 programs, all but one refused by both);
`the_count_balance_refuses_one_count_changed` keeps the refusals, and the
tests of the verifier on hand-made TIR are unchanged.

**Tried and dropped.** Fewer threads for loading the images of
`.prom-cache/selfhost-typed/` (2 or 4 instead of 8) to leave the cores to
the program: within the noise (0.1-0.5 ms either way), and 1 thread is
4 ms slower; 8 stays. Reading the pack ahead was kept, but it gains less
than the code ready 1.9 ms sooner suggests: the run's first milliseconds
are not much slower on the typed VM.

**Version.** Entries are now `prom-cache 4`: each flow's code is found by
the new fingerprint, and the pack is new; every entry an earlier prom
wrote is a miss, made again once. The pack takes as much room as the
entries of the flows it holds (2.3 MB more in the user's cache for the
selfhost programs, the same again in a project's `.prom-cache/native/`
for its own program).

**Measured** (Apple M1 Max, release build, wall time, `origin/main` and
this branch alternated, best of 31 for the warm checks, 21 for
`examples/support`, 15 for the others and 7 for a fresh user cache; a
machine shared with other work, ±1-2 ms; the medians move as the bests
do). "Cold" removes `.prom-cache/selfhost/` and
`.prom-cache/selfhost-typed/` before each run; "no user cache" is
`PROM_CACHE_DIR=`; "fresh user cache" an empty one each run (the program
made, compiled and written).

| `prom check --selfhost` | before | after |
|---|---|---|
| `selfhost`, warm, `native` | 30.7 ms | 26.5 ms |
| the same, `vm` | 40.3 ms | 37.0 ms |
| cold, `native` / `vm` | 69.8 / 139.3 ms | 64.1 / 135.1 ms |
| `--no-cache`, user cache filled, `native` / `vm` | 64.9 / 135.5 ms | 58.6 / 132.9 ms |
| no user cache, `native` / `vm` | 67.0 / 60.3 ms | 65.0 / 59.2 ms |
| fresh user cache, `native` | 65.5 ms | 67.6 ms |
| `examples/support`, warm, `native` / `vm` | 15.3 / 14.9 ms | 12.7 / 12.4 ms |

The warm check is 4.2 ms faster on `native` (14%) and 3.3 ms on `vm`;
every check that reads the kept program gains as much (a small project
2.6 ms, 17%), and a check that makes it gains from the faster verifier
and zeroing too. A fresh user cache is the same within the noise (the
pack is written after the code is in place). The targets of §6.10
(`native` ≤ 30 ms, `vm` ≤ 40 ms) are now met. What is left of a warm run
on `native` (medians of 15, from the start of the process): the kept
types read at 2.6 ms, the flows read and verified by 7.3 ms, the program
ready at 8.9 ms, its code in place at 9.7 ms, the run over at 21.7 ms,
the process at 22.4 ms. The checker's own run (about 12.8 ms) is now more
than half of it; the next steps are there, and in reading the kept flows
(about 3 ms of threads' time, most of it allocating).

Tested: `runtime::tvm::keep_tests` (the fingerprints, as above; a pack is
read back as written and is the code of a program only for its
fingerprint and each flow's, cut anywhere, lengthened or of another
version it is not read, any byte changed never makes it panic; the
zeroing is the one before for every flow); `runtime::tir::own_tests`
(the count balance, as above); `tests/cache.rs`
(`bad_native_code_packs_are_misses`: the pack written, then read whole; a
missing, cut, changed, unreadable, old or another build's pack is a miss,
the report the same and the pack written again byte for byte);
`tests/engines.rs` (the native code cache with its pack); the whole
suite; `--selfhost=compare` with `native` and `vm` on every example and
`selfhost/`, cold, warm, with and without `--no-cache`, and with the user
cache empty, filled and off; `scripts/native-smoke.sh`.

### 6.13. The checker's run shorter, as built (PROM-71)

PROM-71 shortens the run of the checker written in prom, which after
PROM-70 (§6.12) was the largest part of a warm `prom check --selfhost`:
about 12.8 ms of the 22 ms of work. The code is in `src/runtime/tir/own.rs`
(inputs taken), `src/runtime/tir/lift.rs` (lifts from records kept in
place), `src/typed/mem.rs` (tables), `src/value/text.rs` (`split_byte`),
`src/runtime/tvm/kernel.rs`, `src/runtime/tvm/tnative.rs` and
`src/runtime/tvm/tnative/codegen.rs` (the kernel and the code generator),
and `selfhost/statements.prom` (the checker).

**Profiled first.** A sampling profiler (macOS `sample`) on a process that
ran the warm check a thousand times, the machine code of each flow named
by a map of its addresses written by a build made for the measure; and,
in the same build, counters of the instructions sent through the typed
VM's slow path (`k_slow`) and of the values copied because they were held
twice (by flow and by kind). Of the checker's run on `native`:

- The flows that walk statements (`check_flow` and below) were 72% of it,
  the declarations and the symbols (`collect`, `check_declarations`,
  `resolve_declared`) about 15%; the generated code itself about 30% of
  the samples, spread over the flows.
- 37% of the run went through `k_slow`, a third of that in `set t[k]`
  (about 9,700 a run), then `split` (12,000), `x is one of list` (11,700),
  `lines` (8, one per file, but 0.4 ms), `text_of`, `first`,
  `integer_of` (through `Value`s), lists written out, `-x`, `table of T`.
  `t_inst`'s own entry, for each of them, was 5%.
- A walk (the checker's state, a record of 13 fields) was copied about
  6,800 times a run, a table copied 1,900 times (6 items each, the names
  made so far and the lines that made them), a list copied 3,000 times:
  `if`, `when` and the loops kept the whole walk before them (`entry`,
  `after_then`, ...) only to restore what it knew of missing values and
  options, so the walk and everything in it were held twice and copied on
  the next change; `check_block` borrowed its walk and copied it for its
  first line; `with_made` and the start of a group read
  `w.where.made` and `w.where.log` through a record kept in place, which
  the lifts of T10 (§4.8) did not take out, so the table and the list were
  copied on every change.
- Table lookups (about 38,000 a run, 13,000 of them in `lookup`) and
  `set t[k]` hashed their keys with SipHash-1-3: 8% of the run.
- Freeing (`k_free`, `drop_ptrs`) 8%, joining texts (`k_concat`) 7%,
  `malloc` and `free` about 8%.

What was built, each step measured on the warm check before the next
(best of 21 to 41, alternated with `origin/main`; a machine shared with
other work, ±0.5 ms):

| Step | warm, `native` |
|---|---|
| before (`origin/main`) | 26.2 ms |
| inputs copied whole taken; what a walk knows kept apart; `where` taken out and put back; lifts from records kept in place | 24.1 |
| `set t[k]` and kernel functions straight to their functions; `split` by one character; `integer_of` and `is one of` typed; `-x` in native code | 23.6 |
| the lines that made a name kept as records | 23.6 (within the noise) |
| tables of at most 8 keys looked through, not hashed | 23.3 |
| `split` and `lines` in one pass; lists written out in native code | 23.3 |

- **Inputs copied whole are taken** (`own.rs`). An input whose whole value
  is copied into a register the flow owns (`set now to w`, then `now`
  changed or given away) is now owned by the flow, not borrowed: where
  the input is not read again the copy is a move, and a caller done with
  its value hands it over (a caller that still needs it adds a count, as
  the callee did before). `check_block` and `check_run` take their walk
  now; the walks `check_block` copied went from 906 a run to 67.
- **Lifts from records kept in place** (`lift.rs`, §4.8). A field of a
  record kept in place that the flow owns is lifted as one of a boxed
  record held once: read, left zero bytes, and put back by the `with` of
  that field, under the same conditions (nothing reads the record but its
  other fields until then); the register alone holds such a record, so
  no count is tested. The verifier no longer refuses a lift from a record
  that is not boxed; the typed VM, the code generator and the reference
  interpreter handle both. `with_made`'s
  `set where to w.where; set made to where.made; ...` is now a lift of
  `where`, then of `made` and `log` out of it.
- **The checker keeps less** (`selfhost/statements.prom`, the output the
  same byte for byte). What an `if`, a `when` or a loop keeps to restore
  after it is a record of what the walk knew (`known`: the paths not
  missing and the options known), not the walk; `restore`, `meet` and
  `out_of_loop` take it. `with_made`, `into_group` and the start of an
  `if` take the walk's `where` out and put it back; `out_of_loop` changes
  the walk in place. The lines that made a name are records
  (`made_at`: the line and the place), not texts `<line>;<place>` split
  again each time they are read. Copies a run: walks 6,800 → none,
  tables 1,900 → 9, lists 2,600 → 57 (the parser's 390 aside).
- **Fewer trips through `t_inst`.** The slow path sends kernel functions
  and `set t[k]` straight to their functions (`t_kernel`,
  `t_table_set`); `set t[k]` makes a key a text of its own once, not
  twice. `-x` on integers, and a list written out (`[a, b]`), are made by
  the generated code.
- **Kernel functions.** `integer_of` of a typed text is worked out without
  a `Value`; `is one of` on a list of texts compares texts directly;
  `split` by one ASCII character and `lines` cut the text in one pass
  (`Text::split_byte`: the separator found with `memchr` for a long rest,
  the characters of each piece counted only when it is not ASCII, the
  count of the string taken once for all its views); the dynamic
  engine's `split` and `lines` use it too.
- **Small tables are not hashed** (`TableIndex`). A table of at most 8
  keys keeps them in a list, looked through comparing lengths first; the
  ninth key moves them to a hash map, keyed by SipHash as before (so no
  list is long enough for keys made to collide to cost anything, and a
  table read from a request keeps its defence, `value.rs`). Nothing
  depends on the order of the keys: every way through a table's entries
  sorts them, or builds a `Value` table. Most of the checker's tables
  (the names of a flow, the inputs of a flow, the names of a group) are
  that small.

**The checker's run** (`check_sources`, from the call to its result, in
the process; best of 31): on `native` 12.3 → 9.6 ms (22% shorter), on `vm`
24.0 → 21.6 ms (10%).

**What the profile showed that was not changed.**

- SipHash is still most of a lookup in a large table (the symbols of the
  project: types, flows and fields by module): about 4% of the run. A
  faster hasher was left out for the reason `value.rs` gives (tables read
  from requests); a hash kept with each key would make every text larger.
- Freeing and `malloc` are still about 15%: the end of a run drops the
  walked trees and every walk's lists item by item (§4.8).
- `lines` of the 8 files is still about 0.3 ms: `book.lines` is read only
  to place a problem, but the checker has no way to make it only then.
- `check_run` builds the default of `found otherwise { ... table of
  integer ... })` on every run of a flow, and splits its target each
  time; `lookup` looks through every loop's names then the flow's. Each is
  under 2% of the run.
- Making `set t[k]`, `split` and the other kernel functions direct calls
  from the generated code (rather than the slow path sending them on)
  would save their dispatch, now about 2% of the run.
- 16 keys instead of 8 for a table kept as a list measured the same
  within the noise (23.1 and 23.3 ms); 8 stays.

**Tested.** `tests/engines.rs` on every engine, now with
`tests/fixtures/offline/in_place.prom`'s walks with a record kept in place
taken out and put back (some kept meanwhile) and tables of a few keys and
of many, changed, copied and kept, with `integer_of`; `tvm::tests` (the
same, and `split` and `lines` of texts long, short, ASCII and not, with
`\r\n`) on the typed VM against the dynamic one and under Miri (Stacked
and Tree Borrows), as are `typed::tests::tables_of_a_few_keys_and_of_many`
(across the change from a list to a hash map) and
`value::tests::texts_split_by_a_byte_are_their_pieces` (the same texts,
characters and parts as `pieces` of `split` and `lines`); the ownership
dump (`own.dump`: an input copied whole now taken); the whole suite;
`--selfhost=compare`, `check` and `test --offline`, with `native` and `vm`
on every example and `selfhost/`, cold, warm, with and without
`--no-cache`; `scripts/native-smoke.sh`; `scripts/bench-selfhost.py`.
The bit-flipping test of kept programs found the verifier panicking on a
`together` branch out of range (an index into the blocks): it is refused
now.

**Version.** No format changed: kept programs, packs and images are
written as before (each is keyed by the build of prom, so none written by
an earlier one is read). The cache stays `prom-cache 4`.

**Measured** (Apple M1 Max, release build, wall time, `origin/main` and
this branch alternated; best of 41 for the warm checks, 31 for
`examples/support`, 15 for the others and 7 for a fresh user cache; the
machine was shared with other work throughout, its load average between 18 and 46, so
the medians move several ms and only the bests are compared):

| `prom check --selfhost` | before | after |
|---|---|---|
| `selfhost`, warm, `native` | 26.7 ms | 24.1 ms |
| the same, `vm` | 38.0 ms | 35.3 ms |
| cold, `native` / `vm` | 66.0 / 141.2 ms | 62.4 / 136.1 ms |
| `--no-cache`, user cache filled, `native` / `vm` | 60.4 / 136.5 ms | 57.4 / 133.7 ms |
| no user cache, `native` / `vm` | 131.0 / 158.4 ms | 127.7 / 152.9 ms |
| fresh user cache, `native` | 152.8 ms | 145.7 ms |
| `examples/support`, warm, `native` / `vm` | 13.2 / 13.1 ms | 12.9 / 12.6 ms |
| `prom check selfhost` (the Rust front end) | 15.4 ms | 15.2 ms |

A second series of 41 warm checks gave 27.2 → 24.2 ms on `native` and
38.3 → 35.7 ms on `vm`.

The checker's run is 2.7 ms (22%) shorter on `native` and 2.4 ms on `vm`,
and every check that runs it gains about as much: the warm check 2.6 ms
(10%), cold and `--no-cache` 3-5 ms. A small project gains little (0.3-0.5
ms, within the noise): its checker's run is short. No check measured got
slower. Against the Rust front end (15.2 ms as a command), the warm prom
check is now 1.6 times as slow, its checker's run about 9.6 ms of it; the
rest is the process, reading the kept program and its code, and loading
the images of `.prom-cache/selfhost-typed/` (§6.12).

### 6.14. The whole command shorter, as built (PROM-72)

PROM-72 looks at the whole of a warm `prom check --selfhost`, not only the
checker's run: after PROM-71 (§6.13) the run was about 9.6 ms of 24 ms, and
the rest was spent before it. The code is in `src/runtime/tir/balance.rs`
and `src/runtime/tir/own.rs` (the count balance), `src/runtime/tir/keep.rs`
and `src/runtime/tvm.rs` (the kept program, the operations made when
needed), `src/project.rs`, `src/cache/` and `build.rs` (the selfhost
programs' trees), `src/typed/mem/image.rs` and `src/value/text.rs` (the
images), `src/selfhost.rs` and `src/cli/mod.rs`.

**Profiled first.** Marks printed from the start of the process (a build
made for the measure; the best of several runs, on a machine shared with
other work): the selfhost programs' trees decoded by 1.9 ms, the kept
types read by 2.9 ms, the kept flows read and verified by 8.1 ms, the
program ready by 9.9 ms, the run over at 19.3 ms, the output printed by
20.0 ms; the process ended about 1 ms after `main` returned, and started
about 1.3 ms before it (`prom --version` takes 3.2 ms where `/bin/echo`
takes 1.9). So the run started at 10 ms, and what came before it was on
one thread after another: the trees, then the types, then the flows, then
their operations. And a sampling profiler (`samply`) on 200 warm checks,
the machine code of the native engine built with line tables, gave the
time of every thread, about 52 ms for a check of 24 ms:

- reading and verifying the kept flows 33% (the count balance alone 20%:
  for each flow a `Vec` per register for its parts, a vector per
  instruction for what it writes, every block's state cloned into a new
  vector and compared part by part); 2.4% of it waiting on one lock, the
  shapes of the record types (`Shapes`), taken by every thread that read a
  flow with a value made typed from a `Value`;
- the checker's run 19%;
- loading the images of `.prom-cache/selfhost-typed/` 15%, a quarter of it
  checking each text kept in place byte by byte;
- decoding the selfhost programs' trees 6.6% (a thread per file, the
  parser's file a quarter of them);
- `malloc` and `free` 28% of everything, spread over all of these;
- hashing the selfhost sources (FNV, a byte at a time, 400 KB) 1.5%,
  on the critical path: the key of the kept program needs it.

What was built:

- **The trees decoded in parts.** `build.rs` writes each selfhost file's
  tree in parts of about 16 KB of whole declarations
  (`ast_codec::encode_parts`); `project::parse_all` decodes all the parts
  of all the files on up to 8 threads, the longest first, and joins each
  file's (`ParseCache::prebuilt_parts`, `ParseCache::joined`), while the
  files are added to the source map on the thread that waits. A file
  without parts, or a part not whole (never, for trees built into prom), is
  read by the parser as before.
- **The kept program read while the trees are made.** Its type table and
  layouts need no tree: `KeptAhead::start` reads them on a thread of its
  own from the start (`decode_types_alone`), and the project checks them
  against its declarations once it is made (`types_declared`), as
  `decode_types` did; read again if they were not read for this very key.
- **The sources' hash worked out by `build.rs`**
  (`PROM_SELFHOST_SOURCES_HASH`), the same as `cache::hash128` of the
  sources gives (`the_sources_hash_is_the_sources`).
- **The count balance without allocating per register and block.** A
  register's parts are a slice of one vector (`Slots::parts`); what an
  instruction writes is checked as it is found (`Regions::new`,
  `lower_dst`); a part's state is one word (`St::code`), so a block's state
  is reused from one block to the next (`clone_from`) and two states are
  compared as words, at once when they are the same. One thread, the 319
  flows of the selfhost programs: 6.1 → 4.3 ms. Nothing it accepts or
  refuses changed (`the_count_balance_refuses_one_count_changed`, the
  verifier's tests on hand-made TIR).
- **The shapes of the record types behind a read-write lock**, read by
  every thread at once.
- **Kept flows read with room made once** for their registers, blocks and
  instructions (no more than 4,096 at a time before the bytes are found
  there, so that bytes made up cannot make the reader take much more
  memory than they hold): one thread, 2.2 → 1.8 ms.
- **The operations made when needed.** A flow's operations for the typed
  VM (`Flow::code`) and the bytes of its frames to zero (`Flow::zero`) are
  made the first time they are needed, not for every flow before the
  program is ready. On `native` most flows never need their operations: the
  machine code is in place a fraction of a millisecond after the run
  starts. On `vm`, `Runtime::prepare` makes them on threads, the largest
  first, while the run starts (`Runtime::ops_ahead`); a run that comes to
  one being made waits for it. The code of a flow's frame zeroing is the
  same, and its fingerprint (§6.12) is fed the same bytes, so packs written
  before are read as before.
- **Images checked faster.** A text kept in place is checked to be zero
  after its bytes as one 128-bit number and, when it is ASCII, counted
  without decoding it; the words a block takes are checked to be free all
  at once; the index of a long string's characters (for one that is not
  all ASCII) is made in one pass over its bytes, its room made once
  (`char_starts`).
- **The lines of a file counted before they are indexed** (`SourceFile`),
  and **the summary of `prom check` written at once** (it was a write for
  each of its hundreds of lines).

**Tried and dropped.**

- A SipHash-1-3 of a key's bytes in one call, keyed as std's: 6.8 ns for
  a key of 10 bytes, std's 7.1 ns; nothing to gain while keeping the
  defence of §6.13.
- `check_run` without its default record (`found otherwise { ... }`):
  the run the same within 0.05 ms (measured in one process, 60 runs); the
  checker is left as it was.
- A faster allocator (mimalloc, a C library) for the `prom` command: the
  warm check about 1.4 ms faster and the checker's run about 1 ms. Not
  taken: a new dependency built from C on every platform is a decision of
  its own.
- Not verifying the kept flows on `native` (the machine code read from
  the same cache is trusted as it is): the program ready 1.3 ms sooner and
  the check about 1 ms faster. Not done: every kept flow stays verified
  (§6.10).

**What the profile showed that was not changed.**

- The process: about 1.3 ms before `main` (loading a binary of 9 MB) and
  about 1 ms after it returns (the system taking the process down: calling
  `_exit` at once saves nothing).
- Freeing in the run: about 9% of a warm run, a fifth of the last tenth of
  it (the trees and tables of the check let go at its end); about 18% of
  a run with `--no-cache` (4.6% in its last tenth). The drops are the
  checker's own (TIR `Drop`s at last use), so a process that is about to
  end cannot skip them without the checker giving those values back.
- With `--no-cache`, the run is about 43 ms, about 34 ms of it the prom
  lexer and parser; the native code is 44% of it, freeing 18%, `malloc`
  10%, `part` of a text 5%.
- Reading and verifying the kept flows still take about 3 ms of the
  critical path for 6.6 ms of one thread's work: eight threads scale
  poorly on a loaded machine.
- Loading the images copies each one from the bytes read into its blocks;
  reading the file into memory aligned for the blocks would save the copy.

**Tested.** `selfhost::tests` (the trees in parts, decoded on threads and
one after the other, are the parser's; the hash worked out by `build.rs`
is the sources'); `value::text::tests::char_starts_are_char_indices`;
`typed::tests` (images, among them bad ones: cut, lengthened, a bit
changed anywhere) under Miri, Stacked and Tree Borrows; the count balance's
tests and the tests of kept programs (`runtime::tir::own_tests`,
`runtime::tvm::keep_tests`: kept flows the same as made ones, flow for
flow, their zeroing and fingerprints as before); the whole suite;
`--selfhost=compare`, `check` and `test --offline`, with `native` and `vm`
on every example and `selfhost/`, cold and warm, with and without
`--no-cache` (160 runs, all the same); `scripts/native-smoke.sh`;
`scripts/bench-selfhost.py`.

**Version.** No format changed: kept programs, packs, images and the
parse cache are written as before, and the code of a flow has the
fingerprint it had. The trees built into prom are in parts, but they are
part of the binary, not of a cache. The cache stays `prom-cache 4`.

**Measured** (Apple M1 Max, release build, wall time, `origin/main` and
this branch alternated; best of 41 for the warm checks, 31 for
`examples/support`, 21 for the Rust front end, 15 for the others and 7
for a fresh user cache; the machine was shared with other work, its load
average between 8 and 20, so only the bests are compared). "Cold"
removes `.prom-cache/selfhost/` and `.prom-cache/selfhost-typed/` before
each run; "no user cache" is `PROM_CACHE_DIR=`; "fresh user cache" an
empty one each run.

| `prom check --selfhost` | before | after |
|---|---|---|
| `selfhost`, warm, `native` | 24.6 ms | 21.2 ms |
| the same, `vm` | 35.6 ms | 33.0 ms |
| cold, `native` / `vm` | 60.0 / 133.8 ms | 56.0 / 129.9 ms |
| `--no-cache`, user cache filled, `native` / `vm` | 55.7 / 129.0 ms | 51.2 / 124.9 ms |
| no user cache, `native` / `vm` | 62.3 / 55.3 ms | 60.1 / 52.6 ms |
| fresh user cache, `native` | 60.2 ms | 58.5 ms |
| `examples/support`, warm, `native` / `vm` | 12.9 / 12.1 ms | 10.1 / 9.6 ms |
| `prom check selfhost` (the Rust front end) | 15.1 ms | 14.4 ms |

A second series of 41 warm checks gave 23.4 → 20.2 ms on `native` and
35.0 → 31.8 ms on `vm`. The time of all threads of a warm check (`user` and
`sys`, median of 21) went from 72 to 57 ms, and its peak memory from 53 to
48 MB (on `native` the operations of most flows are never made).

The warm check is 3.3 ms (14%) faster on `native` and 2.6 ms on `vm`; a
small project gains as much (2.8 ms, 22%): what was built is before the
run, the same for every project. Cold and `--no-cache` gain 4 ms; a check
that makes the program (no user cache, a fresh one) 2 ms, within the
noise. No check measured got slower. The checker's run itself is about as
before (about 9 ms on `native`). Against the Rust front end (14.4 ms as a
command), the warm prom check is now 1.47 times as slow: the run starts
about 5 ms after `main` (the kept flows read and verified, or the images
loaded, whichever is last), and the process takes about 2.3 ms to start
and end.

### 6.15. The prom lexer and parser faster, as built (PROM-73)

PROM-73 shortens the part of a check that a user meets after editing a
file: the project's cache misses (`prom check --selfhost --no-cache`), the
prom lexer and parser read every file again, and after PROM-72 (§6.14)
they were about 34 ms of the run's 43 (51 ms the command, 125 on `vm`).
The code is in `selfhost/lexer.prom` and `selfhost/parser.prom` (the
programs), `src/runtime/tvm/tnative/codegen.rs` (the code generator),
`src/value/text.rs` (texts), `src/typed/mem.rs` (blocks freed),
`src/runtime/tvm/tnative.rs` (`PROM_PERF_MAP`) and
`tests/selfhost_bench.rs` (`loop_check`).

**Profiled first.** A sampling profiler (`samply`, 4,000 samples a second)
on a process that ran the check of `prom check --selfhost --no-cache
selfhost` 150 times (`loop_check`: `Session::once().check`, the user's
cache of machine code filled), the machine code of each flow named by the
map `PROM_PERF_MAP=1` writes (below), its hottest flows disassembled from
their code. The run was 41.1 ms in the process (best of 100), and of it:

- The lexer (`lexed_of` and below) 34%, the parser (the rest of
  `read_of`) 40%: about 14 and 16 ms. Of those 74%, the generated code
  was 48%, freeing 15% (`drop_ptrs`, `free_block`), `malloc`, `free` and
  the cache of blocks 12.5%, `part` of a text 10%, copies (`memmove`) 4%,
  `add` to a list past its room 2.5% (`realloc` copying lists of tokens),
  `split` and `lines` 2.5%.
- Every token was copied into five lists: the line's (`read_line`), the
  statement's and the file's (`lexed_of`), the chunk's (`chunks_of`) and
  the cursor's (`cursor_of`: `tokens + [ending]` copies the chunk, which
  the list of chunks holds too), each copy counting its texts, and each
  list dropped in turn; `cursor_of` and `chunks_of` alone were 9% of the
  run, and made the codes of a chunk's tokens again for each chunk read
  again after an error.
- `characters col to col of line`, the lexer's way through a line, went to the
  kernel for each character (`k_part_text` 5%); a line not all ASCII
  made the index of the characters of the whole file it is a view of
  (1.2%), to read one character.
- Each name and number was read from `characters col to size of line`, a view of
  the rest of the line, counted up and down; `normalize` of each name went
  through the slow path; a text literal was joined a character at a time
  (`out + c`), a new string once longer than 14 bytes.
- A switch on texts compared every case in turn: `is_keyword` has 30
  cases and `code_of` 23, for every name of the file. A text compared
  with a constant (`k is "newline"`) read back the constant the code had
  just written into the frame.
- Every block made or freed looked for the thread's cache of blocks
  (`tlv_get_addr` alone 1.5 to 2%).

What was built, each step measured with `--no-cache` against the step
before (best of 21, alternated; a machine shared with other work, so only
the steps of one series are compared):

| Step | before | after |
|---|---|---|
| the parser reads a chunk in place in the file's tokens | 52.1 ms | 49.2 ms |
| the lexer adds tokens to the file's list in place | 49.4 | 46.1 |
| one character of an ASCII text read by the generated code; a long line not all ASCII a string of its own | 45.6 | 42.5 |
| a switch on texts by the first word | 44.1 | 43.5 |
| `normalize` of a short ASCII text inline; `split` eight bytes at a time; the cache of blocks found once per structure freed; parts of short texts | 42.8 | 42.1 |
| names and numbers read in the line | 42.3 | 42.0 |
| a text literal taken whole up to its first quote or escape | 41.9 | 40.5 |
| a text compared with a constant by the constant's words | 40.8 | 40.0 |

- **Chunks in place** (`parser.prom`). A cursor is the file's tokens and
  their codes, made once (`code_of` of each token), with where the part
  being read starts (`first`) and its size; a chunk is where its tokens
  are, `first` and `size`, not a list of them. The tokens of a chunk are
  consecutive in the file (every token but the end of file is in one
  chunk, in order), so the chunks read together after an error are too:
  their cursor starts at the first and covers all. Token `size` of a part
  is the file's end of file, whatever follows the part (`peek`,
  `text_at`, `place_of` and `end_of` say so), as the copy with `[ending]`
  did.
- **Tokens added in place** (`lexer.prom`). `read_line` is given the
  file's tokens and adds the line's to them; the list is taken (§6.13),
  not copied, and handed back in `line_read`, whose field is lifted. The
  statement being read is where it starts in that list; `is_prompt_header`
  reads it there.
- **One character in the generated code.** `characters i to i of t` of a text kept
  in place, all ASCII, takes its byte at `i + 1`; of a view all ASCII, the
  byte of the string it shares, whose first byte's address a shared string
  now keeps right after its count (`TextData::bytes`, at
  `TEXT_BYTES_AT`, set again when the string grows in place); the
  character is a text kept in place, as `chars_range` makes it. Anything
  else (not ASCII, out of range, a longer part) goes to the kernel.
- **Long lines not ASCII on their own** (`Text::split_byte`). A piece
  longer than 14 bytes that is not all ASCII is a string of its own, so a
  place in it is found with the index of its own characters, not of the
  whole text's. Most lines of a file are ASCII and stay views.
- **A switch on texts by its first word.** With more than four cases kept
  in place, the generated code finds the first word (the lengths and the
  first six bytes) with a search Cranelift builds (a tree of
  comparisons), then compares the second word of the few cases that share
  it.
- **`normalize` of a short ASCII text** is a copy in the generated code
  (an ASCII text is its own normal form, as the kernel already said).
- **`split` and `lines`** look for the separator eight bytes at a time
  (the lowest byte equal found exactly), not with `memchr`, which a line
  of a few dozen bytes is too short for.
- **The cache of blocks found once** per structure freed (`reuse::here`,
  passed down `drop_ptrs` and `free_block_in`), not once per block; the
  items of a list without pointers are not walked.
- **A part of a short ASCII text** is cut from its bytes (`chars_range`),
  not by the general way.
- **Names and numbers read in the line** (`name_at`, `number_at` take the
  line and the column), not from a view of the rest of the line.
- **A text literal taken whole** (`read_text`): up to the first `"` or
  `\` it is as written, so that part is one `part` of the line, and only
  what follows an escape is joined a character at a time.
- **A constant compared by its words.** A register only ever written by
  one constant text kept in place, and never read before it, is compared
  by the generated code with the constant's two words as immediates.

The tokens, trees and errors are the same, byte for byte: the prom lexer
and parser against the Rust ones on every `.prom` file of the repository
and on 3,000 broken inputs each (`tests/selfhost.rs`,
`tests/selfhost_parser.rs`, `tests/selfhost_tree.rs`).

**The run of the lexer and parser** (in the process, best of 100 runs of
the check, three series alternated with `origin/main`, split by the
profile): the run 41.1 → 29.2 ms, of it the lexer about 14.0 → 5.8 ms and
the parser about 16.3 → 12.7 ms. On `vm` the run is 117.9 → 109.5 ms
(best of 30, two series).

**Tried and dropped.**

- The same switch by a sorted table in the typed VM (`t_switch`, cases
  of a switch on texts found by a binary search): its own time went from
  7.6% to 5.5% of a `vm` run, but the VM's loop around it got slower and
  the check 4 ms slower, in three builds (the table kept with the flow,
  or with its operations); left out.
- Cranelift at `speed` for every flow (`PROM_NATIVE_OPT=speed`): the run
  the same in the process (28.3 ms), so the level per flow stays.
- `token_end` comparing a text token's three parts rather than joining
  quotes around its text: the same within the noise; left as it was.

**What the profile showed that was not changed.**

- The generated code is now two thirds of reading a file, spread over the
  parser's flows: each makes a `parsed` record (a block of 18 fields, 12
  of them optional lists) that its caller reads once, and copies it with
  `with`; registers are spilled around the calls. Fewer, smaller results
  in the parser would be the next step, a change of its shape.
- Freeing is still 13% of reading and `malloc` 9%: the `parsed` records
  and their lists, and at the end of the check all the files' tokens and
  trees (about 5% of the run), dropped by the checker's own `Drop`s.
- Each file is split into lines three times (the lexer's `split`, the
  parser's `lines`, the checker's `lines` in `walk`): about 3.8% of the
  run. Handing the lines on would change `file_read`, which the cache
  keeps.
- An integer comparison that is not known exact (`col <= size` in
  `read_line`, TIR's `icmp` without `exact`) is made in `f64`, two
  conversions per comparison.
- On `vm`, the loop is 54% of the run and the slow path 12%, most of it
  making records (`t_record` looks up each field's layout and writes each
  absent optional field one by one); a plan made once per record would
  help there.
- The cache of blocks is still found once per block made (about 1.8%).

**Tested.** `tests/engines.rs` on every engine with the new
`tests/fixtures/offline/characters.prom`: one character of texts kept in
place and of views, ASCII and not, in range and not; a text grown in
place and read as it grows; `normalize` of ASCII and other texts; texts
against `when` and `is one of` with many cases, not ASCII ones and long
ones among them; long lines not ASCII split and read. `value::text::tests`
(the separator found wherever it is; parts of short texts the same as the
general way; a shared string's bytes where generated code reads them, also
after it grows) and `value::tests::texts_split_by_a_byte_are_their_pieces`
under Miri, Stacked and Tree Borrows, as are `typed::` and the cache of
blocks with `PROM_BLOCK_CACHE=1`; the whole suite; `--selfhost=compare`,
`check` and `test --offline`, with `native` and `vm` on every example and
`selfhost/`, cold, warm, with and without `--no-cache` (160 runs, all the
same); `scripts/native-smoke.sh`; `scripts/bench-selfhost.py`.

`runtime::tir::own_tests::the_interpreter_sees_leaks_and_double_frees`
failed under `cargo test --release`, on `origin/main` too: blocks are
counted only in debug builds (`typed::track`), so a release build has no
leak to see. It now runs only in debug builds.

**Profiling.** `PROM_PERF_MAP=1` appends the address, size and name
(`prom:<flow>#<module>`) of each flow's machine code to
`/tmp/perf-<pid>.map`, which `samply` and `perf` read for code made at run
time; `loop_check` (`tests/selfhost_bench.rs`) runs the check of
`PROM_BENCH_TARGET` `PROM_BENCH_RUNS` times in one process for them to
sample.

**Version.** No format changed: kept programs, packs, images and the parse
cache are written as before (the selfhost programs changed, so their kept
program and code have new keys). The cache stays `prom-cache 4`.

**Measured** (Apple M1 Max, release build, wall time, `origin/main` and
this branch alternated; best of 21 for `--no-cache` on `native`, 15 on
`vm` and cold, 31 for the warm checks and `examples/support`, 9 without a
user cache; the machine was shared with other work, its load average
between 12 and 15, so only the bests are compared):

| `prom check --selfhost` | before | after |
|---|---|---|
| `selfhost`, `--no-cache`, user cache filled, `native` / `vm` | 54.3 / 134.3 ms | 44.2 / 127.7 ms |
| the same, a second series | 55.9 / 140.6 ms | 44.7 / 127.9 ms |
| cold, `native` / `vm` | 63.6 / 139.1 ms | 52.4 / 130.2 ms |
| no user cache, `native` / `vm` | 137.0 / 169.3 ms | 122.1 / 156.4 ms |
| warm, `native` / `vm` | 25.4 / 34.9 ms | 24.4 / 34.1 ms |
| warm, `native`, a second series (best of 41) | 23.1 ms | 21.2 ms |
| `examples/support`, warm, `native` / `vm` | 11.0 / 10.7 ms | 10.7 / 10.9 ms |
| `examples/support`, `--no-cache`, `native` | 11.2 ms | 11.3 ms |
| `prom check --no-cache selfhost` (the Rust front end) | 19.7 ms | 18.8 ms |

With `--no-cache` the check is 10-11 ms (19-20%) faster on `native` and
7-13 ms (5-9%) on `vm`; cold, 11 and 9 ms; without a user cache, where the
program is also made and compiled, 15 and 13 ms. The warm check reads no
file and gains 1-2 ms (the checker's comparisons with constants); a small
project the same within the noise (±0.3 ms either way). No check measured
got slower. Against the Rust front end (about 14.4 ms as a command on a
quiet machine, 18.8 here), the check after an edit is now about 2.4 times
as slow, its lexer and parser about 18.5 ms of the run's 29.

### 6.16. Smaller results in the parser, and less around them, as built (PROM-75)

PROM-75 goes on from §6.15 on the check after an edit (`prom check
--selfhost --no-cache`): about 44 ms on `native` and 128 ms on `vm` after
PROM-73, against 15-19 ms for the Rust front end. The code is in
`selfhost/parser.prom` and `selfhost/checker.prom` (the programs),
`src/runtime/tvm/ops.rs` and `src/runtime/tvm.rs` (the typed VM),
`src/value/text.rs`, `src/selfhost.rs` (the session) and
`src/cache/mod.rs` (the version).

**Profiled first** (`samply` at 4,000 samples a second on `loop_check`,
`PROM_PERF_MAP=1`; the typed VM's slow path with a build with line tables,
its addresses read with `atos`). On `native`, in the process (28.2 ms
best of 100):

- Freeing was the largest single cost: `drop_ptrs` 10.6% of the samples
  by itself, `free_block_in` 2.8%, `k_free` 16.9% with what it calls. A
  third of it (5.1% of the run) was the end of `check_sources` letting go
  of every file's tokens and trees, the rest mostly the parser's `parsed`
  records: each flow of the parser made one (a block of 248 bytes, 18
  fields, 16 of them pointers), and most also a list of one value or one
  statement in it, which its caller read once and dropped, walking the
  pointer map of the block each time.
- The parser's flows themselves (`primary`, `postfix`, `found_name`,
  `end_of`, `read_of`): `found_name` worked out where every name ends
  (`end_of`, 5.1% with what it calls) for callers that mostly did not
  look.
- Splitting files into lines: 4.3% (three times each file).
- The lexer's generated code (`read_line` 7%, `name_at` 4.4%).

On `vm` (100 ms in the process after the parser's change below): the loop
56%, `t_switch` 8.8% (a switch on texts compares every case: 30 for
`is_keyword`, 23 for `code_of`, for every name), `t_inst` 9.7%. Of
`t_inst`, about 45% was entering and leaving it (a large function, its
registers saved), and about 30% `t_record`, which looks up each field's
layout and register at every record made.

What was built, each step measured against the step before (best of
100 in the process, `loop_check`, or best of 25 of the command,
alternated):

| Step | before | after |
|---|---|---|
| values, names and statements given in results of their own (in the process, `native`) | 28.2 ms | 24.5 ms |
| records made by a plan in the typed VM (in the process, `vm`) | 94.9 ms | 91.5 ms |
| switches on texts by a search in the typed VM (in the process, `vm`) | 91.5 ms | 91.0 ms |
| the files' tokens and trees left to the end of the process (the command, `native`) | 37.1 ms | 35.5 ms |
| the checker given the lines the parser split (the command, `native`) | 35.5 ms | 35.1 ms |

- **Smaller results in the parser** (`parser.prom`). A value is read into
  a `value_read` (`ok`, `next`, the value, its dotted name), a name or a
  token into a `word_read` (`ok`, `next`, the text), a statement into a
  `statement_read`, a body into a `body_read`, the values of a call or a
  list and the arguments of `run` into results of their own. Each is at
  most 64 bytes of fields, so it is kept in place (§3.5): no block, no
  list of one, nothing to walk when it dies; the caller reads the value
  where it is. A syntax error gives one with `ok: no`, which a caller of
  another kind passes on with its `next` (`value_failed`, `failed`, ...),
  as it passed the `parsed` on before. A name's place is worked out where
  it is used (`name_range`, `end_of` of the token before `next`), not for
  every name; `record_block_at` tells a record written as a block from a
  value by its tokens, without reading it. Declarations, types, fields,
  options and the lines of tests still give a `parsed` (fewer, and read
  once per declaration). The trees and errors are the same, byte for
  byte (`tests/selfhost_parser.rs`, on every file and on 9,000 broken
  inputs, three seeds).
- **Records made by a plan** (typed VM). Making a flow's operations
  (`ops::decode`) now makes a `RecordPlan` for each `Record`: where the
  record goes (in place, a block, an option of a choice with fields, or
  the one block of an option without fields), each field's offset, the
  offset of its value in the frame and its size, and the bytes the fields
  left out have once `missing` (their absent bits among them, the body
  starting zeroed). `Op::Record` runs it in a small function of its own,
  outside `t_inst`.
- **Switches on texts by a search** (typed VM). A switch on a text with
  more than four cases is made a `TextSwitch`: the cases of at most 14
  bytes sorted by the two words a text kept in place has
  (`Text::short_words`, which a short view gives as well), found by a
  binary search; the longer ones compared in turn. Its own time went from
  8.8% to 4.2% of a `vm` run, but the run gained less than 1% (§6.15 saw
  the same: the loop around it does not get faster). Kept, as it is never
  slower.
- **What dies at the end of the process is not freed.** A session for a
  command that ends right after its check (`Session::exiting`, used by
  `prom check --selfhost` and the commands that load with it) asks
  `check_sources` to give back the files as the checker had them
  (`hold`, the new field `checked.held`), takes them typed
  (`Runtime::take_typed`) and forgets them. Only on the typed engines (a
  run that does not run typed would make them `Value`s), only when blocks
  are not counted, and never when the reads are given back (to be kept in
  `.prom-cache/selfhost/` or to run the program). A session made
  otherwise (`loop_check`, `prom lsp --selfhost`) frees them as before.
- **The lines split once less.** `parser.read_of` gives the lines it split
  with the file (`file_read.lines`, optional), the checker takes them
  (`source_module.lines`) rather than splitting the file again; what is
  given back to be kept leaves them out (they are the file's text again),
  so a file read from `.prom-cache/selfhost/` is split by the checker as
  before. The lexer still splits the file itself: it needs each line as
  written (with a `\r`, and the empty line after a last line break), which
  `lines` does not give.

**Tried and dropped, or not done.**

- Integer comparisons not known exact (`ICmp` without `exact`) are still
  made in `f64`. Exact comparisons give the same answer only when both
  integers are within 2^53, which no pass knows yet (a range of values,
  or a check at run time that costs about what the conversions do); left.
- The lexer and the parser's own code (`read_line`, `name_at`, `read_of`'s
  loop over the tokens for their codes, `chunks_of`) are now the largest
  part of reading a file, about 25% of the run; `characters a to b of line` of
  a name still goes to the kernel (`k_part_text`, 1.5%). Not changed.
- The lexer and the parser could share the lines too (about 1.5% more):
  the parser would have to make `lines`' lines from the lexer's, which
  costs about what splitting does.
- Freeing during the run (`drop_ptrs` about 6% after the changes above,
  the lexer's lists and the checker's tables) is still done through the
  layouts' pointer maps; code made per type to drop it was not tried.

**Tested.** `tests/selfhost_parser.rs` (every file, and 3,000 broken inputs
for each of three seeds), `tests/selfhost_tree.rs`,
`tests/selfhost_checker.rs`, `tests/selfhost.rs`, `tests/engines.rs`; the
typed VM's tests with two new flows (`text_switch`: a switch of seven
cases on texts kept in place, views of a split text, a text made by
`lower`, a longer case and the empty text; `made_left_out`: records with
an optional field left out and given), also under Miri, Stacked and Tree
Borrows (`tvm::tests::miri`), as are `typed::`, `value::text` and the new
`short_texts_are_their_words`; the whole suite; `--selfhost=compare`,
`check` and `test --offline`, `native` and `vm`, cold, warm and
`--no-cache`, on every example and `selfhost/` (120 runs), and on every
`.prom` file with characters not ASCII under `examples/`, `selfhost/` and
`tests/fixtures/` (51 files, both engines, `--no-cache`): all the same;
`scripts/native-smoke.sh`; `scripts/bench-selfhost.py --threshold 1.5`
(0.35 of the baseline).

**Version.** `file_read` has a field more, so the cache is `prom-cache 5`
(an entry of `prom-cache 4` is a miss, and is written again). The
selfhost programs changed, so their kept program and code have new keys.

**Measured** (Apple M1 Max, release build, wall time, `origin/main` and
this branch alternated, a copy of each project and a user cache for each;
best of 21 for `--no-cache` on `native`, 15 on `vm` and cold, 31 warm and
for `examples/support`, 9 without a user cache; the machine was shared
with other work, its load average between 20 and 26, so only the bests
are compared):

| `prom check --selfhost` | before | after |
|---|---|---|
| `selfhost`, `--no-cache`, user cache filled, `native` / `vm` | 41.8 / 123.7 ms | 35.3 / 100.3 ms |
| the same, a second series | 42.3 / 123.5 ms | 35.4 / 103.0 ms |
| cold, `native` / `vm` | 49.1 / 130.4 ms | 43.9 / 110.2 ms |
| warm, `native` / `vm` | 21.5 / 33.8 ms | 21.3 / 33.8 ms |
| no user cache (`PROM_CACHE_DIR=`), `native` / `vm` | 60.9 / 55.6 ms | 61.8 / 55.2 ms |
| `examples/support`, warm, `native` / `vm` | 11.1 / 9.8 ms | 10.9 / 10.0 ms |
| `examples/support`, `--no-cache`, `native` | 12.7 ms | 12.5 ms |
| `prom check --no-cache selfhost` (the Rust front end) | 18.2 ms | 18.2 ms |
| in the process (`loop_check`, best of 100 / 30), `native` / `vm` | 28.3-29.0 / 107.4-108.2 ms | 24.7-24.9 / 91.6-92.0 ms |

With `--no-cache` the check is 6.5-7 ms (16%) faster on `native` and
20-23 ms (17-19%) on `vm`; cold 5 and 20 ms. Warm, without a user cache
and on a small project the check is the same within the noise (±1 ms
either way; without a user cache `native` measured 0.9 ms slower, the
program being made and compiled larger). Against the Rust front end
(18.2 ms here), the check after an edit is now about 1.9 times as slow.

### 6.17. Fewer trips to the allocator and the kernel, as built (PROM-76)

PROM-76 goes on from §6.16 on the check after an edit (`prom check
--selfhost --no-cache`): about 35 ms on `native` and 100 ms on `vm` after
PROM-75, warm about 21 and 34 ms, against about 18 ms for the Rust front
end. The code is in `src/runtime/tir/exact.rs` (new),
`src/runtime/tvm/tnative/codegen.rs` and `src/runtime/tvm/tnative.rs`
(the code generator and its kernel), `src/runtime/tvm/kernel.rs`,
`src/typed/mem.rs` (blocks and drops) and `src/value/text.rs`.

**Profiled first.** `samply` at 4,000 samples a second, `PROM_PERF_MAP=1`,
on `loop_check` and, new here, on the command itself: 80 runs of `prom
check --selfhost --no-cache selfhost` under the profiler, the thread that
runs the front end alone (its samples are about 30 ms of the 35). The
machine code of the hot flows was read with its samples (Cranelift's
code written out and disassembled), and the kernel's functions likewise.
Of the run's thread, on `native`:

- **The allocator, about 10%**, which `loop_check` hides (a process that
  checks 200 times has its cache of blocks full): a command starts with
  the cache of freed blocks (§4.8) empty, and it keeps at most 64 of each
  size, so most blocks came from `calloc` (`alloc_block` through
  `k_new_block` 3.3 points, `push_item` growing lists 0.6), and most of
  the rest were the strings of texts made longer (`k_concat`, 1.8).
- **The lexer's and the parser's own code**, as T17 found: `read_line`
  8.4%, `name_at` 5.4%, `read_of` 4.1%, `primary` 2.5%, `postfix` 2.0%,
  `end_of` 1.6%, `chunks_of` 1.6%. What the code does there: each
  character a text kept in place written to the frame and compared by its
  words; each `t.kind is "keyword"` a copy of the field into a register of
  its own, then the comparison; constants written to the frame each time
  round; in `read_line`, the frame's address spilled and read back before
  most uses (Cranelift's allocator, with about 15 values live across
  calls). Cutting a name out of its line (`characters start to col - 1 of line`)
  still went to the kernel (`k_part_text`, 1.2%, with the spills around
  the call). `col <= size` each time round converted both integers to
  `f64`.
- **Freeing during the run**, about 3% (in `loop_check` 8%, but most of
  it the end of `check_sources`, which the command leaves to the end of
  the process, §6.16): one call of `drop_ptrs` for each item of a list,
  its prologue and epilogue a fifth of its samples, and a `match` on each
  pointer.
- **`split`**: 10,129 calls a check, 897 KB: the 16 of the files (the
  lexer's and the parser's of each), and the checker's small ones of type
  names and paths (by a space 4,069 times, by `.` 3,263). The kernel's
  function 3.6%, and the way to it from the generated code through the
  typed engine (`k_slow`, `t_inst`, `t_kernel`) about as much again for
  all the kernel's functions that take it.
- Lists grown by doubling: 110 times a check a list of more than 100
  items, 9.8 MB moved (the files' tokens, 72 bytes each, and their codes);
  `memmove` from `push_item` 1.9%. Tables: SipHash 1.2%, finding a key
  1.4%.

On `vm` the picture of §6.16 holds: the loop (`t_exec`) 58% of its own.

What was built, each step measured in the process against the step
before, or as the command against `origin/main` (best of 60 in the
process, `loop_check`, `native`; best of 21 of the command, alternated):

| Step | before | after |
|---|---|---|
| integer comparisons exact where one side is bounded; a few characters cut in generated code; the depth of flows read again (in the process) | 25.2 ms | 24.1-24.6 ms |
| the items of a list dropped in one loop (in the process) | 24.5 ms | 23.8 ms |
| the steps above (the command) | 35.5 ms | 34.8 ms |
| small blocks from an arena (the command) | 34.8 ms | 34.1 ms |
| `split` and `lines` straight into their list, and to the kernel; the arena's lists handed over at once (the command) | 34.1 ms | 33.6 ms |

- **Exact integer comparisons** (`tir/exact.rs`, a pass after small flows
  are put in place). The language compares integers as numbers (`f64`).
  That is the same as comparing them as integers whenever one of the two
  is strictly between -2^53 and 2^53: such a `b` is exactly a number and
  no other integer rounds to it (one of more than 2^53 rounds to 2^53 or
  more), so `f64(a) = f64(b)` exactly when `a = b`, and the conversion
  never going down, `f64(a) < f64(b)` exactly when `a < b`. One side is
  enough. The pass bounds each register of integers: a constant by
  itself, a length or count by 2^48 (no text, list or table that long
  fits in a machine's memory), a sum, difference, product, quotient or
  remainder by those of its operands, a copy by its source; anything
  else (an input, a field, an item, what a flow gives) has none, and a
  register still growing after four rounds (`set i to i + 1` in a loop)
  has none. 432 of the 600 integer comparisons of the selfhost programs
  are made exact (`col <= size`, `count of x is 1`, `depth > 0`); most of
  the rest are `peek`'s `at >= cur.size` (an input and a field) where it
  is put in place, 152 times. The results are the same in every case:
  `tests/fixtures/offline/comparisons.prom` compares 2^53 - 1, 2^53 and
  2^53 + 1, and their opposites, with constants on both sides of 2^53,
  with lengths, with sums of them, and two integers neither bounded, and
  integers with numbers, on every engine (`tree` and `vm-dyn` included).
  The gain alone is small (the conversions cost about what a comparison
  does on this machine); it is kept for being exact where it can be.
- **A few characters of an ASCII text cut in generated code.**
  `characters a to b of t` with `a` < `b`, of at most 14 characters, all
  ASCII, inside the text: a text kept in place, as the kernel makes it
  (its bytes after the characters zero), from the two words of a text
  kept in place (shifted) or from 16 bytes of the shared string read at
  once. A shared string now keeps its length in bytes next to the address
  of its first byte (`TEXT_SIZE_AT`), set wherever the string changes, so
  that the 16 bytes are read only when the string has them; otherwise,
  and for anything else, the kernel. `k_part_text` is gone from the
  profile.
- **The depth of flows read again** at the end of a flow (one less than
  it is then, every flow it ran having put it back) rather than held in
  two machine registers through the whole flow.
- **The items of a list dropped in one loop** (both engines: they free
  through the same `Layouts`). Dropping a pointer is inlined
  (`drop_ptr`), and a list's or table's items are dropped by
  `drop_items` in one loop, with a loop of its own for items that are one
  text, one pointer or two; a record's pointers likewise. No call for
  each item.
- **Small blocks from an arena** (`typed::mem::reuse`). Blocks of up to 64
  words (a whole number of them) are carved one after the other from
  chunks of 256 KiB that the thread making them takes, zeroed, from the
  allocator; a block freed goes on a list of its size, on the thread that
  frees it, for the next block of that size made there. A thread keeps at
  most 64 blocks of a size: past that, its list goes as a batch to a pool
  the threads share (under a lock, once every 64 blocks), and a thread
  whose list is empty takes a batch from the pool before it carves a new
  block. A thread that ends hands its lists to the pool the same way
  (their last block and length are kept, so this is at once) and the room
  left in its chunk to the others; code that runs on a thread whose arena
  is gone uses the pool and a shared room, under the lock. Small blocks
  are never given back to the system (chunks are not: a block of one may
  be held by any thread), but memory stays bounded by the peak: a block
  is carved only when no block of its size is free but on other threads'
  lists, so the blocks ever carved of a size are at most the most held at
  once and 64 for each thread. Blocks made on one thread and freed on
  another (`prom serve`, the threads that read the kept program) come
  back through the pool rather than piling up on the thread that frees
  them; a first version without the bound let them, and cost about the
  same (below). A block of these sizes grown
  is moved to a new one (it never goes to `realloc`). `PROM_BLOCK_CACHE=0`
  still turns it off (every block from the allocator and back), and so
  does Miri unless `PROM_BLOCK_CACHE=1`. In the command, `calloc` for
  blocks is gone from the profile.
- **`split` and `lines` straight into their list.** The pieces are
  written into the list's block as they are found (its room the number of
  separators and one), not into a `Vec` then copied; from generated code
  the two go to the kernel's functions directly (`K::Split`, `K::Lines`),
  not through the typed engine; `split` by an empty text still does, for
  its message.

**Tried and dropped, or not done.**

- Constant texts kept in place made in a loop written once before the
  flow's first block (the `Const` then doing nothing): 23.5-24.1 ms both
  ways, in the process. Dropped.
- What is known of the character `characters i to i of t` gives kept in a machine
  register (its byte, or -1), and comparisons with a constant of one
  character and `is_letter` and the others answered from it without
  reading the frame: 22.9-23.6 ms both ways. Dropped. On this machine a
  load from a word just stored costs about what the register does; what
  pays is fewer calls and fewer allocations.
- Code generated per type to drop it: not built. Once the items of a list
  are dropped in one loop, freeing during the run is about 2.5% of the
  command (`free_block_in` with the drops inlined into it); code per type
  would still visit each pointer, and save the dispatch on its kind, well
  under 1%. The typed VM's drops are the same code (above).
- A faster hasher for tables: not changed. SipHash is chosen (see
  `value::TableHasher`) because tables are read from requests (`prom
  serve`); it is 1.2% of the run.
- Lists grown by more than twice their room once large: would cut the
  9.8 MB moved, for up to twice the memory of the largest lists; left.
- Integer comparisons checked at run time (both sides within 2^53, else
  as numbers): costs about what the conversions do; not built. The
  comparisons left are mostly of an input and a field.
- The frame's address spilled in large flows (`read_line`): Cranelift's
  register allocator decides; not addressed. Neither are the copies of a
  field into a register before it is compared with a constant.

**Risks.** The arena never gives small blocks back to the system: a
process keeps the most it ever held of each size (and up to 64 free
blocks of each size on each thread). A long `prom serve` that once makes
many small blocks keeps their memory, though it does not grow past that
peak. The 16 bytes read for a part of a text rely on the string's
length kept next to it (`TEXT_SIZE_AT`), which `Text::push_str`, the only
code that changes a shared string, sets.

**Tested.** The new fixture `tests/fixtures/offline/comparisons.prom`
(integers at the edges of 2^53, both signs, lengths and sums, numbers),
and `characters.prom` with every part of up to 17 characters of texts
kept in place and of views, ASCII and not, from before their start to
past their end (and a view that ends where its string does), against the
same part put together a character at a time, and names cut out of
lines, on every engine (`tests/engines.rs`); `typed::tests::
blocks_go_from_thread_to_thread_in_the_arena` (blocks made on a thread
and freed on another, a thread's lists taken by the next, a block grown
on another thread) and `blocks_made_here_and_freed_there_stay_bounded`
(a thread making 500 blocks a round and another freeing them, 200
rounds: at most the 500 and 64 for each thread's list are carved; without
the bound, 100,000 were), under Miri with `PROM_BLOCK_CACHE=1`, Stacked and Tree
Borrows, as `typed::` is under Miri without it and with it; the ownership
dumps (`tests/fixtures/typed/own.dump`, their comparisons now exact); the
whole suite; `--selfhost=compare`, `check` and `test --offline`, `native`
and `vm`, cold, warm and `--no-cache`, on every example and `selfhost/`
(120 runs), and on every `.prom` file with characters not ASCII under
`examples/`, `selfhost/` and `tests/fixtures/` (52 files, both engines,
`--no-cache`): all the same; `scripts/native-smoke.sh`;
`scripts/bench-selfhost.py --threshold 1.5` (0.34 of the baseline).

**Version.** No format changed: the cache stays `prom-cache 5`. The kept
programs change (their comparisons), and so does the machine code (the
layout of a shared string): both are keyed by the build of prom.

**Measured** (Apple M1 Max, release build, wall time, `origin/main` and
this branch alternated, a copy of each project and a user cache for each;
best of 21 for `--no-cache` on `native`, 15 on `vm` and cold, 31 warm and
for `examples/support`, 9 without a user cache; the machine was shared
with other work, its load average between 19 and 35, so only the bests
are compared):

| `prom check --selfhost` | before | after |
|---|---|---|
| `selfhost`, `--no-cache`, user cache filled, `native` / `vm` | 35.7 / 102.6 ms | 34.7 / 101.1 ms |
| the same, a second series (`native`) | 36.0 ms | 33.1 ms |
| cold, `native` / `vm` | 43.1 / 108.5 ms | 40.4 / 106.0 ms |
| warm, `native` / `vm` | 20.4 / 33.6 ms | 20.6 / 32.6 ms |
| no user cache (`PROM_CACHE_DIR=`), `native` / `vm` | 125.4 / 123.3 ms | 122.8 / 123.7 ms |
| `examples/support`, warm, `native` / `vm` | 10.4 / 10.3 ms | 10.4 / 10.3 ms |
| `examples/support`, `--no-cache`, `native` | 11.1 ms | 10.9 ms |
| `prom check --no-cache selfhost` (the Rust front end) | 18.1 ms | 18.3 ms |
| in the process (`loop_check`, best of 100 / 30), `native` / `vm` | 26.2-26.5 / 90.7-97.9 ms | 24.2-24.5 / 90.4 ms |

With `--no-cache` the check is 1-3 ms (3-8%) faster on `native` and
about 1.5 ms on `vm`; cold 2.7 and 2.5 ms; in the process 2 ms (8%) on
`native`. Earlier series on a less loaded machine (load average about 10,
the steps' table above) measured 35.2-35.8 → 33.6-34.1 ms on `native` and
101.5-101.9 → 99.4-100.8 ms on `vm`. Warm, without a user cache and on a
small project the check is the same within the noise. The bound on each
thread's lists (above) was measured against the first version without
it, alternated: `--no-cache` 33.4 → 33.8 and 33.4 → 33.7 ms on `native`
(medians 34.7 → 35.0 and 35.2 → 35.5), 97.7 → 99.7 and 100.0 → 100.5 ms on
`vm`, cold 40.7 → 41.6 ms, warm 19.6 → 20.2 ms; in the process 22.3-22.7
ms both ways on `native` and 88.6-88.9 → 87.9-88.0 ms on `vm`: up to about
1% on the command, within the noise in the process; the numbers above
are with it. This is less than
T17 gained: what is left of the run is spread thin over the lexer's and
the parser's code, where removing loads and stores from the frame did not
pay (above), and the Rust front end (about 18 ms) is still about 1.85
times as fast as the check after an edit.

### 6.18. Values held in machine registers, as built (PROM-77)

PROM-77 goes on from §6.17 on the check after an edit (`prom check
--selfhost --no-cache`): 33.6 ms on `native` in the 0.9.0 release (warm
19.8 ms), against 14.8 ms for the Rust front end. §6.17 found that what is
left is spread over the lexer's and the parser's generated code, and that
removing one load or store from the frame at a time did not pay; this
ticket makes the structural change instead. The code is in
`src/runtime/tvm/tnative/codegen.rs`.

**Profiled first** (`samply` at 4,000 samples a second on `loop_check`,
`PROM_PERF_MAP=1`; the flows' machine code written out with the new
`PROM_NATIVE_DUMP=<folder>` and disassembled, each instruction given its
samples). On `native`, in the process (22.3 ms best of 60):

- The generated code itself was 60% of the samples: `read_line` 9.3%,
  `name_at` 6.0%, `read_of` 4.5%, `primary` 2.7%, `postfix` 2.2%,
  `chunks_of` 2.0%, `end_of` 1.9%, then the checker's flows at about 1%
  each. The rest: freeing (`free_block_in` 5.6%, `drop_ptrs` 1.8%), the
  allocator (about 5%), `split` (3.2%), the typed engine's slow path
  (`t_kernel`, `k_slow`, 3%), tables (`TableIndex::get` 1.7%, SipHash 1.2%).
- In `name_at`, the loop over a name's characters: `c`, the character
  `characters col to col of line` gives, was written to the frame (three words) and
  read back at once by the comparison with `"_"`, by `is_letter`, by
  `is_numeric` and by its drop; the constant `"_"` was written to the
  frame each time round, though only the kernel's comparison of a shared
  text reads it there; the line's words were loaded again for each
  character. About a tenth of the flow's samples were on those stores and
  the loads right after them; most of the rest sit after the branches on
  the character's class (mispredicted: a letter or not), which no change of
  where values are kept removes.
- Across the parser's flows (`primary`, `postfix`, `read_of`, `end_of`),
  every field of a result kept in place (`value_read`, `word_read`, a
  `spot`, a `cursor`) was read from the frame where it was used, and every
  record made was stored there field by field, often only to be read back
  by the next instruction. In `primary`, 1,970 of 5,522 machine
  instructions were loads or stores off a register (the frame, blocks),
  1,307 more on the stack (Cranelift's spills and the prologue).
- In `read_line`, Cranelift spills the frame's address and about 15 other
  values held across the many calls (1,037 accesses to the stack in 4,430
  instructions); this is the register allocator's choice and stays.

**What was built: registers held in machine words.** Since T7, registers of
one word or one byte were Cranelift variables, written to the frame only
where something reads them there. Now so are texts (24 bytes), optional
texts, records kept in place and optional records beside their flag, of
more than a word and at most 80 bytes, holding no `dyn` value: a variable
for each 8 bytes (`declare_var`, made SSA by `cranelift-frontend`), the
last one's bytes past the register's size unused.

- **What reads the frame.** The frame is read and written by: the kernel's
  functions that take an address (texts compared, cut, joined or split
  through the kernel, tables, `add` when the list grows, `widen_copy`), the
  typed engine's function for an instruction not compiled (`k_slow`, which
  reads and writes the registers `Tir::defs_uses` names), the unwinds
  (`k_unwind`: every register a part of which the unwind drops), the ends
  of a flow (`stop`, no `when` matched: the register shown), a switch the
  kernel decides, and a flow run on the typed engine from compiled code
  (its inputs, in the frame its caller made). Nothing else reads a frame:
  a trace is made of flows and messages, not registers; code moves from
  the typed engine to compiled code only at the start of a flow; a flow
  that is too deep drops its inputs, which are still where its caller
  wrote them.
- **Written there where something may read it.** Every access of a
  register by the code generator goes through one place (`fload`,
  `fstore_at`, `read`, `write`), which uses the variables of a register
  held in words and the frame for the others. Where an address is needed,
  `addr_in` writes the register to the frame first (`spill`) and
  `addr_out` leaves it to the caller to read it back after the kernel
  wrote it (`reload`); the slow path, the unwinds and the ends of the flow
  spill what they read and reload what they write, as they did for the
  registers of one word. A register's bytes are read and written in
  pieces aligned both where they are read and where they are written
  (8, 4, 2 or 1 bytes), so a piece never crosses a word; a field of one
  byte is a shift and a mask of its word. So a register held in words is
  always right, whichever registers are held: the choice below is only of
  where it pays, and the whole suite was also run with every register
  that may be held held (a switch made for the purpose, since removed),
  on this machine and on x86_64.
- **Which are held** (`held_in_words`). A register stays in the frame when
  more of the instructions that name it hand it to the kernel or the typed
  engine than not: it would be written there each time anyway. One that
  reaches them only on a rare path (a shared text compared by the kernel,
  a message made on a failure) is held in words and spilled on that path.
  An input the flow never writes stays in the frame where its caller wrote
  it, read where it is used rather than held (and spilled around calls)
  through the whole flow.
- **What it gives.** A character cut out of a line, compared with a
  constant and tested for its class is never written to the frame on the
  common path; the constant text it is compared with is two immediates;
  a field of a result kept in place is a variable (often no instruction at
  all), and a record made is its words. A text kept in place is counted
  from its data word in a machine register, the kernel called (with the
  text spilled) only for a shared string. In the flows above, the loads
  and stores off a register fell by 25-40% (`primary` 1,970 → 1,450,
  `read_of` 451 → 338, `end_of` 294 → 213, `chunks_of` 366 → 224,
  `read_line` 1,335 → 1,075); the stack accesses (Cranelift's spills of
  values held across calls) rose in some (`postfix` 1,310 → 1,731,
  `end_of` 54 → 180) and fell in others (`primary` 1,307 → 1,098). The
  machine code of the selfhost programs is about the same size (1.75 →
  1.77 MB). The generated code's own samples in `loop_check` fell by
  about a quarter.

Each step measured in the process (`loop_check`, `native`, best of 60,
alternated, the machine loaded):

| Step | before | after |
|---|---|---|
| texts and optional texts held in words | 22.2-22.4 ms | 20.6-20.7 ms |
| records kept in place held in words too (at most 80 bytes) | 20.6-20.8 ms | 19.3-19.4 ms |
| inputs never written left in the frame | 19.2-19.4 ms | 19.1-19.3 ms |
| a register left in the frame only when most of its instructions hand it to the kernel (rather than when one does) | 19.1-19.3 ms | 19.2 ms |

**Tried and dropped, or not done.**

- Holding records of up to 40 bytes only (`spot`, `place`, the four
  integers of a place): 20.5-21.1 ms, slower than texts alone: values
  then go back and forth between registers held in words and registers in
  the frame. Up to 160 bytes: the same as 80 (19.4 ms); 80 is kept.
- Every register that may be held held, whatever its instructions:
  19.2-19.4 ms, the same as the rule kept; the rule is kept as it writes
  less to the frame in flows that use a text mostly through the kernel.
- Holding registers in words only in the flows compiled at `speed` (those
  with a loop), to compile faster: compiling took about as long (the flows
  with a loop are most of the time Cranelift takes). Dropped.
- Not addressed: the branches on a character's class in `name_at` and
  `read_line` (mispredicted by nature); the stack spills of values held
  across calls in the largest flows (`read_line`, `postfix`), Cranelift's
  register allocator's choice; the `cset`, `and`, `tst`, `b.ne` Cranelift
  makes of two conditions joined; freeing (`free_block_in` about 6%), the
  allocator (about 5%) and `split` (about 3%), which §6.17 looked at.

**Risks.** Compiling takes longer: more SSA values for Cranelift's
register allocator. The 328 flows of the selfhost programs took 60-61 ms
to compile (wall time, on threads, best of 8) and now 66-67 ms; a check
without a user cache (which compiles them) is about 6 ms slower (110.0 →
116.0 ms best of 21, 109.5 → 115.9 ms best of 31). With a user cache (the
usual case: the code of the selfhost programs is kept there, §6.10) nothing
is compiled. A register held in words is right only as long as every
access of the code generator goes through the accessors above; a new
instruction compiled inline that takes a register's address directly
would read a stale frame. `addr` asserts (in debug builds) that it is not
given a register held in words, and the engines' tests ran with every
register that may be held held.

**Tested.** The whole suite, twice more with every register that may be
held held (texts, then texts and records); `tests/engines.rs`,
`tests/selfhost.rs`, `tests/selfhost_parser.rs` and the typed VM's tests
built for x86_64 and run under Rosetta with every register held, and
`scripts/native-smoke.sh`, `--selfhost=compare` (120 runs) and the files
not ASCII with an x86_64 `prom`; `tests/selfhost_parser.rs` on 3,000
broken inputs for each of three seeds; `--selfhost=compare`, `check` and
`test --offline`, `native` and `vm`, cold, warm and `--no-cache`, on every
example and `selfhost/` (120 runs), and on every `.prom` file with
characters not ASCII under `examples/`, `selfhost/` and `tests/fixtures/`
(52 files, both engines, `--no-cache`): all the same;
`scripts/native-smoke.sh`; `scripts/bench-selfhost.py --threshold 1.5`
(0.30 of the baseline). No unsafe code was added that Miri can run: the
change is in the code generator; the generated code cannot run under
Miri (§6.2.1), and `PROM_NATIVE_DUMP` reads the loaded code, outside it.

**Version.** No format changed: the cache stays `prom-cache 5`. The machine
code changes; its entries are keyed by the build of prom (the fingerprint
of its sources, `PROM_SOURCE_HASH`), so code made by an earlier build is a
miss. The TIR and the kept programs are unchanged.

**Measured** (Apple M1 Max, release build, wall time, `origin/main` and
this branch alternated, a copy of each project and a user cache for each;
best of 21, a second series of 31; the machine was shared with other
work, its load average between 8 and 11, so only the bests are compared):

| `prom check --selfhost` | before | after |
|---|---|---|
| `selfhost`, `--no-cache`, user cache filled, `native` / `vm` | 32.8 / 95.8 ms | 30.2 / 96.1 ms |
| the same, a second series (`native`) | 32.7 ms | 29.8 ms |
| cold, `native` / `vm` | 39.4 / 102.5 ms | 36.8 / 103.7 ms |
| warm, `native` | 19.7 ms (19.8) | 19.5 ms (19.7) |
| no user cache (`PROM_CACHE_DIR=`), `native` | 110.0 ms (109.5) | 116.0 ms (115.9) |
| `examples/support`, warm / `--no-cache`, `native` | 10.0 / 10.4 ms | 10.1 / 10.5 ms |
| `prom check --no-cache selfhost` (the Rust front end) | 16.9 ms | 17.0 ms |
| in the process (`loop_check`, best of 100 / 30), `native` / `vm` | 22.3 / 86.8-87.0 ms | 19.1 / 86.5 ms |
| compiling the selfhost programs' 328 flows (best of 8) | 60.4 ms | 66.6 ms |

With `--no-cache` the check is 2.6-2.9 ms (8-9%) faster on `native`, cold
2.6 ms; in the process 3.2 ms (14%). `vm` is not changed (its numbers move
within the noise). Warm and on a small project the check is the same
within the noise: there the selfhost programs run little. Without a user
cache it is about 6 ms (5%) slower, compiling taking longer (above).
Against the Rust front end (17.0 ms here), the check after an edit is now
about 1.75 times as slow.

### 6.19. Programs against Rust, as built (T11, PROM-62)

Until T11 every number in this document was the front end written in
prom. T11 measures prom programs in general against the same programs
written in Rust, on every engine, so that "close to Rust" has a number per
shape of program, and keeps those numbers per release. No thresholds yet
(§9): the numbers are recorded, not judged.

**What was built.**

- **The programs** (`bench/programs/`, a project of its own): one flow
  `main n` each, a fixed size, a checksum printed. `loops` (a linear
  congruential generator: integer arithmetic, `rem`, `div`), `collatz`
  (`repeat while`, `if`, a flow run per number), `fib` (naive recursion),
  `lists` (`add`, a filter, `sort`, items by position), `records` (1,000
  records of five integers moved in rounds by a flow that makes each anew
  with `with`), `tables` (text keys: count, look up, `remove`, `keys` in
  order), `text` (lines built with `+`, `join`, `lines`, `split`,
  `integer_of`, `characters` and `when` on each), `choices` (a choice with
  fields made and branched on, a plain choice given by a flow), and
  `startup`, which does nothing (what starting `prom run` costs). The
  three kernels of `bench/typed/kernels.prom` (§8: `scan`, `descend`,
  `names`) are run as they are.
- **The Rust programs** (`bench/rust/`, one binary each): the same
  algorithm in safe, idiomatic Rust with std only (structs, enums and
  `match`, `Vec`, `HashMap` with its keys sorted where prom walks a table,
  `String`), `--release` with LTO, printing the same checksum. Idiomatic
  means what a Rust programmer would write, not a transcription: the
  `descend` parser keeps its position in `&mut self` where prom threads
  records through the calls; `records` makes a new `Vec` each round, as
  prom does, but its structs are `Copy`. Rust's arithmetic does not check
  for overflow in release builds where prom's does; no program comes near
  it. The package has its own `[workspace]`, so `cargo test --workspace`
  does not build it.
- **The script** (`scripts/bench.py`): builds the Rust programs, copies the
  prom ones to `target/bench-work/` (the caches they fill stay out of
  `bench/`), and runs each program on each engine: wall time of the whole
  process (`prom run --no-trace`, or the Rust binary), the best of
  `--runs` after a run that is not counted; that run compiles the flows of
  `native` into the project's cache, so the timed runs load them
  (`PROM_NATIVE_BACKGROUND=0`: compiled first, not on a thread while the
  typed VM starts). Each engine must print Rust's checksum; one that does
  not, or fails, is listed as a disagreement and the script exits with 1.
  An engine whose uncounted run takes longer than `--budget` (4 s) is
  timed on a size ten times smaller (`fib`: 5 less) and its time scaled by
  the work of each size, marked `~`. Then `prom check --selfhost
  --no-cache selfhost` on each engine against `prom check --no-cache
  selfhost`, and with `--phases` the lexer, parser and checker of each
  (`phases` of `tests/selfhost_bench.rs`, in one process, processor time),
  which now also times the same steps with the Rust front end. A table on
  stdout, everything in a JSON file.
- **CI**: the `bench programs` job runs it on `ubuntu-latest` (`--phases
  --runs 3`) and uploads the JSON as the `bench-results` artifact; it
  fails only on a disagreement. The `bench` job and its threshold on the
  selfhost check (§6.9) are unchanged.
- **Per release**: the JSON committed as
  `bench/results/<version>-<os>-<arch>.json` from the release commit on a
  quiet machine (`bench/results/README.md`). The first is
  `bench/results/0.9.0-dev-darwin-arm64.json`.

**No engine disagreed** with Rust on any program: 12 programs, 5 engines,
all the same checksum.

**Measured** (Apple M1 Max, `main` after 0.9.0 at 5631c50, release build;
a developer machine shared with other work, load average 8-13 during the
run, so single numbers move by 10% or so; wall time of the process, best
of 5, in ms, and the ratio to Rust; `~` timed on the smaller size and
scaled):

| program | size | Rust | `native` | `vm` | `vm-dyn` | `native-dyn` | `tree` |
|---|---|---|---|---|---|---|---|
| startup | — | 3.5 | 6.0 (1.8x) | 6.9 (2.0x) | 5.0 (1.5x) | 4.8 (1.4x) | 4.7 (1.4x) |
| loops | 25,000,000 | 89.4 | 199.0 (2.2x) | 1,522.8 (17.0x) | 1,336.6 (14.9x) | 364.4 (4.1x) | 3,006.9 (33.6x) |
| collatz | 1,000,000 | 137.2 | 548.9 (4.0x) | ~5,143 (37.5x) | ~4,868 (35.5x) | 1,682.0 (12.3x) | ~7,810 (56.9x) |
| fib | 34 | 20.8 | 93.1 (4.5x) | 426.5 (20.6x) | 895.8 (43.2x) | 860.0 (41.4x) | 1,674.4 (80.7x) |
| lists | 3,000,000 | 54.4 | 242.7 (4.5x) | 556.9 (10.2x) | 508.1 (9.3x) | 382.3 (7.0x) | 728.2 (13.4x) |
| records | 10,000 rounds | 14.2 | 188.5 (13.2x) | 1,141.1 (80.2x) | 1,776.3 (125x) | 1,771.3 (125x) | 2,929.2 (206x) |
| tables | 2,000,000 | 258.7 | 280.7 (1.1x) | 488.2 (1.9x) | 664.2 (2.6x) | 648.8 (2.5x) | 760.7 (2.9x) |
| text | 200,000 lines | 107.2 | 440.0 (4.1x) | 821.8 (7.7x) | 800.3 (7.5x) | 708.3 (6.6x) | 1,044.8 (9.8x) |
| choices | 5,000,000 | 44.6 | 132.3 (3.0x) | 855.1 (19.2x) | 1,263.1 (28.3x) | 1,044.3 (23.4x) | 2,178.1 (48.8x) |
| scan | 3,000,000 | 70.3 | 77.2 (1.1x) | 435.3 (6.2x) | 922.5 (13.1x) | 891.9 (12.7x) | 1,397.7 (19.9x) |
| descend | 250,000 | 14.1 | 90.8 (6.4x) | 449.4 (31.8x) | 834.4 (59.0x) | 869.5 (61.5x) | 1,450.1 (103x) |
| names | 2,000,000 | 167.2 | 264.3 (1.6x) | 482.0 (2.9x) | 631.7 (3.8x) | 624.5 (3.7x) | 702.6 (4.2x) |
| selfhost check (`--no-cache`) | `selfhost/` | 18.6 | 30.2 (1.6x) | 98.0 (5.3x) | 717.5 (38.5x) | 736.3 (39.5x) | 801.8 (43.0x) |

The selfhost front end by step (`selfhost/`, processor time in ms, best of
5; each step alone pays a session's setting up, so the three add up to
more than the run in one process):

| | lexer | parser | checker | the three in one process | `prom check` (wall) |
|---|---|---|---|---|---|
| Rust front end | 2.4 | 3.4 | 4.6 | 10.4 | 15.9 |
| `native` | 15.4 | 14.6 | 15.0 | 19.9 | 28.6 |
| `vm` | 39.0 | 45.3 | 28.4 | 87.6 | 104.7 |
| `vm-dyn` | 512.3 | 99.1 | 30.8 | 652.4 | 660.4 |
| `native-dyn` | 515.7 | 81.4 | 33.3 | 622.3 | 667.0 |

**Where prom is close.** On `native`: tables with text keys (`tables`
1.1x, `names` 1.6x) and building and reading a list of records (`scan`
1.1x), where Rust spends its time in the same places (hashing, allocating
strings and vectors) and prom's kernel does that work in Rust; integer
loops (`loops` 2.2x), choices with fields (`choices` 3.0x); the selfhost
check (1.6x as a command, 1.9x in one process). Starting a run costs about
2.5 ms more than starting a Rust program.

**Where it is far.** On `native`: `records` 13.2x, `descend` 6.4x, then
`fib` and `lists` 4.5x, `text` 4.1x, `collatz` 4.0x: making records,
calling flows, and adding to lists. The other engines are 2-200 times
slower than Rust, and the typed VM is *slower* than the dynamic one on
integer loops (`loops` 1,523 against 1,337 ms, `collatz` 5,143 against
4,868), though faster everywhere else.

**What the profiles of the worst two suggest** (`samply` at 4,000 samples
a second, `PROM_PERF_MAP=1`, `native`; findings for later tickets, nothing
changed here):

- `records` (n = 20,000): the generated code of `step` 41% of the
  samples and of `main` 29%; adding to the list 22%, through the kernel
  for every item (`k_push`, `push_item`, then `k_grow` 11.6% and
  `memmove` 8.7%); dropping the old lists 5% (`free_block_in`). TIR shows
  why `step` is heavy for five additions: a 48-byte record given and given
  back through a 544-byte frame of 33 registers, each `with` a copy of
  the record into a new register (`r17 = r0 with once vx`, then `r18 =
  r17 with once bounces`), and the item `dup`ed out of the list before
  the call. Rust's structs are `Copy` values the compiler keeps in
  registers (its whole run is 14 ms, a fifth of it starting the process).
  Suggests: `add` done in generated code when the list has room, why
  `k_grow` and `memmove` cost so much when the list grows (worth checking
  that it grows geometrically), two `with`s on one record merged into one, and
  records of a few words given and returned in registers (§5).
- `descend` (n = 250,000): allocating and freeing blocks 39% inclusive
  (`k_free` 27%, of which `free_block_in` 18.6%; `k_new_block` 11.7%,
  `memset` 4.3%): every `parsed` result holds a `spot` and an `expr`,
  each a block of its own made, read once and freed. The flows' own code
  (`sum`, `product`, `primary`, `make_cursor`) is the remaining 55%.
  Suggests: records of fixed size held in place inside their parent
  instead of boxed, or their blocks reused when the result dies at once.

Shorter profiles: `fib` (4.5x) spends 94% of its samples in its own
generated code, nothing in the kernel, so what is left is the cost of a
flow's call (its frame, the checks of the arithmetic) against a Rust call
that LLVM partly inlines; `collatz` is likely the same, a flow run per
number (not profiled). `text` (4.1x) is spread over the kernel: the
generated code of `main` 15%, the typed engine's slow path for kernel
functions (`t_kernel`, `k_slow`) 11%, `integer_of` through the general
number reader (`number_of`) 7.3%, `memmove` 7.2%, `characters` 5.9%,
making texts (`push_str`, `of_int`, `Text::new`) 12%. And `vm`'s integer
loops being slower than `vm-dyn`'s is worth a look of its own.

### 6.20. Cheaper calls and records, as built (T20, PROM-78)

T20 takes the worst rows of §6.19 on `native`: `records` 13.2x Rust,
`descend` 6.4x, `fib` and `lists` 4.5x, `collatz` 4.0x. The code is in
`src/runtime/tvm/tnative.rs`, `src/runtime/tvm/tnative/codegen.rs`, the
kernel's `sort` (`src/runtime/tvm/kernel.rs`) and the arena of blocks
(`src/typed/mem.rs`).

**Profiled first** (`samply` at 4,000 samples a second, `PROM_PERF_MAP=1`,
the flows' code written out with `PROM_NATIVE_DUMP` and disassembled):

- `fib`: all of it in its own code, about 60 machine instructions a call:
  the caller loaded the callee's frame size from its `Env`, bumped the
  engine's stack and checked its end, wrote the argument into the
  callee's frame, called, put the stack's top and end back and read the
  result back from its own frame; the callee loaded and stored the depth
  through a pointer twice, and saved ten registers, most of them holding
  the caller's side of all that across the calls.
- `records`: 5% of the time in `k_grow`, the kernel function that makes a
  new chunk of the frame stack, called on *every* call `main` made: a
  flow run by the typed engine (the first one) left the stack's top and
  end null, so each call it made found no room, and put them back to null
  after. Every root call of every program paid it. Then `step`'s own code,
  `main`'s, `memmove` (the list of 1,000 records grown by `realloc`, 12%)
  and freeing the old lists (9%).
- `lists`: 70% in `sort`, which made `Value`s of the 2 million integers,
  sorted pairs of them, and made the result typed again.
- `collatz`: 99% in `steps_of`'s loop, not in the calls: `x mod 2` and
  `x div 2` as a full division rounded down (a dozen instructions), and
  each `+ 1` checked by `adds; cset; tst; b.ne`.
- `descend`: making and freeing small blocks about 40% (`free_block_in`,
  `reuse::give`, `alloc_block`, `k_free`, and 9% in `_tlv_get_addr`, the
  lookup of the thread's arena, done for each block made and each freed).

**What was built.**

- **A lighter calling convention.** A flow's code is now `value f(ctx,
  env, depth, out, args...)`. The values given come in machine registers,
  by their type alone, so a caller compiled apart from its callee agrees
  with it (`codegen::passes`): a word for a value of one word or one byte;
  the words of a text or a record kept in place of up to 80 bytes (§6.18);
  the address of anything else, which the callee copies. Past 16 words of
  arguments, the rest go by address, and past 16 inputs through an array
  of addresses. What a flow gives comes back in a register when it is a
  word or a byte, else is written through `out`. The depth of flows
  running each other is an argument: a flow compares it with the limit
  (the same limit, at the same depth, with the same message) and gives
  one more to the flows it runs; it is written to the runtime only before
  the typed engine runs an instruction (`k_slow`), and the runtime's is
  put back when the code returns. A failure is told in the context
  (`Ctx::failed`), which each caller tests after a call before it unwinds
  as before. A flow that is not compiled is called the same way, through
  a kernel function for its number of words (`INTERP`, 0 to 16), which
  writes the values into a frame and runs it on the typed engine (or the
  dynamic one); the typed engine calls compiled code by reading the
  inputs out of the frame it made (`take_inputs`, `call_code`).
- **Each flow makes its own frame, or none.** The frame is a bump of the
  stack's top in the flow's own code, its size a constant there. The
  stack's chunks are aligned to a megabyte and a whole number of them
  long, and a frame never crosses a megabyte (one that would is made at
  the start of the next chunk, `k_frame`), so whether it fits needs no
  end to compare with, and letting it go is one store of the top. The
  stack's first chunk is made once, before the first compiled code runs
  (the bug above). A flow all of whose registers are held in machine
  registers is first compiled without a frame; when its code asks for one
  even so (an instruction run by the typed engine, an unwind that drops
  a value held in memory), it is compiled again with one. `fib` and
  `steps_of` have none. An input given in words is held by the rule of
  the other registers (§6.18 left an input never written in the frame,
  where its caller wrote it; there is no such place any more).
- **Small blocks made and freed in generated code.** The context carries
  the thread's arena (§6.17), found once per run instead of once per
  block. A block of up to 128 bytes is taken from the head of the arena's
  list of its size in generated code (zeroed store by store) and, when its
  last count goes, a boxed record of up to six pointers has them dropped
  there and is put back first on that list while it holds fewer than 64;
  the kernel does the rest, as before. Debug builds tell the kernel of
  each block so made or freed (`k_track`), so that blocks are still
  counted.
- **Arithmetic with constants.** `div` and `rem` by a constant above zero
  need no check (not zero, not -1): by a power of two, a shift or a mask,
  which round down already; by another, a division by the constant (which
  Cranelift makes a multiplication) and the fix rounding down by a
  `select`. `x + c`, `c + x` and `x - c` are checked by comparing the
  result with `x` (a compare and branch the machine fuses) rather than
  by the overflow flag.
- **`sort` of integers and texts typed.** A list of integers or texts is
  sorted in place in a new block, without `Value`s, by value and by bytes
  as before: those orders are total, so a sort that is not stable gives
  the same list.

Each step measured alone (best of 3, wall time of the process, alternated
with the step before; a shared machine):

| Step | `fib` | `collatz` | `records` | `descend` | `lists` |
|---|---|---|---|---|---|
| before | 96 | 544 | 189 | 94 | 245 |
| the stack's first chunk made once; typed `sort`; constants in arithmetic | 97 | 257 | 170 | 94 | 58 |
| values and depth in registers, frames made by the callee or none | 59 | 238 | 108 | 91 | 58 |
| blocks from the arena in generated code (records of up to 2 pointers) | 58 | — | 107 | 75 | — |
| the same, up to 6 pointers | — | — | — | 57 | — |

**Tried and dropped.**

- Both sides of a short branch computed and the registers chosen with
  `select` (`if x mod 2 is 0: ... else: ...` in `collatz`), each side's
  failure checked by one branch back to the blocks as they were: 238 →
  300 ms. The branch is mostly predicted, and the overflow checks of the
  side not taken lengthen the chain from one `x` to the next. Removed.
- Cranelift at `speed` for every flow: `fib`, `collatz`, `records` and
  `descend` the same within the noise (the gain is in what the code does,
  not how it is scheduled).
- Merging two `with`s on one record: not built. Since §6.18 a record kept
  in place of up to 80 bytes is held in machine words, so `r17 = r0 with
  vx; r18 = r17 with bounces` is register moves Cranelift removes; the
  machine code of `step` copies nothing between them.
- Returning a record of several words in registers: Cranelift returns at
  most two words without an implicit pointer on every target prom builds
  for (and the C ABI of Windows differs again); `step`'s 48 bytes stay
  written through `out`.

**What is left.** `records` (7.8x): `step`'s and `main`'s own code (40% and
34% of the samples), growing the lists (`memmove` of `realloc`, 12%: their
room doubles, but the allocator moves blocks of this size) and freeing the
old lists (9%: each record's `extra` word looked at). `descend` (4.4x):
the flows' own code now, building the cursor's lists 21%. `fib` (2.7x):
Cranelift's code at `none` still moves values between registers around
each call, and each `+`/`-` of two values checks the overflow flag in
four instructions. `collatz` (1.8x): the loop's checks (`3 * x + 1` too
large, the loop's count of turns) against Rust's unchecked loop.

**Risks.** Every compiled flow, and the typed engine calling compiled
code, depends on caller and callee agreeing on `codegen::passes`: it
depends on the inputs' types and layouts only, both in the code's
fingerprint (now including each callee's input types and what it gives,
`typed-native flow 3`) and in the cache's key. Rust calls generated code
through function pointers transmuted by arity (`call_code`, `INTERP`), up
to 16 words of arguments, all `u64` in the C ABI of the target. The depth
held in a register is written to the runtime only before `k_slow`: a new
kernel function that runs flows must write it first. The arena's lists
are written by generated code at the offsets of `reuse::Cache` (now
`repr(C)`); a list may hold a few more blocks than 64 (one freed while
its fields were dropped), which only delays handing them to the pool.
Compiling is not slower (the 328 selfhost flows: 69.1 → 66.5 ms, best of
8). The cache's format is unchanged (`prom-cache 5`): the code changed,
and its entries are keyed by the build of prom and the fingerprints
above. The machine code itself cannot run under Miri (§6.2.1).

**Tested.** `tests/fixtures/offline/calls.prom` (new): `div` and `rem` by
constants on numbers below zero, `+` and `-` of constants at both ends of
the integers, a flow of 18 inputs of every kind (past the registers and
past the 16 words), records given and given back with `with`, yes/no
given back, recursion past the depth limit with a list held at each level,
`sort` of integers and texts (not ASCII, longer than a word, equal);
`tvm::tests::miri_flows_run_typed` gains `sort`, and
`tnative::tests::frames_never_cross_a_megabyte` the frame stack, both
under Miri (Stacked and Tree Borrows), with the arena's tests
(`typed::`, `PROM_BLOCK_CACHE=1`). The whole suite; `tests/engines.rs`,
`tests/selfhost.rs`, `tests/selfhost_parser.rs` and the typed VM's tests
built for x86_64 and run under Rosetta, with `scripts/native-smoke.sh`
and `scripts/bench.py`'s checksums on `native` and `vm` there;
`scripts/bench.py` on all five engines (every checksum Rust's);
`--selfhost=compare`, `check` and `test --offline`, `native` and `vm`,
cold, warm and `--no-cache`, on every example and `selfhost/`, and on the
53 `.prom` files with characters not ASCII (both engines, `--no-cache`,
all `same:`); `tests/selfhost_parser.rs` on 3,000 broken inputs for two
seeds; `scripts/bench-selfhost.py --threshold 1.5` (0.28 of the
baseline).

**Measured** (Apple M1 Max, release build, `origin/main` at 5deb0fd and
this branch, `scripts/bench.py --engines native,vm --runs 5` run twice
each, alternated, best of the ten runs; the machine was shared, its load
average 4-11, so only bests are compared; ms, and the ratio to Rust):

| program | Rust | `native` before | `native` after | `vm` before | `vm` after |
|---|---|---|---|---|---|
| startup | 3.1 | 6.1 (2.0x) | 6.2 (2.0x) | 6.2 (2.0x) | 5.7 (1.8x) |
| loops | 91.0 | 199.8 (2.2x) | 119.3 (1.3x) | 1,519.5 (16.7x) | 1,511.4 (16.6x) |
| collatz | 136.4 | 548.7 (4.0x) | 246.6 (1.8x) | 5,187.5 (38.0x) | 5,186.7 (38.0x) |
| fib | 20.7 | 93.1 (4.5x) | 55.8 (2.7x) | 425.1 (20.6x) | 428.4 (20.7x) |
| lists | 53.3 | 241.6 (4.5x) | 55.0 (1.0x) | 553.8 (10.4x) | 374.0 (7.0x) |
| records | 13.4 | 185.2 (13.8x) | 104.8 (7.8x) | 1,135.7 (84.8x) | 1,119.4 (83.6x) |
| tables | 256.2 | 277.1 (1.1x) | 274.8 (1.1x) | 484.8 (1.9x) | 486.1 (1.9x) |
| text | 106.4 | 440.3 (4.1x) | 433.9 (4.1x) | 810.4 (7.6x) | 806.8 (7.6x) |
| choices | 45.4 | 132.0 (2.9x) | 123.2 (2.7x) | 853.5 (18.8x) | 845.3 (18.6x) |
| scan | 73.4 | 80.3 (1.1x) | 69.1 (0.9x) | 437.9 (6.0x) | 434.5 (5.9x) |
| descend | 12.1 | 90.6 (7.5x) | 53.2 (4.4x) | 447.9 (36.9x) | 441.5 (36.4x) |
| names | 167.2 | 264.2 (1.6x) | 262.0 (1.6x) | 474.0 (2.8x) | 470.8 (2.8x) |

| `prom check --selfhost selfhost` (best of 21, alternated) | before | after |
|---|---|---|
| `--no-cache`, user cache filled, `native` | 30.1 ms (29.8) | 28.5 ms (28.5) |
| warm, `native` | 20.1 ms (19.7) | 19.1 ms (19.3) |
| `--no-cache`, no user cache (compiles), `native` | 116.6 ms | 114.6 ms |
| `--no-cache`, `vm` | 96.5 ms | 95.6 ms |
| compiling the 328 selfhost flows (best of 8) | 69.1 ms | 66.5 ms |

`vm` changes only where `sort` is typed (`lists` 554 → 374 ms); `scan`
on `native` is now under Rust's time (its blocks come from the arena,
Rust's from `malloc`). No row is slower beyond the noise.

### 6.21. Texts built in place, and lists and calls that cost less, as built (T21, PROM-79)

T21 goes on from §6.20 on the rows of `scripts/bench.py` furthest from
Rust on `native`: `text` 4.1x, `records` 8.0x, `descend` 4.4x, `choices`
2.7x, `fib` 2.7x (measured again before starting, below). The
code is in `src/runtime/tir/lower.rs` (lowering), `src/runtime/tvm/
tnative.rs` and `src/runtime/tvm/tnative/codegen.rs` (the code generator
and its kernel), `src/runtime/tvm/kernel.rs`, `src/typed/mem.rs` (blocks
and drops) and `src/value/text.rs`.

**Profiled first** (`samply` at 4,000 to 8,000 samples a second,
`PROM_PERF_MAP=1`, the flows' code written out with `PROM_NATIVE_DUMP` and
disassembled with each instruction's samples; a flow added after the one
looked at, so that its end is known and it is written out):

- `text` (430 ms): 44% of the run under `k_slow`, the typed engine's way
  into a kernel function, for `characters`, `integer_of` and `text_of`:
  `characters of doc` made a `Vec` of 12 million `Value`s, then a list of
  as many texts (288 MB), each dropped again (`Text::characters` 9%,
  `t_kernel` itself 13%, the drops 4%); `integer_of` went through the
  general number reader (`number_of` 8%); `text_of` through the typed
  engine (5%). Then `k_concat` 26%: every `a + b` copied `a`'s string,
  though `set line to line + "," + ...` lets go of `a` at once (the
  ownership pass drops it on the next instruction), so a line of ten
  numbers was copied twenty times, each into a new string.
- `records` (105 ms): `main`'s and `step`'s code 72%, `memmove` 12% and
  `mach_absolute_time` 3%, both under `realloc` growing the lists of
  1,000 records each round (48 KB, past the arena: the allocator moves
  them, and gives its memory back lazily), freeing the old lists 9% (each
  record's `extra` word looked at through the general drop). `step`, whose
  values all fit in machine registers, made a frame of 544 bytes on every
  call only because its unwinds, which drop the record it was given,
  write it there.
- `choices` (125 ms): `main` 50%; making the 3.75 million blocks of the
  options with fields 16% (most of it the first touch of the arena's new
  chunks), freeing them at the end 23% (`free_block_in`, `drop_ptrs`,
  `reuse::give` for each); `record dot { }`, an option without fields,
  through the typed engine 7%; each item of the list walked counted once
  more and dropped again, because a `when` without `otherwise` hands the
  subject it shows, when nothing matches, to the failure.
- `descend` (53 ms): the flows' own code, spread over `primary`, `sum`,
  `product` and `make_cursor` (adding to the cursor's lists); nothing
  stands out.
- `fib` (56 ms): all of it in `fib`'s code; the samples sit on the three
  loads that find the callee's code through the `Env`s, and on the
  prologue's and epilogue's pairs of registers saved and restored.

**What was built.**

- **The characters of a text walked without their list** (lowering).
  `for each c in characters of t`, `t` a text, is now a loop over `k` from
  1 to `length of t`, `c` being `characters k to k of t`, on a copy of `t` taken
  before the loop (the body may set the variable): the same characters in
  the same order, and no list. `part` of one character of an ASCII text is
  made in generated code (§6.17); of another, the kernel reads the
  string's index of its characters, made once. The selfhost lexer walks
  its lines so (`selfhost/lexer.prom`).
- **Texts appended to in place.** A concatenation whose next instruction
  drops its left operand (`a + b` where `a` dies there: `set line to line
  + ","`, the first part of `a + b + c`) hands that text to the kernel
  (`K::ConcatTake`), which appends to its string in place when nothing
  else holds it and it covers the whole string (`Text::push_str`, as a
  `String` grows), and the drop is left out. When `b` is a view of that
  same string (it may move as it grows) its bytes are copied first
  (`Text::concat_taken`).
- **`integer_of` and `text_of` straight to the kernel.** From generated
  code, `integer_of` of a text and `text_of` of an integer call their own
  kernel functions (`K::IntegerOf`, `K::TextOfInt`), not the typed engine;
  `integer_of` reads a sign and at most 18 digits itself (such a number
  always fits), anything else as `number_of` does; `text_of` writes the
  digits of a number of up to 14 characters into the text kept in place.
- **Frames made only on the paths that need them.** A flow all of whose
  values fit in machine registers but whose unwinds (or whose failure
  before it starts, too deep) write a value to a frame to drop it is now
  compiled without a frame: such a cold path makes one for itself, a bump
  of the stack's top as at the start of a flow, and lets it go before it
  returns the failure. A flow that needs a frame anywhere else is compiled
  with one as before. `step` of `records` now has none.
- **A list's last block kept for the next that grows** (`typed::mem::
  spare`). Each thread keeps one block of a size the arena does not make
  (more than 64 words) and of at most 1 MiB when it is freed rather than
  giving it back to the allocator: the largest freed so far (a smaller one
  freed later goes back, and the one replaced by a larger one too). A list
  held once that must grow takes it when it is at least what the list
  asks, at most four times as much, and holds a whole number of its items:
  its items are copied once and its room is the block's. So a list made
  again each round (`set next to []`, `add ... to next`, `set bodies to
  next`) gets the last round's block when it has grown to a quarter of it,
  rather than being moved by `realloc` each time it doubles. The bound on
  memory is the same as for a list that doubles: no list holds more than
  four times what it asked for, and a thread keeps one such block.
  `PROM_BLOCK_CACHE=0` (and Miri, unless `PROM_BLOCK_CACHE=1`) turns it
  off with the arena.
- **Lists of records and of blocks freed with their type looked at
  once.** Dropping the items of a list whose only pointer is a record's
  `extra` word reads that word and goes no further when it is null; a list
  of boxed records or choices with fields finds the items' layout once,
  not for each item, and the fields of a freed option are dropped inline.
- **Options without fields made in generated code.** `shape.dot`, of a
  choice with fields, is the block the layouts keep for it (never
  counted), from a kernel function (`K::OptionBlock`), not the typed
  engine.
- **The subject a `when` shows when nothing matches is given a copy**
  (lowering). `no_match` hands the value it shows to the failure; it is
  now given a copy made on that way out alone, so that the subject is
  only read where an option matches. An item of a list walked by such a
  `when` (`for each s in shapes: when s is circle: ...`) is then borrowed:
  not counted once more and dropped on every turn.
- The native code's fingerprint is `typed-native flow 4`.

Each step measured alone (best of 7 to 9, wall time of the process,
alternated with the step before; a shared machine, so only large steps
are told apart):

| Step | `text` | `records` | `choices` | `tables` | `names` |
|---|---|---|---|---|---|
| before | 431 | 105 | 125 | 276 | 266 |
| characters walked without their list | 330 | — | — | — | — |
| texts appended to in place | 220 | — | — | — | — |
| `integer_of`, `text_of` to the kernel | 180 | — | — | 243 | 228 |
| frames only on the paths that need them | — | 98 | — | — | — |
| options without fields; options freed inline | — | — | 121 | — | — |
| a list's last block kept | 183 | 83 | 118 | — | — |
| lists of records and blocks freed by their type | — | 78 | 115 | — | — |
| the subject of `when` given a copy | — | — | 107 | — | — |

**Tried and dropped.**

- A flow that runs itself called directly (`bl` to its own start, the
  relocation resolved when the flow is compiled) and given its own `Env`,
  instead of three loads through the `Env`s: `fib` 55.5 → 55.3 ms, within
  the noise. What `fib` waits on is the prologue's and epilogue's saves of
  five registers (Cranelift writes the stack pointer back with each pair)
  and the check of the context's failure after each call. Removed: not
  worth a relocation to resolve by hand.
- `+` and `-` of two values checked without the overflow flag's `cset`
  and `tst`: Cranelift fuses a branch on the flag of `uadd_overflow` but
  not of `sadd_overflow`, and the other forms of the check (`eor`, `eor`,
  `and`, a branch on the sign) are as long. Not built.

**What is left.** `records` (5.9x): `main`'s and `step`'s own code,
90% of the run now: a record of five integers and its `extra` word is
six words, given in two registers past the eight of the calling
convention and returned through memory; closed records (§4.8, no `extra`
word for a type no wider record reaches) would take a word and a check
from each, but need a whole-program analysis before layouts are made.
`descend` (4.3x): the flows' code, a `parsed` boxed and freed per call and
frames of more than a kilobyte. `choices` (2.3x): the blocks of the
options with fields, made (the first touch of new chunks) and freed one by
one; Rust keeps its enum in the vector itself. Choices with fields kept in
place in lists would close most of it, a change of layout. `fib` (2.7x):
the calling convention's saved registers (above).

**Risks.** The concatenation in place depends on the drop of its left
operand being the very next instruction, which the ownership pass emits
for a value that dies there; a view of the same string as the right
operand is copied first. The spare block is never shared between threads
and goes back to the allocator when its thread ends; it is at most 1 MiB,
and a list takes it only when it asks for at least a quarter of it. The
cold paths' frames are let go before the flow returns its failure, as the
flow's own frame is. The cache's format is unchanged (`prom-cache 5`):
the kept programs (their TIR) and the machine code change, keyed by the
build of prom and the fingerprints above.

**Tested.** `tests/fixtures/offline/building.prom` (new): the characters
of texts kept in place, longer, not ASCII and empty, the text set in the
loop; texts appended to themselves and to views of themselves, and
constants; `integer_of` and `text_of` at the edges (18 and 19 digits, the
largest and least integers, `-0`, `007`, `1_000`, signs and spaces,
digits not ASCII) and numbers of 14 and 15 characters; options without
fields among others; lists of records with long texts let go and made
again; flows that fail, and fail too deep, holding a record (their frames
made on the way out); on every engine (`tests/engines.rs`). Unit tests:
`Text::concat_taken` against `push_str` (held once, held twice, a view of
the same string), `Text::of_int` against `Display`, `integer_of`'s quick
way against `number_of`, and `typed::tests::a_list_let_go_is_taken_by_the_next_that_grows`;
`typed::`, the texts' tests and `tvm::tests::miri*` under Miri, Stacked and
Tree Borrows, with `PROM_BLOCK_CACHE=1` and without. The kept TIR dump
(`tests/fixtures/typed/tir.dump`) gains the copy a `when` shows. The whole
suite; `tests/engines.rs`, `tests/selfhost.rs`, `tests/selfhost_parser.rs`
and the typed engine's tests built for x86_64 and run under Rosetta, with
`scripts/native-smoke.sh` and `scripts/bench.py`'s checksums on `native`
and `vm` there; `scripts/bench.py` on all five engines (every checksum
Rust's); `--selfhost=compare`, `check` and `test --offline`, `native` and
`vm`, cold, warm and `--no-cache`, on every example and `selfhost/` (120
runs), and on the 54 `.prom` files with characters not ASCII (both
engines, `--no-cache`, all `same:`); `tests/selfhost_parser.rs` on 3,000
broken inputs for two seeds; `scripts/bench-selfhost.py --threshold 1.5`
(0.28 of the baseline).

**Measured** (Apple M1 Max, release build, `origin/main` at dea88f2 and
this branch, `scripts/bench.py --engines native,vm --runs 5` run twice
each, alternated, best of the ten runs; the machine was shared, its load
average 3-6, so only bests are compared; ms, and the ratio to Rust):

| program | Rust | `native` before | `native` after | `vm` before | `vm` after |
|---|---|---|---|---|---|
| startup | 3.1 | 6.2 (2.0x) | 6.2 (2.0x) | 5.6 (1.8x) | 6.0 (1.9x) |
| loops | 91.0 | 118.1 (1.3x) | 119.8 (1.3x) | 1,518.0 (16.7x) | 1,524.0 (16.7x) |
| collatz | 134.6 | 242.4 (1.8x) | 246.7 (1.8x) | 5,159.2 (38.3x) | 5,195.4 (38.6x) |
| fib | 20.6 | 55.9 (2.7x) | 55.6 (2.7x) | 429.0 (20.8x) | 427.0 (20.7x) |
| lists | 53.4 | 55.5 (1.0x) | 54.7 (1.0x) | 374.8 (7.0x) | 377.1 (7.1x) |
| records | 13.3 | 106.8 (8.0x) | 78.5 (5.9x) | 1,127.6 (84.5x) | 1,099.3 (82.4x) |
| tables | 257.3 | 275.8 (1.1x) | 238.5 (0.9x) | 488.5 (1.9x) | 473.6 (1.8x) |
| text | 106.5 | 440.7 (4.1x) | 181.0 (1.7x) | 811.9 (7.6x) | 729.4 (6.8x) |
| choices | 45.6 | 124.2 (2.7x) | 107.0 (2.3x) | 847.5 (18.6x) | 834.3 (18.3x) |
| scan | 74.3 | 69.8 (0.9x) | 70.6 (1.0x) | 438.5 (5.9x) | 437.8 (5.9x) |
| descend | 12.3 | 54.6 (4.4x) | 53.6 (4.3x) | 440.4 (35.7x) | 444.3 (36.0x) |
| names | 167.6 | 264.4 (1.6x) | 226.7 (1.4x) | 473.7 (2.8x) | 463.5 (2.8x) |

`collatz` and `loops` were timed again alone, alternated (best of 11):
245.9 → 246.1 ms and 119.7 → 119.5 ms, the same. `tables` and `names`
gain from the texts appended in place and `text_of` to the kernel (their
keys are `"name_" + ... as text`); `text` on `vm` from the characters
walked without their list (the other steps are native code's). No row is
slower beyond the noise; `descend` and `fib` did not move.

| `prom check --selfhost selfhost` (best of 21, alternated) | before | after |
|---|---|---|
| `--no-cache`, user cache filled, `native` | 28.4 ms | 27.8 ms |
| warm, `native` | 19.5 ms | 18.9 ms |
| `--no-cache`, no user cache (compiles), `native` | 117.9 ms | 115.0 ms |
| `--no-cache`, `vm` | 96.3 ms | 95.6 ms |
| `prom check --no-cache selfhost` (the Rust front end) | 16.9 ms | 17.0 ms |
| compiling the 328 selfhost flows (best of 8, three series) | 83.0, 83.6, 81.3 ms | 89.3, 80.1, 81.3 ms |

The check is 0.6 ms (2-3%) faster with `--no-cache` and warm (the lexer
walks its lines' characters without their lists); compiling is the same
within the noise.

### 6.22. The typed virtual machine faster, as built (T23, PROM-81)

T23 takes the typed virtual machine (`PROM_ENGINE=vm`, §6.6), which runs
the browser playground (WebAssembly, no native code) and every platform
without native code. Before it, `scripts/bench.py` had it 6-83 times
slower than Rust, and slower than the dynamic virtual machine (`vm-dyn`)
on integer loops (`loops` 1,543 against 1,337 ms, `collatz` 5,316 against
4,920). The code is in `src/runtime/tvm.rs` (the loop, `t_exec`) and
`src/runtime/tvm/ops.rs` (the operations made of each flow's TIR); TIR,
layouts and native code are unchanged.

**Profiled first** (`samply` at 4,000 to 10,000 samples a second, each
instruction of the loop given its samples; the processor's cycles and
instructions retired of each run with `/usr/bin/time -l`; and, with a
counter added for the purpose and not kept, how many operations of each
kind and of each pair each benchmark runs):

- `loops` (25 million rounds, 42.5 million operations at a tenth of the
  size): half of the run outside the loop, in `t_inst` and `div_rem`:
  `div` and `rem` were not operations of their own, so each went through
  the general instruction runner, made a `Value` of its result and read it
  back. A quarter of the operations were constants written to registers
  each round only to be read by the next operation (`imul x, 1103515245`).
  The same in `collatz` (18% of its operations), `lists`, `choices` and
  `scan`.
- In every benchmark, about a fifth to a third of the loop's samples sit on
  the load of the jump table of the one place the loop dispatches from:
  the processor guessing the next operation wrong. Two more places in the
  loop dispatched through tables of their own, guessed wrong as often: the
  comparison of `BrICmp`/`BrICmpK` (a `match` on the comparison) and every
  copy of a value of a size not known in advance (`ItemAt`, `Index`, the
  values given to a call, `Ret`). A small program of its own (an
  interpreter of random operations) showed the cost on this machine:
  about 1.6 ns an operation while the sequence of operations is short
  enough to be learnt, 8 ns once it is not; two or four places to
  dispatch from instead of one (the loop unrolled) changed nothing, so
  what is left to do is fewer operations, each doing more.
- A `for each i from a to b` ran three operations each round besides its
  body (`i == b`, `i + 1`, `i <= b`); `with` (`records`: 2 million),
  `add ... to` (1 million), a field of an option checked (`choices`),
  `when` on a choice (`t_switch`, a loop over the cases), `value_or` and
  the other narrowings, and tables (`tables`, `names`) went through
  `t_inst` or `t_switch`.
- `fib`: the cost of a call is mostly its dispatches; `Stack::push` was a
  call of its own (12% of the samples), and `Ret` found the caller's
  register through its code (`OnceLock`) and plan each time.
- `prom check --selfhost --no-cache selfhost`: 15.6 million operations,
  the loop 60% of the samples, a fifth of them on the dispatch; then
  `t_switch_text` and `t_switch` 7%, `t_inst` 5%, `chars_range` (`part`)
  3%, `t_record_plan` 3%. The commonest operations: copies (12%),
  comparisons of texts and integers with their branch (16%), `DropText`,
  `Br`, `Jmp`, `Deep`.

**What was built** (operations of `tvm::ops::Op`, still at most 24 bytes;
each made where `ops::decode` finds its pattern, the rest as before):

- **`div` and `rem`** of integers are operations (`IDiv`, `IRem`: checked,
  failing with today's messages on zero and the least integer by -1), and
  by a constant above zero need no check: by a power of two a shift or a
  mask (`IShrK`, `IAndK`), else a division by the constant (`IDivK`,
  `IRemK`; Euclid's, which rounds down when the divisor is above zero).
  `*` by a constant is `IMulK`, and constants of any size (not only of 32
  bits) are taken into the operation, the constant's own write left out
  when nothing else reads it.
- **The step of a loop over integers** (`ForStep`): the three operations
  of the end of `for each i from a to b` (equal: out; add the step; at
  most: round again) are one, made wherever that test is (the jump to it
  from the end of the body takes its place, §6.6).
- **Comparisons without a branch.** A comparison of integers is read from
  a table of what each comparison holds for less, equal and greater, not a
  `match`; a comparison of integers and a constant of 32 bits is always
  compared as integers (as numbers the order is the same: every integer of
  53 bits or fewer is a number exactly, and a larger one rounds to one of
  53 bits or more, never to the constant). `BrICmp` no longer writes the
  yes/no it branches on (only made when the branch alone reads it). The
  copies of values are tests in turn, a word at a time up to 64 bytes,
  not a table.
- **More operations in the loop**: `with` (`With`, by a plan: the record
  moved, each field written; several `with`s in a row on one record, each
  but the last read only by the next, one plan, so `b with vx: ..,
  bounces: ..` copies the record once), `add ... to` a list with room held
  once (`Push`; else the kernel as before), a field of an option of a
  choice with fields (`Boxed8`/`Boxed24`/`BoxedN` unchecked, `OptField8`
  checked), the drop of a field (`DropField` as the drops of §6.6),
  narrowings told by a word or a byte (`Narrow`), `table[key]` and `table
  has key` (`TableGet`, `TableHas`). An operation that may fail in a way
  only the instruction knows (a checked field of another option, a value
  that is `missing`) runs the instruction itself then, for its message.
- **Switches**: on a choice or a choice with fields whose cases are all
  options, a table of places by option (`SwitchOption`); on a text with
  more than one case, the cases kept in place found by a hash of the
  text's two words (a table twice as large as the cases), or in turn when
  there are four or fewer.
- **Fewer operations**: a test that a value is `missing` or of an option
  and the branch on it are one (`BrWord`, `BrByte`, `BrVariant`), and
  `not` before a branch swaps its places; a copy read once, by an
  operation up to eight operations later in its block, is read in place
  when nothing in between writes either place (and a word or a byte read
  inside a copied value, as `missing` is told), the branches included;
  a jump to a block of at most three operations ending in a jump, a
  branch or a return is replaced by them.
- **Calls**: the frame is a bump of the stack's top against the current
  chunk's end, kept in the stack (`Stack::push` inline, a new chunk out of
  line); the caller's register for the result and its operations are kept
  where it is saved, so `Ret` copies its value there (its offset and size
  in the operation) and goes on with no lookup.
- `PROM_OPS_DUMP=flow,...` prints the operations of the flows named as
  the typed engine first makes them, as `PROM_TIR_DUMP` prints their TIR.

The operations are made when a flow first runs, never kept: the cache's
format is unchanged (`prom-cache 5`).

**Tried and dropped.**

- `x mod k` compared with a constant fused into the branch (`if x mod
  2 is 0`): fewer operations and instructions, but `collatz` took 10%
  more cycles (the processor guessed the operation after the branch wrong
  more often). Removed.
- Several places to dispatch from (the loop unrolled), and LLVM's tail
  duplication of the dispatch asked for with `-tail-dup-indirect-size`:
  the first gave nothing in the program above, the second was not done.
  Threaded code proper needs computed jumps or guaranteed tail calls,
  which Rust has not (and WebAssembly would need its tail calls).
- A text switch of few cases by the hash: `text` took 25% more cycles than with its cases in turn.

**Counted.** Operations run (at a tenth of each size; the selfhost check
whole), before and after: `loops` 42.5 → 22.5 million, `collatz` 97.9 →
69.0, `fib` 7.5 → 7.5 (comparisons, subtractions, calls and returns),
`lists` 8.9 → 6.5, `records` 17.0 → 14.0, `tables` 8.1 → 5.5, `text` 12.8
→ 11.8, `choices` 16.5 → 12.7, `scan` 8.7 → 7.2, `descend` 9.1 → 8.8,
`names` 7.6 → 5.7, the selfhost check 15.6 → 14.3 million. What still goes
through `t_inst` in them: kernel functions on texts and lists, `Lift`,
`TableSet`, `TableRemove`.

**Measured** (Apple M1 Max, release build; `origin/main` at f7ae03e and
this branch, `scripts/bench.py --engines vm,native --runs 5` twice each,
alternated, best of the ten runs; another agent was building and
benchmarking on the machine, load average 6-8, so only bests are
compared; ms, and the ratio to Rust):

| program | Rust | `vm` before | `vm` after | change | `native` before | `native` after |
|---|---|---|---|---|---|---|
| startup | 3.1 | 5.8 (1.9x) | 5.7 (1.8x) | -2% | 6.4 (2.1x) | 6.6 (2.1x) |
| loops | 92.3 | 1,542.5 (16.7x) | 420.1 (4.6x) | -73% | 123.0 (1.3x) | 121.4 (1.3x) |
| collatz | 138.2 | ~5,315.5 (38.5x) | 3,065.8 (22.2x) | -42% | 250.9 (1.8x) | 253.2 (1.8x) |
| fib | 21.4 | 429.7 (20.1x) | 415.5 (19.4x) | -3% | 56.1 (2.6x) | 57.7 (2.7x) |
| lists | 56.2 | 381.6 (6.8x) | 237.2 (4.2x) | -38% | 55.5 (1.0x) | 56.8 (1.0x) |
| records | 13.5 | 1,118.1 (82.7x) | 750.0 (55.5x) | -33% | 79.7 (5.9x) | 80.2 (5.9x) |
| tables | 263.9 | 486.5 (1.8x) | 360.7 (1.4x) | -26% | 244.4 (0.9x) | 249.3 (0.9x) |
| text | 108.4 | 736.4 (6.8x) | 644.0 (5.9x) | -13% | 184.9 (1.7x) | 187.0 (1.7x) |
| choices | 46.6 | 837.8 (18.0x) | 454.0 (9.7x) | -46% | 107.3 (2.3x) | 110.5 (2.4x) |
| scan | 74.8 | 446.8 (6.0x) | 329.0 (4.4x) | -26% | 71.0 (0.9x) | 73.3 (1.0x) |
| descend | 12.5 | 446.2 (35.6x) | 394.5 (31.5x) | -12% | 54.8 (4.4x) | 55.5 (4.4x) |
| names | 169.0 | 469.9 (2.8x) | 374.9 (2.2x) | -20% | 228.8 (1.4x) | 234.1 (1.4x) |
| selfhost check | 17.4 | 97.5 (5.6x) | 85.8 (4.9x) | -12% | 28.2 (1.6x) | 28.5 (1.6x) |

`prom check --selfhost selfhost` on `vm` (best of 21, alternated):
`--no-cache` 99.6 → 85.3 ms, warm 33.6 → 29.4 ms. The `native` column
does not use these operations (its code is unchanged); its bests are 1-3%
slower here, which this loaded machine does not tell from noise.
The typed VM is now faster than the dynamic one on every program
(`loops` 420 against 1,378 ms, `collatz` 3,066 against 5,009).

**What is left.** The dispatch: on code whose sequence of operations the
processor cannot learn (the selfhost check, recursion, branches on data)
an operation costs about 20 cycles whatever it does, so what remains is
operations that do more (a record's fields read and compared at once,
calls with their arguments) or, where there is a code generator, native
code. `fib` (19x) is its calls and returns, `records` (55x) its calls and
48-byte records copied in and out of frames, `descend` (32x) the blocks of
its results made and freed, `collatz` (22x) its branch on data.

**WebAssembly.** `cargo build -p prom-playground --target
wasm32-unknown-unknown --release`: 2,907,097 → 2,933,912 bytes (+0.9%);
with the playground's `wasm` profile 2,686,541 → 2,705,294 bytes (+0.7%).

**Risks.** The new operations repeat what `t_inst` does for the same
instructions; each is taken both ways by the tests below, against the
dynamic virtual machine. `IDivK` and `IRemK` tell the compiler their
constant is above zero (`assert_unchecked`): `ops::decode` makes no other.
Forwarding a copy past other operations relies on the list of operations
whose writes are known (`ops::writes`); any other stops it. Jumps
replaced by the blocks they go to keep each operation's unwind, so a
failure in a copy unwinds as the original does.

**Tested.** `runtime::tvm::tests` gains a flow `superops` (`div` and `rem`
by constants, powers of two and not, of negative integers and at the
edges, `*` by a constant past the integers, `0 - i`, switches on a choice
and a choice with fields, a checked and an unchecked field of an option,
`missing` told by a text's word, `not` before a branch, two `with`s on one
record), run on generated values and by hand at its edges against the
dynamic virtual machine, and under Miri; and edges of `rem` by zero and
the least integer by -1. The whole suite (`cargo build -p prom-rt
--release && cargo test --workspace`); `tvm::tests::miri` under Miri
(Stacked and Tree Borrows, and with `-Zmiri-strict-provenance`) and
`typed::` under Miri (Stacked and Tree Borrows); `scripts/bench.py` on all
five engines (every checksum Rust's); `--selfhost=compare`, `check` and
`test --offline`, `native` and `vm`, cold, warm and `--no-cache`, on every
example and `selfhost/` (120 runs, the same output on both engines); the
55 `.prom` files with characters not ASCII (both engines, `--no-cache`,
all `same:`); `tests/selfhost_parser.rs` on 3,000 broken inputs for two
seeds, on `native` and on `vm`; `scripts/native-smoke.sh`;
`scripts/bench-selfhost.py --threshold 1.5` (0.28 of the baseline);
clippy by default, without default features and for the playground in
WebAssembly.

### 6.23. Flows in place in loops, and blocks made and freed for less, as built (T22, PROM-80)

T22 takes the rows of `scripts/bench.py` that §6.21 left furthest from
Rust on `native` and tied to layouts: `records` 5.9x, `descend` 4.3x,
`fib` 2.7x, `choices` 2.3x. The code is in `src/runtime/tir/inline.rs`
(flows put in place), `src/runtime/tvm/tnative/codegen.rs` (native code)
and `src/typed/mem.rs` (the arena and drops). Layouts, TIR instructions and
the typed engine's operations (§6.22) are unchanged.

**Profiled first** (`samply` at 8,000 samples a second, `PROM_PERF_MAP=1`,
each flow's code written out with `PROM_NATIVE_DUMP`, disassembled and each
instruction given its samples):

- `records`: `main` 53% and `step` 32% of the samples, then freeing the old
  lists 5% and `memmove` 3%. `step` is 41 TIR instructions with `with`, so
  it was never put in place (§4.8: at most 24, and no `with`): every one of
  the 10 million calls passed the six words of a `body` (two of them on the
  machine stack, past the registers of the calling convention), wrote the
  six back through `out`, and saved and restored five pairs of registers;
  `main` wrote the record to its frame for the call and read it back. A
  register only ever written by `0` was held across the loop and spilled.
- `choices`: `main` 52%; then making the 3.75 million blocks of the
  options with fields 22% (`k_new_block`, `alloc_block_in`, `take_new`:
  every block is alive at once, so the arena's lists are empty and each
  block went through the kernel to be carved from the chunk) and freeing
  them at the end 22% (`free_block_of` for each, a function saving six
  pairs of registers, finding the option, then `reuse::give`).
- `descend`: `primary` 28%, `sum` 24%, `product` 23%, `make_cursor` 21%,
  nothing else above 3%. `make_cursor` writes 2.75 million texts of 24
  bytes (Rust's codes are a one-byte enum). The parse is spread thin: each
  call saves six pairs of registers and makes a frame of 1.2 KB with a bump
  of the stack (about ten instructions), each `parsed` (12 words) was
  zeroed word by word and then every field written again, the `errors` list
  is counted up and down for every `spot` made, and `peek`'s `at >
  cur.size` compares as numbers (two conversions to `f64`, §3.10: the
  integers are not known to be small).
- `fib`: all of it in `fib`'s code, as §6.21 found.

**What was built.**

- **Flows put in place in loops** (`tir/inline.rs`). A call that is the only
  call left in a loop of its caller (a strongly connected component of its
  blocks, Tarjan's) may now put in place a flow of up to 48 instructions,
  not 24, and a flow that makes records kept in place with `with`. Such a
  `with` makes a new value (machine words, or bytes copied); it never
  changes a block another register holds, which is why §4.8 kept flows
  with `with` out. Elsewhere the rules of §4.8 are unchanged, and the
  loops are looked for only in a flow that runs such a flow. `Deep` still
  fails where the call would: `tests/fixtures/offline/turns.prom` runs the
  loop with `step` the thousandth level and one past it. `step` is now part
  of `main`'s loop: the body's fields stay in machine registers, there is
  no call, no frame and nothing written through `out`.
- **Constants not held in registers.** A register written only by one
  integer constant is read as the constant itself, not as a variable held
  across the flow (and spilled). The registers written in place (a `repeat
  while`'s count of rounds, `Tick`; a list or table changed in place),
  whose writes `defs_uses` does not count, are never taken for constants.
- **`add`'s check in two branches.** "Held once" and "room left" are two
  compares, each fused with its branch, not two `cset`, an `and` and a
  test.
- **Blocks carved in native code.** When the arena's list of a size is
  empty, native code carves the block from the room left in the thread's
  chunk (`bump` to `end`, at offsets of `reuse::Cache` given to the code
  generator), zeroed already since it was never handed out; only when the
  chunk is used up does it go to the kernel. The arena's bound is
  unchanged: carving takes from the chunk, never from a list, and freeing
  is as before. The count of blocks carved (`CARVED`), which only the
  arena's tests read and which run no native code, does not see these.
- **Records written once.** A boxed record or an option with fields made in
  native code takes its block without zeroing it, and writes each word of
  the body once: the words its fields cover whole only with the fields, the
  others (padding, `missing`, the bits of fields left out, the `extra`
  word) with their bytes first; the option's number last. A block from the
  arena's list holds what its last value left: every byte after the count
  is written.
- **Lists of choices freed by option.** Dropping a list of choices with
  fields finds, once for the list, the size of each option's block and
  whether its only pointer is its `extra` word (most often null); each
  item is then freed with its count, a test of that word and the block put
  on the arena's list, not through `free_block_of`. Options holding more
  (texts, lists) and answers outside the list go the general way.
- The native code's fingerprint is `typed-native flow 5`.

Each step measured alone (best of 5 to 9, wall time of the process, each
step's binary against the one before; a shared machine, load average 5-9;
ms):

| Step | `records` | `choices` | `descend` | `scan` |
|---|---|---|---|---|
| before | 79.7 | 109.6 | 55.2 | 70.6 |
| flows with `with`, up to 48 instructions, put in place in loops | 48.4 | — | — | 60.2 |
| constants not held; `add`'s check in two branches | 48.1 | — | — | — |
| lists of choices freed by option, blocks carved in native code | — | 79.1 | 52.1 | 56.3 |
| records written once | 48.5 | 79.2 | 51.7 | 55.4 |

**Tried and dropped.**

- Flows with `with`, and flows of up to 48 instructions, put in place
  wherever they run in a loop (not only as the loop's one call): the same
  gains on the benchmarks, but in the selfhost programs it put in place
  flows in the parser's and checker's loops for nothing measurable on a run
  (warm 19.2 → 19.1 ms), while `prom check --selfhost --no-cache selfhost`
  with no user cache (which makes the typed program and compiles it) went
  from 110 to 117 ms; flows with `with` put in place at 24 instructions
  everywhere cost 4 ms of that alone. As built, three calls of the selfhost
  programs are put in place by the new rule.
- `parsed` kept in place (records of up to 80 bytes of fields in place
  rather than 64): `descend` 54.5 ms, unchanged. The 88-byte record is then
  copied through `out` and into frames that grow to 1.6 KB, which costs what
  the block did.
- `give` of the arena forced inline into the loop that frees choices:
  within the noise (81.5 against 79.1 ms). Left as it was.
- **Closed records** (no `extra` word for a type no wider record reaches):
  not built here; built in T35 (§6.35). Its soundness needs every way a value enters a type: a
  `Widen` of a wider record, `FromDyn` of an input or an `ask`'s answer,
  the typed reads of `.prom-cache/selfhost/`, a value from `dyn`. A type
  any of those reach must stay open, and that is most types a real program
  declares (whatever an input or an answer holds may carry fields the type
  does not name). Where it would hold (`records`' `body`), the word costs a
  load and a predicted branch each turn and a sixth store into the list;
  with `step` in place the six words no longer cross a call. The cheap form
  is what is there: the word is null for a value without extra fields, and
  tested before it is counted or dropped.
- **Records given by reference into the caller's frame** (`sret`): what a
  flow gives of more than a word is already written through `out`, the
  caller's frame; the cost was the call, now gone where it mattered.
- **`fib`**: `fib` put in place in itself once, by hand (`if a >= 2: set x
  to fib(a - 1) + fib(a - 2)` for each of its two calls), runs in 36 ms
  instead of 54. Done by the compiler, the calls of the copy put in place
  would run one level deeper than the flow that makes them, so `Deep` and
  every engine's depth of calls would need an offset (a call that adds more
  than one level): a change of the typed engine's calls (§6.22) and of the
  kept programs, not done here. Returning the failure in a second register
  instead of the context, and more words of a record in registers, would
  need Cranelift's `tail` calling convention between flows (it returns up
  to eight words in registers on every target, Windows too) and the
  kernel's entries into flows (`INTERP`, `call_code`) made adapters: a
  change of the calling convention as a whole, left for a ticket of its
  own.
- **Choices with fields kept in place** in list items and record fields
  (a tag word and the largest option, as Rust's enum): not built. It is a
  new kind of layout whose pointers depend on the option (a new `Ptr` read
  by copy, drop, compare, share, `ToDyn`/`FromDyn`, the images of the cache
  and the verifier), new reads of fields and options in TIR, in the typed
  engine (whose fused operations on options §6.22 just made) and in native
  code. Its bound on `choices` now: freeing the blocks is 21% of the run
  (10.7% the loop over the items, 9.2% `give`), making them 1%; the rest is
  the loop itself.

**What is left.** `records` (3.7x): `main`'s loop, about 90 machine
instructions an item against Rust's 20: the overflow checks (`adds`,
`cset`, `tst`, `b.ne` for each `+`, §6.21), registers spilled by
Cranelift's allocator in a loop holding about twenty values, the `extra`
word, and `Deep` on each turn. `descend` (4.3x): the shape of the program
(texts for codes, a state record made and freed per call); calls that
save six pairs of registers and make a 1.2 KB frame on every path. `fib`
(2.7x): above. `choices` (1.8x): freeing the blocks one by one.

**Risks.** A flow put in place in a loop adds up to 48 instructions to its
caller each time, only where it is the loop's one call. Native code carves
from the arena's chunk at the offsets of `reuse::Cache` (`repr(C)`, as the
lists), and relies on the chunk's room being zeroed and never handed out,
which `take_new` and `carve` keep. A record made in native code relies on
every byte of its body being written. The cache's format is unchanged
(`prom-cache 5`): no layout changed; the kept programs (their TIR) and the
machine code change, keyed by the build of prom and the fingerprints
above.

**Tested.** `tests/fixtures/offline/turns.prom` (new) on every engine: a
flow with `with` put in place in a loop and run alone, its records with
extra fields, failing on an overflow inside the loop, at the depth limit
and one level past it; records made again in blocks let go (fields left
out and `missing`, yes/no, padding) printed and compared with records made
anew; 30,000 boxed records and choices alive at once (past a chunk of the
arena); lists of choices with and without texts let go and given back.
The whole suite (in which `tvm::tests` found the count of a `repeat while`
taken for a constant: a loop that never stopped); `typed::` under Miri,
Stacked and Tree Borrows, with `PROM_BLOCK_CACHE=1` and without;
`tests/engines.rs`, `tests/selfhost.rs`, `tests/selfhost_parser.rs` and the
typed engine's tests built for x86_64 and run under Rosetta, with
`scripts/native-smoke.sh` and `scripts/bench.py`'s checksums on `native`
and `vm` there; `scripts/bench.py` on all five engines (every checksum
Rust's); `--selfhost=compare`, `check` and `test --offline`, `native` and
`vm`, cold, warm and `--no-cache`, on every example and `selfhost/` (120
runs), and on the 58 `.prom` files with characters not ASCII (both engines,
`--no-cache`, all `same:`); `tests/selfhost_parser.rs` on 3,000 broken
inputs for two seeds; `scripts/bench-selfhost.py --threshold 1.5` (0.28 of
the baseline); clippy by default, without default features and for the
playground in WebAssembly.

**Measured** (Apple M1 Max, release build; `origin/main` at 71cdaa3, after
T23, and this branch, `scripts/bench.py --engines native,vm --runs 5` twice
each, alternated, best of the ten runs; other agents were building and
benchmarking on the machine, its load average 5-50, so only bests are
compared; ms, and the ratio to Rust):

| program | Rust | `native` before | `native` after | `vm` before | `vm` after |
|---|---|---|---|---|---|
| startup | 3.0 | 6.1 (2.0x) | 6.9 (2.3x) | 5.7 (1.9x) | 6.5 (2.2x) |
| loops | 91.4 | 119.3 (1.3x) | 120.8 (1.3x) | 413.7 (4.5x) | 415.9 (4.6x) |
| collatz | 137.1 | 247.0 (1.8x) | 227.7 (1.7x) | 2,988.2 (21.8x) | 2,997.9 (21.9x) |
| fib | 21.2 | 56.8 (2.7x) | 56.3 (2.7x) | 415.5 (19.6x) | 407.0 (19.2x) |
| lists | 54.9 | 56.5 (1.0x) | 54.8 (1.0x) | 231.7 (4.2x) | 237.6 (4.3x) |
| records | 13.5 | 79.7 (5.9x) | 49.3 (3.7x) | 731.9 (54.2x) | 544.0 (40.3x) |
| tables | 259.9 | 243.6 (0.9x) | 244.9 (0.9x) | 354.5 (1.4x) | 354.5 (1.4x) |
| text | 108.3 | 185.1 (1.7x) | 186.5 (1.7x) | 632.0 (5.8x) | 625.7 (5.8x) |
| choices | 46.5 | 110.5 (2.4x) | 84.6 (1.8x) | 448.0 (9.6x) | 433.4 (9.3x) |
| scan | 73.0 | 79.1 (1.1x) | 60.4 (0.8x) | 324.3 (4.4x) | 271.8 (3.7x) |
| descend | 12.1 | 56.1 (4.6x) | 52.3 (4.3x) | 390.4 (32.3x) | 385.6 (31.9x) |
| names | 169.2 | 229.0 (1.4x) | 229.0 (1.4x) | 365.5 (2.2x) | 366.6 (2.2x) |

`records` and `scan` gain on `vm` too (the flows put in place are TIR);
`collatz` gains on `native` from the constants not held in registers.
`startup` and `lists` were timed again, three series alternated, best of 9
each: `startup` the same (6.6 against 6.9 ms `native`, 6.2 against 6.5
`vm`, within the noise), `lists` on `native` the same and on `vm` 232.7 →
239.2 ms (3%, in every series) though its TIR and the typed engine's code
are unchanged: where the engine's code lands in the binary, as far as this
machine tells. No other row is slower beyond the noise.

| `prom check --selfhost selfhost` (alternated) | before | after |
|---|---|---|
| `--no-cache`, user cache filled, `native` (best of 21) | 28.0 ms | 27.5 ms |
| warm, `native` (best of 21) | 18.8 ms | 18.7 ms |
| `--no-cache`, no user cache (compiles), `native` (best of 12) | 111.6 ms | 113.7 ms |
| `--no-cache`, `vm` (best of 9) | 84.0 ms | 84.5 ms |
| compiling the 328 selfhost flows (best of 9) | 83.0 ms | 86.9 ms |

The check is the same with the caches; without the user cache 1-2% slower
and compiling about 4% (three flows put in place, the loops looked for):
within this machine's noise for each run, but on the same side in each
series.

### 6.24. Flows that run themselves, and frames on the machine's stack, as built (T24, PROM-82)

T24 takes the cost of calls on `native` (Apple M1 Max), where §6.23 left
`fib` 2.7x Rust (56 against 21 ms) and `descend` 4.3x (52 against 12 ms).
The code is in `src/runtime/tir/inline.rs` (flows put in place),
`src/runtime/tir.rs` (`CallInfo::more`, `Inst::Deep`), the typed engine's
calls (`src/runtime/tvm.rs`, `src/runtime/tvm/ops.rs`) and native code
(`src/runtime/tvm/tnative/codegen.rs`).

**Profiled first** (`samply` at 8,000 samples a second, `PROM_PERF_MAP=1`,
each flow's code written out with `PROM_NATIVE_DUMP`, disassembled and each
instruction given its samples; `descend` at ten times its size with
`max_repeat` raised, `fib` at 37):

- `fib`: 98% of the samples in `fib`'s own code, about 45 machine
  instructions a call for 3 of work (a compare, two subtractions and an
  addition, each checked): four pairs of registers saved and restored, the
  depth compared and one added, the callee's code found through three
  loads in a row (`env`, its callees, the callee's `Env`), the failure
  read from the context after each call, `+` checked in four instructions
  (`adds`, `cset`, `tst`, `b.ne`). The samples sit on the entry (the
  pairs saved: about a quarter of them), the loads of the callee's code
  and the failure test after each call. No one part dominates: the call itself
  does.
- `descend`: `primary` 28%, `sum` 24%, `product` 23%, `make_cursor` 20%
  (2.75 million texts of 24 bytes stored into lists, the stores missing the
  cache: the program's shape, Rust's codes are a byte). In the three
  flows of the parse, about a third of their samples sit on their entry
  and exit: six pairs of registers saved and restored, the values given
  read from the machine stack (seven words of arguments past the eight
  registers), and the frame made on the engine's stack (§6.20): the
  stack's top through two dependent loads from the context, compared with
  the megabyte it may cross, stored, and stored back on the way out. The
  frame's size (1,168 bytes for `primary`) costs nothing there: it is a
  constant, and the recursion is a few levels deep.

**What was built.**

- **A small flow that runs itself put in place in itself once**
  (`tir/inline.rs`). After the flows put in place in their callers (§4.8,
  §6.23), a flow that runs no flow but itself, and otherwise fits what
  §4.8 puts in place anywhere (at most 24 instructions, no `with`), gets
  each of its runs of itself replaced by a copy of its own code. The runs
  of itself in those copies stay calls. `fib` does two levels of the
  recursion for each call, and makes about two fifths of its calls
  (1/φ²).
- **Calls and `deep` made below the flow's own level.** A call in such a
  copy is made one level below the flow that holds it: what it runs is two
  levels deeper, and where flows fail too deep must not move. A call now
  says how many levels below its flow's own it is made
  (`CallInfo::more`, 0 for every call lowering makes), and so does `Deep`
  (`Deep { more }`); a flow put in place adds one to each in its copy,
  plus the `more` of the call it replaces. The typed engine checks
  `depth + more` against the limit, runs the callee `1 + more` deeper and
  restores the depth the call saved (`Saved::levels`); native code compares
  `level + more` and gives the callee `level + more` as its depth. This
  also fixes the `deep` of a flow put in place in a flow put in place
  (`leaf` in `middle` in `chain`): it was checked at the level of the
  outer flow, one level too high, so a run one level past the limit
  through it went on on `vm` and `native` and failed on the dynamic
  engines (`tests/fixtures/offline/recursion.prom`, `chain` at 998).
- **Frames on the machine's stack.** A flow's frame of up to 4 KB
  (`codegen::MACHINE_FRAME`) is a slot of its function's own frame,
  allocated with the rest by the moves of the stack pointer the function
  makes anyway: no loads of the engine stack's top, no compare with its
  megabyte, no store on the way in or out. Larger frames are made on the
  engine's stack as before (five of the 328 selfhost flows). With the depth
  limit, a run's native frames take at most 4 MB of the machine stack;
  runs happen on threads of 256 MB (`STACK_BYTES`; 512 MB for the selfhost
  programs). Cranelift touches the stack a page at a time past 4 KB
  (`enable_probestack`, inline), as Windows grows a thread's stack only
  through its guard page.
- **Each flow's code aligned to 64 bytes** (a line of the cache), not the
  4 Cranelift asks for. With frames on the machine stack the flows of the
  bench project got smaller and `collatz`'s `main`, the same bytes, moved
  20 bytes: its loop ran 11% slower (230 → 257 ms). Where a flow's loops
  fall now depends on its own code alone, not on the size of the flows
  loaded before it.
- The native code's fingerprint is `typed-native flow 6`; kept TIR is
  format 3 (calls and `deep` with their `more`) and the cache's entries
  `prom-cache 6`.

As built, two flows of the selfhost programs run themselves and are put in
place in themselves (`hex`, `path_of`).

Each step measured alone (best of 8 to 15, wall time of the process,
alternated with the step before; a shared machine, load average 8-18; ms):

| Step | `fib` | `descend` | `collatz` | `fib` on `vm` |
|---|---|---|---|---|
| before | 56.6 | 53.1 | 229.9 | 407.4 |
| a flow that runs itself put in place in itself | 34.4 | 53.1 | 230.0 | 314.9 |
| frames of up to 4 KB on the machine's stack | 33.8 | 50.7 | 257.3 | — |
| each flow's code aligned to 64 bytes | 34.0 | 51.2 | 230.5 | — |

**Tried and dropped.**

- A flow running itself through its own `Env` (the callee's code found by
  one load, not three): 33.9 → 33.6 ms, within the noise. Removed.
- Cranelift at `speed` for every flow, again: `fib` 34.6 → 49.7 ms,
  `descend` 55 → 60 ms. Not kept.
- **The failure in a register, more words given back in registers, and
  Cranelift's `tail` convention between flows**: not built. What it would
  take out of `fib` is the load of the failure after each call (one of
  about 45 instructions, from a line of the context already in the cache)
  and nothing of `descend`, whose `parsed` is a boxed record (one word,
  given back in a register already). On the other side: generated code
  returns two words where Rust reads one only on the conventions it builds
  for (the first in `x0` or `rax`; Windows x64 gives a 16-byte value back
  through memory to Rust), so the kernel's entries into flows (`INTERP`,
  17 arities) and `call_code` would need adapters made by Cranelift, and
  `tail` on aarch64 gives the arguments from `x2` (two registers fewer
  before the machine stack).
- **Smaller frames** (slots only for the registers that need memory,
  slots of registers whose lifetimes do not meet shared): not built. The
  size of a frame did not show in any profile: it was the making of the
  frame that cost, which frames on the machine stack take out.
- **Fewer registers saved**: Cranelift saves every callee-saved register
  its allocator gives a value live across a call, at the entry, on every
  path (it does not wrap the saves around the paths that need them); the
  flows of the parse hold about a dozen values across their calls.

**What is left.** `fib` (1.6x): each call still saves four pairs of
registers and checks its depth and its failure; Rust's `fib` is turned by
LLVM into one call and a loop. `descend` (4.2x): the program's shape
(texts for codes, a `parsed` block made and freed for each call),
`make_cursor`'s stores, and six pairs of registers saved per call. `records`
(3.6x, unchanged by T24): `main`'s loop (§6.23).

**Risks.** A flow that runs itself grows by its size for each run of itself
(at most 24 instructions each, within the 4,000 of a flow). Every engine
must count the levels of a call made below its flow's own level the same
way: the typed engine's inline calls, `t_call` (on the typed engine, in
native code through `tn_run`, and to the dynamic engine), `Ret` and the
unwind of failing flows, and native code's calls and `Deep`; the depth a
native flow writes for the typed engine before `k_slow` is its own level,
which is right because nothing a flow put in place may hold runs a flow
through `k_slow`. Frames on the machine stack make native code use more of
it: up to 4 KB more a level, 4 MB at the depth limit; a thread with a small
stack that ran native code to the limit would overflow it, and every run
starts on a thread of 256 MB. The cache's format changed (`prom-cache 6`):
entries of earlier versions are misses.

**Tested.** `tests/fixtures/offline/recursion.prom` (new) on every engine:
`fib`; a flow running itself once, a flow running itself twice (deep through
the first run or the second), a flow holding a list at each level and one
failing on an overflow at the bottom, each at the depth limit exactly and
one level past it; flows put in place in a flow put in place in a flow put
in place in itself, at the limit and past it (the bug above, on `vm` and
`native` before); the same traces on every engine. `tvm::tests::miri_flows_run_typed` gains
`deep` and `deep_held` (flows put in place in themselves), under Miri
(Stacked and Tree Borrows): Stacked Borrows then found two `&mut` of the
dynamic virtual machine's register stack taken one after the other at a
call (`vm.rs`, `vm_call`'s frames; reached only by a call the dynamic IR
does not put in place), now one pointer. The whole suite;
`tests/engines.rs`, `tests/selfhost.rs`, `tests/selfhost_parser.rs` and
the typed engine's tests built for x86_64 and run under Rosetta, with
`scripts/native-smoke.sh` and `scripts/bench.py`'s checksums on `native`
and `vm` there; `scripts/bench.py` on all five engines (every checksum
Rust's); `--selfhost=compare`, `check` and `test --offline`, `native` and
`vm`, cold, warm and `--no-cache`, on every example and `selfhost/` (120
runs), and on the 59 `.prom` files with characters not ASCII (both
engines, `--no-cache`, all `same:`); `tests/selfhost_parser.rs` on 3,000
broken inputs for two seeds, on `native` and `vm`;
`scripts/native-smoke.sh`; `scripts/bench-selfhost.py --threshold 1.5`
(0.36 of the baseline); clippy by default, without
default features and for the playground in WebAssembly.

**Measured** (Apple M1 Max, release build; `origin/main` at d7a1bfb, after
T22, and this branch, `scripts/bench.py --engines native,vm --runs 5` twice
each, alternated, best of the ten runs; other agents were building and
testing on the machine, its load average 6-23, so only bests are compared;
ms, and the ratio to Rust):

| program | Rust | `native` before | `native` after | `vm` before | `vm` after |
|---|---|---|---|---|---|
| startup | 3.5 | 6.6 (1.9x) | 7.5 (2.2x) | 6.6 (1.9x) | 7.0 (2.0x) |
| loops | 92.6 | 121.4 (1.3x) | 122.1 (1.3x) | 417.9 (4.5x) | 421.0 (4.5x) |
| collatz | 138.8 | 231.9 (1.7x) | 230.1 (1.7x) | 3,051.6 (22.0x) | 3,006.3 (21.7x) |
| fib | 21.6 | 57.0 (2.6x) | 35.1 (1.6x) | 409.8 (19.0x) | 317.8 (14.7x) |
| lists | 56.0 | 56.4 (1.0x) | 57.1 (1.0x) | 240.3 (4.3x) | 235.5 (4.2x) |
| records | 13.9 | 49.8 (3.6x) | 49.8 (3.6x) | 551.3 (39.7x) | 547.5 (39.4x) |
| tables | 259.9 | 247.9 (1.0x) | 246.4 (0.9x) | 358.6 (1.4x) | 366.6 (1.4x) |
| text | 109.1 | 185.5 (1.7x) | 183.3 (1.7x) | 632.5 (5.8x) | 650.2 (6.0x) |
| choices | 47.5 | 86.4 (1.8x) | 86.5 (1.8x) | 436.0 (9.2x) | 440.6 (9.3x) |
| scan | 75.8 | 64.6 (0.9x) | 63.0 (0.8x) | 277.6 (3.7x) | 277.1 (3.7x) |
| descend | 12.6 | 54.3 (4.3x) | 53.3 (4.2x) | 394.5 (31.4x) | 392.3 (31.2x) |
| names | 170.2 | 232.8 (1.4x) | 232.5 (1.4x) | 372.7 (2.2x) | 370.6 (2.2x) |

`fib` gains on both engines (`vm` too: the flow put in place in itself is
TIR). `descend` gains 2-5% from the frames, within this machine's noise in
the series above (55 → 51 ms when timed alone, best of 15, against the step
before). Timed again, three or four series alternated: `startup` the same
(6.6 against 6.7 ms); `text` on `vm` 2% slower in every series (632 → 647
ms), though it runs no flow from another and its code and the typed
engine's loop are unchanged: where the engine's code lands in the binary,
as §6.23 found for `lists`. No other row is slower beyond the noise.

| `prom check --selfhost selfhost` (alternated, two series) | before | after |
|---|---|---|
| `--no-cache`, user cache filled, `native` (best of 21) | 29.1 ms | 29.0 ms |
| warm, `native` (best of 21) | 20.7 ms | 21.1 ms |
| `--no-cache`, no user cache (compiles), `native` (best of 12) | 189.7 ms | 187.2 ms |
| `--no-cache`, `vm` (best of 9) | 89.1 ms | 89.3 ms |
| compiling the 328 selfhost flows (best of 9) | 106.5 ms | 105.8 ms |

The selfhost check is the same: two of its flows run themselves, and its
time is not in calls of the kind T24 made cheaper; warm, the eight series
of the steps measured apart were all within 19.8 to 20.2 ms. The machine
was busier than for §6.23 (the check without the user cache took 112 ms
there).

### 6.25. Choices with fields in place, and a run that starts sooner, as built (T25, PROM-83)

T25 takes the rows of `scripts/bench.py` that 0.10.0 left furthest from
Rust on `native` (Apple M1 Max): `descend` 4.1x (55.5 against 13.7 ms),
`records` 3.3x (49 against 15), `startup` 2.0x (7.0 against 3.5) and
`choices` 1.8x (86 against 47). The code is in `src/typed/layout.rs` and
`src/typed/mem.rs` (a new layout, and what copying, dropping, comparing
and crossing into `Value` do with it), `src/typed/mem/image.rs` (the
cache's images), the engines (`src/runtime/tir/reference.rs`,
`src/runtime/tvm.rs`, `src/runtime/tvm/ops.rs`,
`src/runtime/tvm/tnative/codegen.rs`), and `src/cli/mod.rs` with
`src/runtime/tvm/tnative.rs` for the start of a run.

**Profiled first** (`samply` at 8,000 to 20,000 samples a second,
`PROM_PERF_MAP=1`, each flow's code written out with `PROM_NATIVE_DUMP`,
disassembled and each instruction given its samples; `startup` over 80
runs of the process):

- `startup`: of the time the process spends working (not waiting for its
  run's thread), making the typed program was 54% (lowering, owning and
  verifying all 14 flows of the bench's project, though one runs: 1.3 ms),
  loading and checking the project 26% (most of it opening files: each of
  the 10 sources and its entry in the cache of trees, about 20 µs an
  open), loading the native code 10%, of which a quarter building
  Cranelift's description of the machine (`cranelift_native` asks the
  kernel for the CPU's features) only to make the cache's key, and zeroing
  the first megabyte of the native engine's stack 2% (a chunk aligned to a
  megabyte is allocated, then written whole by `alloc_zeroed`, each of its
  pages touched).
  **Why it grew** from 6.0 ms (0.9) to 7.0 ms (0.10.0): mostly the
  machine. Built from the commit 0.9's row was measured at (5631c50) and
  run alternated with 0.10.0, best of 60 each: 6.07 against 6.24 ms; on
  the tree interpreter, which runs none of the typed code, 4.83 against
  4.59. The
  0.2 ms that is real is the typed program made each run: its TIR took
  1.15 ms then and 1.3 ms now (the flows put in place in loops and in
  themselves, T22 and T24, look for loops and calls in every flow).
- `choices`: `main` 65% of the run's thread, then freeing the 3.75
  million blocks of the options with fields at the end 14%
  (`drop_variants`, `reuse::give`), the kernel giving the block of `dot`
  for each of its 1.25 million values 2.5% (`k_option_block`: the block
  is the layouts', at an address native code cannot know when it is
  compiled), carving blocks 1.3%; in `main`, the hottest load is the
  option word read through each item's pointer (12% of `main`).
- `records`: `main` 75% (`step` is in it, §6.23), freeing the old list
  each round 8% (`free_block_of`: each item's `extra` word looked at),
  growing `next` 8% (`memmove`, `push_item`: grown nine times a round,
  from 4 items to 1,024). In `main`'s loop (about 70 machine instructions
  an item),
  no single instruction dominates: the loads of the item, the overflow
  checks (four instructions each), a `deep` check of the flow put in place
  read from the frame each turn, and the stores of the six words.
- `descend`: as §6.24 found: the three flows of the parse 71%,
  `make_cursor` 19%, freeing 3%. A third of each parse flow's samples
  are on its entry and exit (six pairs of registers, seven words of
  arguments read from the machine stack); `peek`'s `at > cur.size`
  compares as numbers (two conversions to `f64`); each `parsed` is a block
  made, written (ten words) and freed.

**What was built.**

- **Choices with fields kept in place** (`layout.rs`, `Variant::in_place`).
  A choice with fields whose options hold only integers, numbers and
  yes/no (optional or not), each option's fields at most 48 bytes
  (`VARIANT_IN_PLACE_BYTES`), is kept where it is, as a record in place
  is: in its register, a list's item, a record's field. Its value is the
  option word at 0, as a choice's (`(n << 1) | 1`, or the address of a
  counted block holding the text of an answer outside the list, §3.10),
  the `extra` word at 8, then the option's fields from 16, a field every
  option has at one offset in each, the bits of its optional fields
  right after its fields; every option is the size of the largest. So its
  pointers are the same whatever the option, `Ptr::Choice(0)` and
  `Ptr::Extra(8)`: copying, dropping, sharing between threads, the frames'
  zeroing and the ownership pass need nothing new, and an option without
  fields is its word and zeros (no block the layouts keep). `T, optional`
  of it has a flag byte after it (`Niche::Flag`), as a record in place.
  What T22 feared, pointers that depend on the option (§6.23), is left
  out by the bound: a choice whose options hold texts, lists, records or
  choices stays in a block, as before, which is every choice of the
  selfhost programs.
  What reads the option or the fields does it in place: `Variant::option_at`
  gives the body and the option for the Rust side (the reference
  interpreter, the typed engine's instructions, `ToDyn`, `compare`), and
  `Variant::option_word` the word an option has. On the typed engine
  (§6.22) `is` an option is `IsWord`, the `when` on it the switch of a
  choice's word, a field read with its option known a copy in the frame,
  one read after checking the option `OptFieldIn8`, and a record of it
  made by its plan (`RecordHow::InPlaceVariant`, the body zeroed, the word
  written). In native code the same, at fixed offsets of the register,
  which may be held in machine words (§6.18): the option word compared
  with a constant, the fields moved, the body written once with its word.
  `FromDyn` writes the word and the body in place (an answer outside the
  list: the block of its text and the `extra` word), `ToDyn` and
  `compare` read them there, and a list of them is dropped by a loop that
  looks only at the two words (most often odd and null).
  The cache's images (`image.rs`) write and check one as they do a record
  in place, the option one of the choice's and the `extra` word null, an
  answer outside the list as a choice's; the layouts' fingerprint has
  whether it is in place. The cache's entries are `prom-cache 7` and the
  native code's fingerprint `typed-native flow 7`.
- **A project's typed program kept in its cache** (`cli/mod.rs`). The
  typed program of a project (§6.10: the type table and every flow's TIR,
  ownership explicit and verified) is kept in the project's
  `.prom-cache/typed/`, as the selfhost programs keep theirs in the
  user's, keyed by the build of prom, how it was compiled, the project's
  settings (`prom.toml` as read) and every source file by path, in the
  project's order (which numbers its modules). Every command that loads a
  checked project with the cache on (`prom run`, `test`, `serve`,
  `replay`, `build`) reads it when it is there: its flows are read and
  verified (0.45 ms for the 14 flows of the bench's project) instead of
  lowered, owned and verified (1.3 ms). `prom run` and `prom test` write it
  after a run that made it. A program that asks is not kept (§6.10), so
  its runs make it as before.
- **The machine code read ahead.** With the typed program read from the
  cache, `prom run` on `native` reads and loads the program's code on a
  thread of its own (`Runtime::read_ahead`, as the selfhost check does,
  §6.12), while the flows are read: building Cranelift's description of
  the machine (the CPU's features, from the kernel) and the code's load
  are off the run's path.
- **The native engine's stack not zeroed.** Its chunks, a megabyte
  aligned to a megabyte, are allocated, not zeroed: what uses a frame
  makes it ready (generated code as on the machine's stack, the typed
  engine by its frames' zeroing). `alloc_zeroed` of an alignment above
  the allocator's wrote the whole megabyte, each page touched, on every
  run.

**Measured** (Apple M1 Max, release build; `origin/main` at be39e4b,
0.10.0, and this branch, `scripts/bench.py --engines native,vm --runs 5`
twice each, alternated, best of the ten runs; other agents were building,
testing and running Miri on the machine, its load average 9-50, so only
bests are compared; ms, and the ratio to Rust):

| program | Rust | `native` before | `native` after | `vm` before | `vm` after |
|---|---|---|---|---|---|
| startup | 3.0 | 6.4 (2.1x) | 4.9 (1.6x) | 5.8 (1.9x) | 4.6 (1.5x) |
| loops | 92.0 | 120.8 (1.3x) | 119.8 (1.3x) | 418.0 (4.5x) | 417.1 (4.5x) |
| collatz | 137.7 | 229.2 (1.7x) | 228.0 (1.7x) | 3,018.8 (21.9x) | 3,018.2 (21.9x) |
| fib | 20.6 | 33.7 (1.6x) | 31.9 (1.5x) | 314.1 (15.2x) | 317.2 (15.4x) |
| lists | 52.9 | 54.1 (1.0x) | 52.6 (1.0x) | 229.1 (4.3x) | 227.7 (4.3x) |
| records | 14.0 | 48.4 (3.5x) | 49.8 (3.6x) | 548.3 (39.2x) | 552.1 (39.4x) |
| tables | 262.3 | 249.9 (1.0x) | 243.3 (0.9x) | 360.7 (1.4x) | 351.5 (1.3x) |
| text | 107.0 | 179.9 (1.7x) | 178.5 (1.7x) | 633.5 (5.9x) | 630.6 (5.9x) |
| choices | 44.2 | 81.3 (1.8x) | 62.6 (1.4x) | 431.0 (9.7x) | 420.4 (9.5x) |
| scan | 68.2 | 53.5 (0.8x) | 55.8 (0.8x) | 266.2 (3.9x) | 266.4 (3.9x) |
| descend | 11.8 | 48.7 (4.1x) | 47.5 (4.0x) | 386.8 (32.9x) | 386.3 (32.9x) |
| names | 168.3 | 231.4 (1.4x) | 227.1 (1.3x) | 370.3 (2.2x) | 364.6 (2.2x) |

Every program starts 1.2 to 1.5 ms sooner, which is all of `startup`'s
gain and most of `descend`'s. `choices` gains the most of the rest: no
block made or freed for its 3.75 million shapes, no call of the kernel for
`dot`'s. On `vm` it gains little (431 → 420 ms): most of its time is the
typed engine's operations, not the blocks. Timed again, alternated, best
of 15: `scan` the same (56.2 against 55.5 ms) and `descend` faster (48.6
against 47.4); `records` slower, 48.4 against 50.5 ms (4%), in every
series, also with `--no-cache` (55.7 against 59.1), with the machine code
of its loop byte for byte the same (written out and compared) and its
frames on the machine's stack (the native stack not zeroed is not it: the
branch with `alloc_zeroed` back gives 49.5 against 49.3). In the profile
its loop's own samples grow, not the kernel's: where its lists fall in
memory, as far as this machine tells (§6.23 and §6.24 found the same of
`lists` and `text` on `vm`).

| `prom check --selfhost selfhost` (alternated) | before | after |
|---|---|---|
| `--no-cache`, user cache filled, `native` (best of 21) | 27.1 ms | 27.3 ms |
| warm, `native` (best of 21) | 18.5 ms | 18.3 ms |
| `--no-cache`, no user cache (compiles), `native` (best of 12) | 116.4 ms | 117.0 ms |
| compiling the 328 selfhost flows (best of 12) | 64.9 ms | 65.5 ms |
| `--no-cache`, `vm` (best of 9) | 82.7 ms | 82.8 ms |

The selfhost check is the same: none of its choices is kept in place
(each has an option holding a text or a list), and it kept its program
before. `scripts/bench-selfhost.py --threshold 1.5`: 0.28 of the
baseline.

**Tried and dropped.**

- **The project's files read on threads** (each source and its entry in
  the cache of trees, up to four threads, the files numbered ahead): the
  tree interpreter's start, which reads the same files and runs none of
  the typed code, was the same or slower (5.27 against 5.50 ms, best of
  120 alternated). Opening files did not get cheaper side by side; the
  threads cost what they saved. Removed.
- **Records in place up to 80 bytes**, again (§6.23 tried it before T24's
  frames on the machine stack), which keeps `descend`'s `parsed` in the
  caller's frame, given back through `out` (the "return into a slot the
  caller gives" the ticket asked about: it is what a record in place
  already is): `descend` 76 → 83 ms on a busy machine (best of 15
  alternated). Each `set left to ...` and each `run ... with` then copies
  the eleven words, where a block is one. Not kept.
- **Returning more than a word in registers**, or the failure in a second
  register: not built, for §6.24's reasons (Rust's side of a call reads
  one word on Windows x64; every entry into a flow would need an adapter),
  and because nothing in the profiles of `records` (no call left in its
  loop) or `descend` (`parsed` is one word) passes through such a return.

**What is left.** `records` (3.6x): the loop's code, about 70 instructions
an item against Rust's 20, then freeing the old list (each item's `extra`
word looked at) and growing the new one (nine times a round, `memmove`);
a list made in a loop over another list could start with the other's
room, which needs a new TIR instruction on every engine. `descend` (4.0x):
the program's shape (§6.24): texts for codes, a `parsed` block made and
freed per call, six pairs of registers saved per call. `choices`
(1.4x): the list of 5 million items of 32 bytes is grown and written
(Rust's are 24 bytes: no `extra` word), and the loop itself.
`startup` (1.6x): starting the 9 MB executable (`prom
--version` alone is 0.3 ms over Rust's do-nothing program), loading and
checking the bench's project (10 files), reading the typed program and
the code.

**Risks.** A choice with fields kept in place relies on its pointers
being the same for every option, which the bound guarantees (no option
holds anything counted but the `extra` word); a later change that lets
options hold texts in place must give the layout pointers that depend on
the option, which nothing here supports. Every engine reads the option
word of such a choice as a choice's: an even word is an answer outside
the list, which only an `ask` can give and only the typed unit tests make
(`Gen`'s answers outside the list; `pretend` refuses them). A project's
typed program read from its cache is trusted as its machine code already
is: found by a key naming the build of prom and every source, checked by
its checksum, its flows verified as they are read. A program written by
one build and read by another is a miss. A project of many flows gets a
cache entry the size of its TIR (the bench's project: 10 KB); entries of
earlier sources are left behind, as the native code's are. The cache's
format changed (`prom-cache 7`): entries of earlier versions are misses.

**Tested.** `tests/fixtures/offline/placed.prom` (new) on every engine:
choices kept in place in lists (made, read, compared with `is` against
another value and an option, kept twice), in records' fields and optional
fields, changed with `with` (the record's and the choice's own), in lists
of lists and a table, given as inputs and given back as results (JSON),
as an `ask`'s answer through `pretend` (an option with fields and one
without), beside a choice kept in a block; `prom run --input` with a
value of one with an extra field, on `tree`, `vm` and `native`. The typed
unit tests gain a choice kept in place (lists and tables of it, an
optional one, a record holding one and an optional one) in every property
they check (round trips, `is` against `==`, copies and drops, `from_dyn`
against `conform`, images written and loaded back), under Miri, Stacked
and Tree Borrows; `tvm::tests::miri_flows_run_typed` runs a list of them
made and compared, and a choice kept in a block (the test's `shape` is in
place now), under Miri, Stacked and Tree Borrows. `tests/fixtures/typed/tir.dump`
changed where its `shape` is now in place (offsets and the frame). The
whole suite; `tests/engines.rs`, `tests/selfhost.rs`,
`tests/selfhost_parser.rs` and the typed engine's tests built for x86_64
and run under Rosetta, with `scripts/bench.py`'s checksums on `native` and
`vm`, `tests/fixtures/offline/placed.prom` and `scripts/native-smoke.sh`
there; `scripts/bench.py` on all five engines (every checksum Rust's);
`--selfhost=compare`, `check` and `test --offline`, `native` and
`vm`, cold, warm and `--no-cache`, on every example and `selfhost/` (120
runs), and on the 60 `.prom` files with characters not ASCII (both
engines, `--no-cache`, all `same:`); `tests/selfhost_parser.rs` on 3,000
broken inputs for two seeds, on `native` and `vm`;
`scripts/native-smoke.sh`; `scripts/bench-selfhost.py --threshold 1.5`;
clippy by default, without default features and for the playground in
WebAssembly.

### 6.26. Lists made with their room, and loops that step for less, as built (T26, PROM-84)

T26 takes `records` (3.6x Rust on `native` after T25) and, second,
`descend` (4.0x). The code is in `src/runtime/tir/lower.rs` (what lowering
makes of loops), `src/runtime/tir.rs` (the new instruction and operation,
their check), the engines (`src/runtime/tvm.rs`, `src/runtime/tvm/ops.rs`,
`src/runtime/tvm/tnative.rs`, `src/runtime/tvm/tnative/codegen.rs`,
`src/runtime/tir/reference.rs`), ownership (`src/runtime/tir/own.rs`),
the kept TIR (`src/runtime/tir/keep.rs`) and `src/typed/mem.rs`.

**Profiled first** (`samply` at 20,000 samples a second, `PROM_PERF_MAP=1`,
the flows' machine code written out with `PROM_NATIVE_DUMP` and
disassembled):

- `records`: `main` 79% of the run's thread (`step` is in it), freeing
  the old list each round 10% (`free_block_of`), growing `next` 11%
  (`k_push` → `push_item` → `memmove` 5%: grown from 4 items to 1,024,
  the spare block of §6.21 taken only at 256). The loop, about 61
  instructions an item on the way most items take: the step of the
  loop's index checked for overflow (three instructions), the copy of
  each item counted (its `extra` word: a test, then a call to the kernel
  when it is not null), the depth check of the flow put in place (a load,
  a compare, a branch), the two additions of `step` checked for overflow
  (four instructions each on aarch64: Cranelift 0.138 fuses `brif` with
  `sadd_overflow` on x86_64, not on aarch64), `add`'s in-place test (the
  count, the length, the room), the six words written, and words spilled
  to the frame and read back every round (the length of `bodies`, its
  view, the depth): ten values live across the calls of cold paths, in
  ten registers the calls keep.
- `descend`: the three flows of the parse 71% (entry and exit as §6.24
  found), `make_cursor` 15%, freeing the cursor's lists 11% (`free_block_of`
  over 2.75 million texts, each a word looked at).

**What was built.**

- **Room made for a list a loop fills** (`Inst::Reserve`). Before a loop
  (`for each x in xs`, `for each i from a to b`, `for each c in
  characters(t)`) whose body adds to a list at the body's own level (an
  `add` not under an `if`, a `when` or another loop), lowering makes room
  in the list for `times` items a round, `times` the number of such
  `add`s to it: `reserve list, lo, hi xtimes`, `lo` and `hi` the loop's
  first and last numbers (`1` and the list's length for a list). Only for
  a list variable that has a value before the loop: never set in the
  body, without a presence flag (the checker found it set at each `add`,
  so before the loop, since nothing in the body sets it). Nothing a
  program can see changes: the empty list becomes a block of that room
  (the thread's spare block of §6.21 when it fits), a list held once is
  grown to it, a list held more than once is left as it is (`add` copies
  it as before). The room is at most 16 MiB of items
  (`tir::RESERVE_BYTES`), so a loop that stops early (`finish`, `stop`, a
  failure) has not taken more than that; a loop that adds more grows its
  list as before. It never fails. Ownership treats it as `add` treats
  its list (given and made again), so a view of the list taken before
  (the list a loop walks, when the loop adds to it) is kept alive as for
  `add`. On every engine: the typed engine through its rare path
  (`reserve_items`), native code through the kernel (`K::Reserve`), the
  reference interpreter its own way. `records`' `next` is made with room
  for its 1,000 items, from the block the last round's list freed; no
  `memmove`, no `push_item` is left in its profile.
- **A loop's step not checked** (`IntOp::Step`). The step of a loop's
  counter (`for each` over a list, over a range, over characters) is
  `a + b` that cannot overflow: the counter was found below a bound just
  before (the list's length, the range's end it was not equal to), so
  lowering makes it a `Step`, which no engine checks (native code: one
  `add`) and which cannot fail (no unwind). The reference interpreter
  asserts it never overflows. The typed engine runs it as `IAddK` (its
  `ForStep` fusion unchanged).
- **A copy of an `extra` word counted in native code.** A record kept in
  place copied (`dup`) counted its `extra` word through the kernel (a
  call on the cold path, but a call: every value live across it in a
  register calls keep); it is now counted as a block's address is, in
  the generated code, the shared count through the atomic path. In
  `records`' loop this takes the six fields of the item out of the
  registers calls keep.
- **Lists of records and of texts freed four items at a time.** Freeing
  a list whose items hold only their `extra` word, or only a text, tests
  four items' words together (most often all null, or texts kept in
  place) before looking at each.

The kept TIR's format is 4 (a project's and the selfhost programs'
typed programs: the new instruction and operation), the cache's entries
`prom-cache 8`, the native code's fingerprint `typed-native flow 8`.

**Measured** (Apple M1 Max, release build; `origin/main` at ea75546 and
this branch, each program run alternated, one after the other, best of 7
on `native` and of 5 on `vm`, after one run that fills the caches; other
agents were building and testing on the machine, its load average 20-70,
so only bests are compared; Rust's times are §6.25's, measured on a
quieter machine; ms):

| program | Rust | `native` before | `native` after | `vm` before | `vm` after |
|---|---|---|---|---|---|
| startup | 3.0 | 6.3 | 6.7 | 7.5 | 7.3 |
| loops | 92.0 | 122.4 | 122.2 | 414.6 | 412.9 |
| collatz | 137.7 | 229.2 | 246.8 | 3,001.7 | 3,020.4 |
| fib | 20.6 | 33.1 | 33.5 | 325.1 | 318.3 |
| lists | 52.9 | 55.6 | 61.6 | 229.3 | 230.3 |
| records | 14.0 | 51.4 (3.7x) | 40.5 (2.9x) | 561.5 | 545.6 |
| tables | 262.3 | 246.9 | 247.0 | 393.4 | 413.2 |
| text | 107.0 | 184.3 | 182.5 | 809.2 | 774.8 |
| choices | 44.2 | 68.3 | 67.9 | 521.2 | 547.0 |
| scan | 68.2 | 61.6 | 60.5 | 333.2 | 333.9 |
| descend | 11.8 | 51.3 (4.3x) | 52.6 (4.5x) | 522.9 | 534.5 |
| names | 168.3 | 228.0 | 230.8 | 460.7 | 416.3 |

`records` gains a fifth on `native` (timed alone, best of 11: 55.8
against 42.7 ms): its profile has no `push_item` or `memmove` left, and
the copy of each item no call. Its loop is still about 55 instructions an
item against Rust's 20 (the two checked additions, the depth check,
`add`'s test, and a field of the item and the depth still written to the
frame each round). On `vm` it is within the noise (546 against 562 ms): the typed
engine's operations are most of its time. `descend` is unchanged: the
freeing of its cursor fell from 11% of its samples to 3%, and
`make_cursor` makes its lists with their room (up to the 16 MiB bound),
but the run's time is the same within the noise. The other programs on
`vm` and `native` are the same within the noise of this machine but two
on `native`:

- **`collatz` 7% slower and `lists` 10% slower, with code no worse.**
  Their loops' machine code is the same instructions as before (written
  out and compared), placed 12 bytes (`collatz`, whose outer loop's step
  lost its check) and 28 bytes (`lists`, whose first loop gained the call
  that makes its room) earlier in the flow. On `lists`, a build where
  `reserve` does nothing at run time but stays in the code is as slow as
  the branch (59.6 against 60.0 ms; without the instruction 54.9, before
  54.4, best of 15 alternated), so the time is where the loop falls, not
  what the room costs. A room of 1 MiB or 64 MiB instead of 16 (the list
  of 3 million items) changes nothing either. Cranelift does not align
  the heads of loops; §6.23, §6.24 and §6.25 found the same on this
  machine.

The selfhost check: `scripts/bench-selfhost.py --threshold 1.5` passes
(0.57 of the baseline, on a machine busy enough that its median was
twice its best).

**Tried and dropped.**

- **Hoisting the depth check of a flow put in place out of its loop.**
  The check fails only where the loop runs at least once, and, in the
  loop, after what comes before it in the first round; moving it before
  the loop needs a test of the loop's condition and a proof that nothing
  before it in the round can be seen or fail. It is three instructions of
  the 55; not built.
- **Cheaper overflow checks on aarch64.** `sadd_overflow` then `brif` is
  `adds`, `cset`, `tst`, `b.ne` on aarch64 (Cranelift 0.138 has the fused
  rule for x86_64 and for `uadd_overflow` and the multiplications only);
  the other forms of the test (`(a ^ r) & (b ^ r) < 0`) are as long. Left
  as it is; nothing in `records`' loop proves a range for its fields.
- **Skipping `add`'s count test on a list known held once.** The `once`
  ownership gives `add` is not trusted at run time (a block that crossed
  into a `Value` is held by the crossing too, §6.6): the test stays.

**What is left.** `records` (2.9x): the loop's checked additions, the
depth check and `add`'s test, more values than the registers calls keep
(a field and the depth spilled to the frame), and freeing the old list each round
(the `extra` words). `descend` (4.3x): the shape §6.24 found, entry and
exit a third of each parse flow. Loop placement: a few percent either way
on several programs, from code that does not change.

**Risks.** `Reserve` changes no value, but it changes when memory is
taken: a loop over a range of a billion numbers that stops at its third
round has taken 16 MiB first. A list a loop fills that is held more than
once before it is left as it is. `Step` relies on lowering making it only
where its counter is below a bound; a kept TIR that says `Step` elsewhere
would wrap instead of failing (kept TIR is trusted as its machine code
is, §6.10, read by a key naming the build of prom). The cache's formats
changed: earlier entries are misses.

**Tested.** `tests/fixtures/offline/reserved.prom` (new) on every engine:
a list made again each round from the last (as `records`), some of its
records with fields their type does not name; ranges empty, backwards, of
one number and at both ends of the integers; a list held twice before
the loop, one with items already, two lists filled by one loop, one
added to twice a round and one only on some rounds, the characters of a
text; a loop that stops partway through a range of 10^12 numbers; a list
walked and added to by its own loop. `tests/fixtures/typed/own.dump` and
`tir.dump` changed where loops step (`istep`) and lists get their room.
The whole suite (`tests/engines.rs` runs the fixture on every engine,
blocks counted); Miri on `typed::` and `tvm::tests::miri`, Stacked and
Tree Borrows; `tests/engines.rs`, `tests/selfhost.rs`,
`tests/selfhost_parser.rs` and the typed engine's tests built for x86_64
and run under Rosetta, with the bench programs' results there on `native`
and `vm`, the new fixture and `scripts/native-smoke.sh`;
`scripts/bench.py` on all five engines (every checksum Rust's);
`--selfhost=compare`, `check` and `test --offline`, `native` and `vm`,
cold, warm and `--no-cache`, on every example and `selfhost/` (120 runs);
every offline fixture on all five engines (the same output);
`scripts/native-smoke.sh`; `scripts/bench-selfhost.py --threshold 1.5`;
fmt; clippy by default, without default features and for the playground
in WebAssembly.

### 6.27. Loops whose heads start a line of the cache, as built (T27, PROM-85)

T22 to T26 each saw programs of `scripts/bench.py` run 5-10% slower or
faster on `native` (Apple M1 Max) with loops whose machine code had not
changed, only moved: after T26, `collatz` 230 → 247 ms and `lists` 56 →
62 ms. Each flow's code starts on a line of the cache (64 bytes, §6.24);
the heads of its loops fall wherever its code before them ends, and
Cranelift (0.138, the latest release; 0.139 is a release candidate) has
no setting that aligns blocks or loops: its only hook,
`MachInst::align_basic_block`, is the same for every block of a target,
and `bb_padding_log2_minus_one` pads every block, for testing. The code
is in `src/runtime/tvm/tnative/align.rs` (new) and
`src/runtime/tvm/tnative.rs` (`generate`, `Machine`, the loading of the
code), with the executables of `prom build` (`src/runtime/native/aot.rs`,
`src/cli/built.rs`).

**The cause, confirmed first.** A build that put `N` bytes before every
flow's code (its entry moved by `N`, the code otherwise the same bytes)
for `N` from 0 to 60 by 4, each `N` with its own cache, run alternated,
best of 5 (ms, `native`):

| `N` | 0 | 4 | 8 | 12 | 16 | 20 | 24 | 28 | 32 | 36 | 40 | 44 | 48 | 52 | 56 | 60 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| `collatz` | 244.8 | 225.7 | 246.8 | 227.8 | 249.1 | 226.6 | 245.0 | 230.7 | 246.8 | 227.6 | 246.9 | 230.9 | 254.9 | 235.8 | 244.2 | 229.2 |
| `lists` | 60.4 | 59.9 | 60.1 | 61.1 | 60.7 | 60.5 | 60.2 | 60.5 | 60.3 | 60.1 | 60.7 | 61.3 | 60.8 | 60.6 | 61.2 | 61.8 |

`collatz` is 8% faster for every other word: its inner loop (`steps_of`
put in place in `main`, 36 instructions with the overflow checks of
`3 * x + 1` and of the count) is fast when its head is at a multiple of
8 bytes, slow when it is 4 bytes past one; T26's 12 bytes moved it from
the first case to the second. Every other program of the bench was flat
across the sixteen values within this machine's noise but `records` (37.5
against 41 ms at four of them) and `scan` (55 against 60 at most, in a
sweep the rerun did not repeat: 53.6 to 55.3 at every value of its
flow's own `N`). `lists` does not move with `N` at all: its slowdown is
not where its code falls (below).

**What was built.**

- **The head of each flow's hottest loop on a line of the cache.** After
  Cranelift has made a flow's code, its branches are read (`b`, `b.cond`,
  `cbz`/`cbnz`, `tbz`/`tbnz`, `br`, `ret`, the traps) into blocks and the
  jumps between them, the dominators found (Cooper, Harvey and Kennedy),
  and the natural loops (a jump back to a block that dominates where it
  comes from, with every block that reaches that jump without the head).
  A jump back from a cold path into the middle of a loop (a slow path
  that rejoins it) is not a loop: its target does not dominate it. The
  loop aligned is the one in the most loops, then the one of the fewest
  blocks, then the first. As many bytes as put its head on a multiple of
  64 are put before the code (`brk #0`, never run), and the flow's entry
  is that many bytes in: `Machine::entry`, in the cache's entries and the
  packs, added to the code's address where it is loaded, and a fourth
  word of each entry of the table of flows in executables `prom build`
  makes (`prom_flows`, read by `prom_rt_main`). The code is the same
  bytes, so its jumps (all relative) and its lack of relocations are
  unchanged. A flow without a loop has no padding. Cranelift's own
  `machine_code_cfg_info` was tried first: it gives each block the jumps
  of another once some blocks are cold (it numbers the blocks in the
  order they are emitted, cold ones last, and reads their jumps in the
  order they were lowered), so the branches are read from the code
  instead.
- On x86_64 nothing changes: reading its branches needs a decoder of its
  instructions, and the cause was measured on aarch64 only (Rosetta's
  times say nothing about an x86_64 core). Each flow still starts on a
  line of the cache there.
- The native code's fingerprint is `typed-native flow 9`; the cache's
  entries `prom-cache 9`.

**Measured** (Apple M1 Max, release build; `origin/main` at 62ef26e and
this branch, every program run alternated, one after the other, best of
5, in three series, the best of the three; other agents were building
and testing on the machine, its load average 13-22, so only bests are
compared; ms, `native`; `vm` is not touched):

| program | `native` before | `native` after | each series, before / after |
|---|---|---|---|
| startup | 5.0 | 5.0 | 5.4/5.5, 5.7/5.5, 5.0/5.0 |
| loops | 119.4 | 119.0 | 120.8/119.8, 119.4/119.0, 119.6/119.0 |
| collatz | 245.3 | 227.8 | 247.8/228.7, 246.0/228.6, 245.3/227.8 |
| fib | 33.0 | 32.9 | 33.1/33.2, 33.3/33.6, 33.0/32.9 |
| lists | 59.7 | 59.0 | 60.0/60.1, 60.5/61.0, 59.7/59.0 |
| records | 37.6 | 37.8 | 39.0/38.5, 38.6/38.4, 37.6/37.8 |
| tables | 243.1 | 240.5 | 247.5/244.3, 246.0/245.5, 243.1/240.5 |
| text | 179.7 | 178.4 | 179.9/181.4, 179.7/180.9, 181.3/178.4 |
| choices | 63.8 | 63.7 | 67.2/67.0, 63.8/63.7, 65.8/66.4 |
| scan | 55.3 | 56.2 | 57.9/58.4, 55.3/56.2, 58.8/58.6 |
| descend | 47.5 | 47.8 | 47.5/47.9, 48.0/47.9, 47.6/47.8 |
| names | 229.3 | 229.6 | 229.7/230.4, 231.1/231.7, 229.3/229.6 |

`collatz` is back to where it was before T26 (229 ms then), 7% faster
than main in every series; `records` keeps T26's gain (37.8 ms). The
other rows are the same within the noise. Aligning the head to 32 or 16
bytes instead of 64 gave the same `collatz` (227.6, 228.4 against 224.3
ms, one series) and nothing else apart.

**Tried and found to be something else: `lists`.** Its program was cut
into its parts, each timed against T25's build (ea75546) and main: making
the list, filtering it, summing it and sorting it take the same time on
both (13.8/13.6, 18.7/19.2, 42.3/42.1 ms); all of the 6-7 ms is its last
loop (`total` made again from itself, `sorted[i]` and `ys[m - i + 1]`
each round). Its code is not the same instructions moved, as §6.26 took
it to be: on main, `total` lives in the frame (`str` at the end of each
round, `ldr` at the start of the next: a store and a load on the
dependency from one round to the next), where on T25 it was in a
register (`x23`), and the constant 0 was the value in the frame. The
register allocator made the other choice once `Reserve` added a call
before the first loop: the 0 the flow's registers are zeroed with at its
entry (§6.23), merged by Cranelift with every other 0 of the flow, is used
by the failure paths of every loop and lives in a register the calls keep
from the entry to the end. Not changed here: the choice is the
allocator's, and a change that moves it (zeroing at the first use, a 0
made in each cold path) would be another ticket's, measured on every
program.

**`descend`**: nothing cheap found beyond §6.24 and §6.26's findings; its
calls are where they were (entry and exit a third of each parse flow).

**Risks.** A flow whose hottest loop is guessed wrong (the loop in the
most loops is not always the one run most) gets its padding for another
loop, which is no worse than before: where the loop falls was chance.
The padding makes flows with loops up to 60 bytes larger. The entry of a
flow is no longer the start of its code: everything that takes a flow's
address (loading from the cache and from packs, the table of
executables, `PROM_PERF_MAP` and `PROM_NATIVE_DUMP`, which now name and
write each flow from its entry) adds it. Reading branches relies on the
code holding no data that looks like a jump into it: Cranelift's jump
tables (`br_table`, from `Switch`) are words after a `br`, small offsets
that read as `udf`, and a word read wrongly can only split a block or
add a loop, never change the code. Other machines may care about other
alignments; a line of the cache is the strongest of them.

**Tested.** `align.rs`'s tests: loops and their depths from blocks and
jumps (a cold path back into a loop not a loop, a jump back to a block
that does not dominate its source not a loop), the branches of aarch64
code read into blocks and jumps; `a_pack_is_read_whole_and_only_for_its_program`
compares each flow's entry too. The whole suite; `--selfhost=compare`,
`check` and `test --offline`, `native` and `vm`, cold, warm and
`--no-cache`, on every example and `selfhost/`; every offline fixture on
all five engines (the same output); `tests/engines.rs`' executables made
by `prom build` for every example and fixture (the table's entries with
their padding); the bench
programs' checksums on all five engines (`scripts/bench.py`);
`scripts/native-smoke.sh`; `scripts/bench-selfhost.py --threshold 1.5`;
`tests/engines.rs`, `tests/selfhost.rs` and `tests/selfhost_parser.rs`
built for x86_64 and run under Rosetta (no padding there); no Miri run, as
no memory code of the Rust side changed;
fmt; clippy by default, without default features and for the playground
in WebAssembly.

### 6.28. Cold paths with constants of their own, as built (T28, PROM-86)

§6.27 found `lists` 8% slower on `native` since T26 (about 56 → 60 ms,
Rust 54): its last loop kept `total` in the frame, a store at the end of
each round and a load at the start of the next, where on T25 it was in a
register. T28 finds why and removes the cause for every flow. The code is
in `src/runtime/tvm/tnative/codegen.rs` (`cold_constants`, new) and
`src/runtime/tvm/tnative.rs` (`generate`, the context's new word).

**The cause, confirmed first** (each flow's CLIF before and after
Cranelift's optimizations and its machine code, with the register
allocator's names, written out by a build made for it; `lists` at `n` =
3,000,000). On main, `total` lives at `[sp, #416]`, and `x27`, a register
calls keep, holds the constant 0 from before the first loop to the end of
the flow. Its users are the failure paths of every loop: each overflow
check's cold block calls the kernel with `fail::TOO_LARGE` and two zeros
(`mov x4, x27` before each call), and the unwind blocks write zeros to
the frame. Cranelift (0.138) merges equal constants across the function
(its e-graph), and makes a constant again in each block that needs it in
a register ("remat") only for the value it first placed: the 0 a loop
compares with (the sign of a `rem`) is placed before that loop as a copy,
which has lost the mark, so every later block reached through it,
the cold ones included, takes that copy, held in a register across every
loop and call. With 10 registers calls keep, the loops' own values lose
one; in `lists`' last loop it was `total`. Every flow at Cranelift's
`speed` level (those with a loop) was scanned for a constant made in a
hot block and handed on by a cold one: `lists`, `records` (`main`, 17
cold blocks; `step`, 4), `text` (17) and `tables` among the bench
programs, and many of the selfhost front end's flows with loops.

**What was built.**

- **Cold blocks make their own constants** (`codegen::cold_constants`).
  After a flow's function is built, and Cranelift's removal of block
  parameters that are one constant on every path has run (so that a
  register not set yet, written to the frame for an unwind, is seen to be
  the 0 it was zeroed with), each integer constant an instruction of a
  cold block hands on (a store, a call, a jump, an atomic operation, a
  return) is made again in that block from a new word of the context
  that is always 0 (`Ctx::zero`): a load, then an addition of the
  constant for one that is not 0. Cranelift cannot see that the load is
  0, so it does not merge these with the hot paths' constants; what cold
  blocks only compute with (a comparison, an addition: immediates in the
  machine code) is left as it is. Flows at the `none` level (no loop)
  are not changed: there nothing merges or moves their constants. After
  it, no flow of the bench programs, and none of the selfhost front end's
  at `speed`, has a constant of a hot block handed on by a cold one.
- The native code's fingerprint is `typed-native flow 10`; the cache's
  entries `prom-cache 10`.

**Measured** (Apple M1 Max, release build; `origin/main` at 7c0666f and
this branch, every program run alternated, one after the other, best of
5, in three series, the best of the three; other agents were building
and testing on the machine, its load average 9-17, so only bests are
compared; Rust's times are §6.25's; ms, `native`; `vm` is not touched):

| program | Rust | `native` before | `native` after | each series, before / after |
|---|---|---|---|---|
| startup | 3.0 | 5.1 | 5.2 | 5.1/5.2, 5.2/5.3, 6.2/6.2 |
| loops | 92.0 | 117.1 | 117.2 | 117.1/118.6, 118.6/117.2, 117.8/119.5 |
| collatz | 137.7 | 225.6 | 225.1 | 226.0/226.0, 225.6/225.1, 225.7/225.6 |
| fib | 20.6 | 32.4 | 32.2 | 32.9/32.7, 33.2/33.2, 32.4/32.2 |
| lists | 52.9 | 60.7 (1.15x) | 54.4 (1.03x) | 61.8/55.1, 60.7/54.4, 61.0/56.4 |
| records | 14.0 | 38.2 (2.7x) | 32.9 (2.35x) | 38.2/32.9, 38.4/33.5, 38.4/33.9 |
| tables | 262.3 | 242.6 | 247.5 | 247.5/248.3, 246.2/247.5, 242.6/249.1 |
| text | 107.0 | 179.7 | 178.7 | 180.5/180.5, 179.7/178.7, 179.7/180.6 |
| choices | 44.2 | 66.9 | 67.1 | 69.9/69.3, 69.1/68.3, 66.9/67.1 |
| scan | 68.2 | 58.5 | 58.4 | 58.5/58.4, 59.7/61.5, 60.3/60.5 |
| descend | 11.8 | 48.1 | 48.2 | 48.1/48.2, 48.4/48.7, 48.5/48.5 |
| names | 168.3 | 231.7 | 231.9 | 234.1/232.1, 231.7/231.9, 234.6/233.6 |

`lists` is 10% faster in every series, back to T25's time and Rust's
(54.9 ms for Rust in this session's `scripts/bench.py`): its last loop
keeps `total` in a register again (`x23`), no store or load left in it.
`records` gains 14% in every series (32.9 against 38.2 ms, 2.7x → 2.35x
Rust): its `main` had the same 0 in 17 cold blocks, and its loop spills
less (its code reads or writes the frame at 127 places against 143).
`collatz` keeps T27's time (225 ms). The other rows are the same within the noise
but `tables`, 1.5-2% slower in both earlier runs that timed it and in
two of these series (242.6 against 247.5 ms at best): the register
freed went, by the allocator's choice, to the frame's address, and
`total` in its second loop (2,000,000 rounds, each with calls to the
kernel) now lives in the frame where it was in a register; its third
loop (1,000 rounds) holds in a register a constant that was in the
frame. The rest of its code is the same but for which registers hold
what. A first run of these series (load average 10-11) gave the same
picture: `lists` 60.7 → 54.7, `records` 38.0 → 33.2, `tables` 241.4 →
245.0, the others within the noise.

**Tried and dropped.**

- **Constants made in the cold block by the code generator.** The first
  version made each constant `Gen::iconst` was asked for in a cold block
  from the context's word, and moved the numbers a failure tells into the
  cold block (they were made before the branch). `lists` and `records`
  got the same gains, but the zeros the unwinds write for registers not
  set yet stayed merged: they come from variables whose value is the
  flow's entry 0 once Cranelift has removed the constant block
  parameters, which the code generator does not see (one 0 in 15 cold
  blocks of the selfhost checker's `check_when`). Replaced by the pass
  over the built function.
- **Changing Cranelift** so that a constant's copy placed before a loop
  keeps its mark (or so that a skeleton instruction's constants are made
  again after a call in the same block): it is a crate from the registry,
  not forked here.

**What is left.**

- A constant a hot block hands on after a call, made before the call in
  the same block (a 0 written to the frame after a call that a comparison
  before it also uses), is still held across the call in a register calls
  keep: Cranelift makes constants again only in another block, and its
  aarch64 back end stores no `xzr`. `tables`' second loop has one.
- The frame's address (a frame on the machine's stack, `stack_addr`) is
  one value for the whole flow, held in a register calls keep or in the
  frame itself, for the addresses of registers given to the kernel:
  Cranelift folds it into the address of a load or a store, not into a
  call's argument, and does not make it again. In `tables` it took the
  register the 0 had. Another ticket's, measured on every program.

**Risks.** A cold block now reads the context once more (a load where a
constant was): most run once, on a failure, but some run as often as
what they handle (the atomic count of a value shared between threads, a
frame made in another megabyte), each time with that load more.
The context has a word more, which generated code and the runtime agree
on (`offset_of!`). A flow whose register pressure was settled one way is
now settled another: `tables`, whose loops call the kernel each round,
lost a register for `total` in its second loop to the frame's address
(above). The cache's formats changed: earlier entries are misses.

**Tested.** `cold_blocks_make_their_own_constants` (new, in
`src/runtime/tvm/tnative.rs`): a function whose cold block stores, and
jumps with, constants of the hot block (64 and 8 bits, 0 and not 0) and
computes with one, the pass run and the function verified: the cold
block's are made there from the context's word, what it computes with
and the hot block's are left. The whole suite; `--selfhost=compare`,
`check` and `test --offline`, `native` and `vm`, cold, warm and
`--no-cache`, on every example and `selfhost/` (120 runs); every offline
fixture on all five engines (the same output); the bench programs'
checksums on all five engines (`scripts/bench.py`, every one Rust's);
`scripts/native-smoke.sh`; `scripts/bench-selfhost.py --threshold 1.5`
(0.28 of the baseline); `tests/engines.rs`, `tests/selfhost.rs` and
`tests/selfhost_parser.rs` built for x86_64 and run under Rosetta (the
pass runs there too); every flow of the bench programs and of the
selfhost front end at `speed` scanned for a constant of a hot block that
a cold block hands on (none left); no Miri run, as no memory code of the
Rust side changed; fmt; clippy by default, without default features and
for the playground in WebAssembly.

### 6.29. The frame's addresses and constants made where they are used, as built (T29, PROM-87)

§6.28 left two values that a flow at `speed` holds in a register calls
keep for no gain: the frame's address, and a constant used before and
after a call of one block. T29 makes both again where they are used, and
with the same pass replaces §6.28's. The code is in
`src/runtime/tvm/tnative/codegen.rs` (`after_optimizing`, new) and
`src/runtime/tvm/tnative.rs` (`generate`).

**The cause, confirmed first** (each flow's CLIF after Cranelift's
optimizations and its machine code with registers allocated, written out
with the new `PROM_NATIVE_CLIF=<folder>`; `tables` at `n` = 2,000,000). A
frame on the machine's stack is a slot of the function's frame; its
address is one `stack_addr` made at the flow's entry. A load or a store
takes the slot's offset in its own address (aarch64 and x86_64 both fold
a `stack_addr` there), but the address of a register given to the
kernel, or one made from the frame's by an addition, needs it in a
register. In `tables`' `main`, `x27` held it (`mov x27, sp`) from the
entry to the end of the flow, and `total` in the second loop lived at
`[sp, #704]`: a store each round and a load in the next. Making the
address again in the code generator would not help: `stack_addr` is pure
and has no inputs, so Cranelift's e-graph merges every copy into one and
places it before the first loop.

**What was built.**

- **A pass after Cranelift's optimizations** (`codegen::after_optimizing`).
  For a flow at `speed`, `generate` now runs Cranelift's optimizations
  itself (`Context::optimize`, at `speed`), changes the function, and
  compiles it at the `none` level, which lowers it as it is (the
  e-graph does not run again; the removal of unreachable code and of
  constant block parameters does, as at every level). The pass:
  - makes each address in a slot (a `stack_addr`, or one plus a
    constant) that is used other than as a load's or a store's address
    again right before its use, from the slot (`add xN, sp, #k` on
    aarch64), and gives a load or a store whose address was made by an
    addition a `stack_addr` with the offset, which it folds; the
    additions left unused are removed;
  - makes each integer constant an instruction uses, if it was made in
    another block or before a call of the instruction's block, again in
    the block after the last call before it (once there for each value).
    Cranelift means to make a constant again in each block that uses it,
    but not one placed before a loop (§6.28), and never after a call in
    one block. A use that takes the constant as an immediate costs
    nothing more; one that needs it in a register gets a `mov` (up to
    four for a 64-bit constant) where a register held it.
- **§6.28's pass removed.** The constants of cold blocks are made there
  by this pass too, as plain constants: no load of the context's word
  that is always 0 (`Ctx::zero`, removed with `CTX_ZERO`), as nothing
  merges them any more.
- `PROM_NATIVE_CLIF=<folder>` writes each flow compiled (not found in the
  cache) as Cranelift lowers it (`<flow>#<module>.clif`, its first line
  saying whether it was at `speed`) and its machine code with registers
  allocated (`<flow>#<module>.s`).
- The native code's fingerprint is `typed-native flow 11`; the cache's
  entries `prom-cache 11`.

After it, `tables`' `main` keeps `total` in a register in its second
loop (`x23`), its frame is 16 bytes smaller (704 bytes), and each address
given to the kernel is an addition to the stack pointer right before the
call. Reads and writes of the stack in the machine code (`[sp, ...]`,
the saving of registers included) fall in `tables`' `main` from 78 to
61, `text`'s from 231 to 173, `choices`' from 80 to 52, `records`' from
139 to 120, `lists`' stay 36; over the selfhost front end's 324 flows
from 116,967 to 102,105 (−13%), its code 4% shorter (lines of the
disassembly); 180 flows have fewer, 4 more (`reads_of` 62 → 96, a value
the allocator now reloads). Every flow at `speed` of the bench programs
(17) and of the selfhost front end (211) was scanned: no address in a
slot is used other than as a load's or a store's address outside the
block that makes it or after a call there, and no constant is used in
another block or after a call of its own.

**Measured** (Apple M1 Max, release build; `origin/main` at a5be0df and
this branch, every program run alternated, one after the other, best of
5, in three series, the best of the three; other agents were building
and testing on the machine, its load average 6-8; Rust's times are
§6.28's; ms, `native`; `vm` is not touched):

| program | Rust | `native` before | `native` after | each series, before / after |
|---|---|---|---|---|
| startup | 3.0 | 5.1 | 4.9 | 5.1/5.1, 5.1/4.9, 5.1/5.1 |
| loops | 92.0 | 119.1 | 119.5 | 119.4/119.7, 119.1/119.5, 119.5/119.7 |
| collatz | 137.7 | 228.0 | 228.5 | 228.1/228.9, 228.0/228.5, 228.6/228.9 |
| fib | 20.6 | 32.6 | 32.5 | 32.6/32.8, 32.8/32.5, 32.7/32.6 |
| lists | 52.9 | 52.9 | 52.5 | 53.4/53.1, 53.4/52.9, 52.9/52.5 |
| records | 14.0 | 33.0 | 32.9 | 33.0/32.9, 33.0/33.1, 33.1/33.0 |
| tables | 262.3 | 247.1 | 242.8 | 249.4/242.9, 247.5/242.8, 247.1/245.6 |
| text | 107.0 | 179.6 | 178.4 | 179.7/179.4, 180.0/179.6, 179.6/178.4 |
| choices | 44.2 | 63.2 | 62.9 | 63.9/62.9, 63.3/63.7, 63.2/64.0 |
| scan | 68.2 | 54.4 | 54.5 | 55.1/54.5, 54.6/54.9, 54.4/54.8 |
| descend | 11.8 | 47.2 | 46.9 | 47.3/46.9, 47.3/47.4, 47.2/46.9 |
| names | 168.3 | 230.0 | 230.6 | 230.0/230.6, 230.8/231.2, 230.9/230.7 |

`tables` is 1.7% faster in every series (247.1 → 242.8 ms), a second
run of three series gave the same (247.9 → 243.6, each series faster):
back to its time before T28 (7c0666f against this branch, alternated:
242.9 against 244.1 ms, the same within the noise). Its loops call the
kernel several times a round, so a store and a load less a round is a
small part of each. `lists` (52.5 ms), `records` (32.9) and `collatz`
(228) keep T28's and T27's times; the other rows are the same within the
noise. Two earlier runs at load averages of 13-22 gave the same picture,
with `tables` 0.3-1% faster in wall time and 1.3-2.5% in processor time
(each series). Compiling is not slower: `prom check --selfhost
--no-cache selfhost` with an empty user cache (every flow compiled),
alternated, best of 7, 148.1 → 144.7 ms; with the cache, 28.3 → 28.1 ms.

**Tried and dropped.**

- **Only the frame's addresses**, §6.28's pass kept: `tables` the same,
  but the cold blocks' loads of the context's word stay, and the
  selfhost front end and `text` read and write the stack more (`text`'s
  `main` 197 against 173 places, `records`' 130 against 120).
- **Constants made again only for what hands them on** (a store, a
  call, a jump, a return) after a call or in a cold block, as §6.28
  chose: `records`' `step` got a register calls keep more (`x27`) and
  five more places that read or write the stack, as the 0 it subtracts
  from (`0 - b.vx`, a computation, not handed on) was left where the
  e-graph placed it, before the branch, and held. Every use is made
  again now.
- **The frame's address loaded from the frame** (stored there at the
  entry; a load cannot be merged as a pure instruction is): a load at
  each use where an addition to the stack pointer does, and Cranelift's
  forwarding of a stored value to a later load would give back the held
  value where no call or store comes between. Not built: the pass after
  the optimizations needs neither.

**What is left.**

- A frame of more than 4,096 bytes is on the engine's stack (§6.24): its
  address is a value read once at the entry and still held for the whole
  flow (no flow of the bench programs has one).
- The pass relies on `Context::compile` at the `none` level not merging
  instructions again (it runs no e-graph there in Cranelift 0.138); a
  later Cranelift that does would undo it without failing a test but the
  scan above (`PROM_NATIVE_CLIF`).

**Risks.** A constant a hot block uses after a call, or made in another
block, is now made where it is used: one instruction (up to four for a
64-bit constant) each time the block runs, where a register held it
(none of the bench programs' loops is slower). Flows at `speed` are
compiled in two steps (optimized, then lowered), with the function's
analyses run twice; compiling is not measurably slower. The context lost
a word: generated code and the runtime agree on its offsets
(`offset_of!`). A flow whose register pressure was settled one way is
settled another (`reads_of` above). The cache's formats changed: earlier
entries are misses.

**Tested.** `frame_addresses_and_constants_are_made_where_used` (new, in
`src/runtime/tvm/tnative.rs`, replacing §6.28's test): a function with a
frame slot whose address and an address made from it are stored, stored
through, passed to calls in a hot block and in the entry, and constants
used before and after a call, in a cold block and in a hot one; after the
pass, verified: each address given on is made in its block after the
last call before it, each load's and store's address is a slot's, each
constant is made in its block after the last call before its use (4, 3
and 8 of them), and it compiles. The whole suite; `--selfhost=compare`,
`check` and `test --offline`, `native` and `vm`, cold, warm and
`--no-cache`, on every example and `selfhost/` (120 runs); every offline
fixture on all five engines (the same output); the bench programs'
checksums on all five engines (`scripts/bench.py`, every one Rust's);
`scripts/native-smoke.sh`; `scripts/bench-selfhost.py --threshold 1.5`
(0.28 of the baseline); `tests/engines.rs`, `tests/selfhost.rs` and `tests/selfhost_parser.rs`
built for x86_64 and run under Rosetta (the pass runs there too); every
flow at `speed` of the bench programs and of the selfhost front end
scanned (above); no Miri run, as no memory code of the Rust side
changed; fmt; clippy by default, without default features and for the
playground in WebAssembly.

### 6.30. The typed virtual machine faster again, as built (T30, PROM-88)

The typed virtual machine (`vm`, §6.6, §6.22) is what the browser
playground runs (WebAssembly, no native code), so it is the speed most
people meet first; 0.11 left it at 4-39 times Rust's time
(`bench/results/0.11.0-darwin-arm64.json`: records 38.8x, descend 28.6x,
collatz 21.6x, fib 14.0x, choices 9.2x, text 5.9x, loops 4.5x, lists
4.2x). T30 takes it again. The code is in `src/runtime/tvm.rs` (the loop,
`t_exec`) and `src/runtime/tvm/ops.rs` (the operations made of each
flow's TIR), with two small changes in `src/value/text.rs` and
`src/typed/layout.rs`; TIR, layouts, native code and every cached format
are unchanged (the operations are made when a flow first runs, never
kept), so no cache version moves.

**Profiled first** (`samply` at 4,000 samples a second on the release
build, each sample given to its instruction in `t_exec`; a counter of the
operations run, of each kind, of each pair and at each place, added for
the purpose and not kept; `node --cpu-prof` on the playground's
WebAssembly). What it showed:

- In every program but `text`, `tables` and `names` the loop is all of the
  run (`t_exec` 45-50% of the samples of a process whose other thread
  waits). Within it, a third to a half of the samples sit on the
  dispatch: the load of the operation, of the jump table and the jump.
  The head of the loop was 14 instructions: the 24-byte operation copied
  out whole (five loads) and the table's address made again each time.
- Operations the processor guesses right cost little: taking every
  `Deep` out of the loop (11.5% of `fib`'s operations, 7.5% of `records'`
  and `choices'`) gave 0-1% (below). What costs is the work inside
  operations and values that go through memory from one operation to the
  next: `collatz`'s round was `Tick`, `IAndK` (written), `BrICmpK` (read
  back), `IMulK` (written), `IAddK` (read back), ...
- Copies of a size not known in advance (`ItemAt`, `Push`, the values a
  call is given, `Ret`, `With`) were a loop of one word at a time:
  `records`' 48-byte bodies spent a quarter of its samples there. `Words`
  (a text constant) and `BoxedN` (a field of a block) called `memmove`,
  and a record's body was zeroed by `memset`: 9% of `descend`.
- `Dup` and `Drop` of a record kept in place with one pointer not at
  offset 0 (a `body` and its `extra` word, a `point` and its text) went
  through the layouts' general code.
- `records` made each moved body with `with` in the frame and copied it
  into the list; `scan`'s tokens, made with a record literal, the same.
- In WebAssembly (`opt-level = "z"`, the playground's profile) small
  helpers are not inlined: `Text::view`'s closure, slices of the text's
  16 bytes, `[u64; 2] ==`, `rem_euclid`, `Layouts::get` were calls of
  their own, a third of `text`'s time.

**What was built.**

- **The operation read where it is used.** `t_exec` matches on the
  operation in place (`match *op`) instead of a copy: each arm loads the
  operands it reads, and the head of the loop is 7 instructions with the
  jump table's address kept in a register.
- **Copies without loops** (`copy_bytes`, `zero_bytes`): 16 to 64 bytes
  are the first and the last 16 or 32, two copies of registers that may
  overlap (the two places are the same or apart, so every byte gets its
  value either way), written with `ptr::copy` of a size known there so
  that no value goes through the stack; zeroing the same way. `Words`,
  `BoxedN`, records' bodies and frames' zeroed ranges use them.
- **One pointer at any offset.** `Dup`, `Drop` and `DropField` of a value
  whose only pointer is a block, an `extra` word or a text at offset `k`
  are `DupBlock`/`DropBlock`/`DupText`/`DropText` at `src + k`.
- **Records made in the list** (`WithPush`, `RecordPush`): a `Push` of a
  record kept in place that the operation just before made (`With`, or a
  `Record` in place), read nowhere else (`Push`'s new `once`: its reads
  but the `With`s that write it), makes the record in the list's room when
  it is held once and has room, and as before otherwise. Made in the pass
  that puts short blocks in place of jumps to them, so a `with` in a flow
  put in place and the `add` after it in the caller fuse too.
- **Integer pairs** (a pass over each block's operations): `IAndK` then a
  branch `==`/`!=` on what it gave, read nowhere else, is `BrAndK`
  (`x mod 2^n is k`); `IMulK` then `IAddK` of what it gave is
  `IMulAddK` (`3 * x + 1`), checked as the two are, made only when the two
  have one unwind.
- **The round of a `repeat while` counted in the branch back to it**
  (`BrICmpKTick`): a `BrICmpK` whose place when true starts with `Tick`
  makes the tick itself and goes on after it; past the limit it fails with
  the `Tick`'s message (read from the `Tick`, which stays for the other
  ways into the block) and unwind.
- **A field of a record copied out of a block, read once**: `Boxed24` or
  `BoxedN` then a copy of a field of it is that field read from the block
  (`Boxed8`/`Boxed24`/`BoxedN` at the field's offset).
- **A switch on a constant**: `SwitchOption` on a choice its block just
  wrote with `Word` (a flow put in place that gives `small`, then `when` on
  it) is a jump.
- **A lane without `Deep`.** A flow with `Deep`s holds every block twice
  in its operations, the second time without them; a frame runs the
  second lane when the most levels any `Deep` of the flow looks below it
  is within the limit at the depth it starts at (`Code::start`). The
  depth does not change while a frame runs (a call gives it back), so a
  `Deep` that passes once passes every time. `Switch` and `SwitchText`
  carry the lane's first block (`base`); `SwitchOption`'s tables are
  made for each lane; a failure's unwind is found by its place as before.
- **WebAssembly at `opt-level = "z"`**: `Text`'s first 16 bytes read as
  `[u32; 4]`/`[u64; 2]` by `transmute` (no closures, no slices), `as_str`
  and `char_len` always inlined, `Layouts::get` inlined, pairs of words
  compared word by word, Euclid's division and remainder by a constant
  written out.

**Tried and dropped.**

- Taking `Deep` out of the loop alone gave `fib` -0.6%, `records` -1.2%,
  `choices` -0.5%, `descend` +1.2% (noise): the processor guesses those
  dispatches right. Kept (the second lane costs the memory of a flow's
  operations once more, for flows with a `Deep` only, and nothing at run
  time), but it is not where the time went.
- LLVM's tail duplication of the dispatch (`-tail-dup-pred-size`,
  `-tail-dup-succ-size` at 1,000): the binary came out of the same size,
  with the dispatch still in one place. Not portable to WebAssembly
  either.
- `rem` fused with its branch was dropped in T23 for `collatz` (10% more
  cycles); `BrAndK` here takes the result out of memory as well and gives
  `collatz` -35%, so the earlier loss was the shape of that operation,
  not the fusion.
- Copies of 33-64 bytes as two `[W; 4]` values: LLVM put them through the
  stack (a 32-byte load of two 16-byte stores, which the processor cannot
  forward); `ptr::copy` of a known size does not.
- The playground's profile at `opt-level = "s"` (or `prom` alone at 3):
  measured, not made (below): it is a choice of download size.

**Counted.** Operations run: `fib 20` 95,128 → 84,182 (no `Deep`);
`collatz` 6.4 → 4 a round of its walk; `records` 13 → 11 a body moved;
`loops` 8 a round, unchanged but one fewer value through memory.

**Measured** (Apple M1 Max, release build; `origin/main` at 0.11.0 and
this branch alternated, three series of the best of five, the best series
taken; other agents were building and benchmarking on the machine, load
average 7-10, so only bests are compared; Rust's time measured the same
day, best of 15; ms, and the ratio to Rust):

| program | Rust | `vm` before | `vm` after | change | `native` before | `native` after |
|---|---|---|---|---|---|---|
| startup | 4.0 | 5.9 | 5.9 | 0% | 7.0 | 6.7 |
| loops | 98.1 | 446.6 (4.6x) | 371.5 (3.8x) | -17% | 123.3 | 122.8 |
| collatz | 140.4 | 3,157.3 (22.5x) | 2,047.5 (14.6x) | -35% | 233.4 | 233.8 |
| fib | 22.1 | 326.7 (14.8x) | 285.5 (12.9x) | -13% | 35.9 | 36.0 |
| lists | 58.9 | 234.8 (4.0x) | 224.2 (3.8x) | -5% | 60.0 | 58.4 |
| records | 14.8 | 569.5 (38.5x) | 475.6 (32.1x) | -16% | 35.6 | 35.7 |
| tables | 271.7 | 375.1 (1.4x) | 348.0 (1.3x) | -7% | 264.2 | 267.2 |
| text | 111.4 | 647.6 (5.8x) | 600.1 (5.4x) | -7% | 203.6 | 202.6 |
| choices | 50.3 | 443.5 (8.8x) | 401.0 (8.0x) | -10% | 81.1 | 79.7 |
| scan | 83.5 | 288.3 (3.5x) | 265.1 (3.2x) | -8% | 79.5 | 76.8 |
| descend | 14.1 | 385.0 (27.3x) | 306.3 (21.7x) | -20% | 55.8 | 56.5 |
| names | 174.0 | 377.9 (2.2x) | 361.4 (2.1x) | -4% | 239.6 | 241.2 |

(`startup` and `lists` from a second run of nine a series, 60 runs each
for `startup`: the first had them at +9% and +1% from the machine's load.)
`native` does not use these operations; its times are the same within
the noise (-3.4% to +1.3%). `prom check --selfhost selfhost` on `vm` (best
of nine, three series alternated): `--no-cache` 88.4 → 86.2 ms, warm 33.3
→ 33.3 ms (the selfhost front end's work is mostly the kernel's: texts,
tables, records made). Each fusion alone, measured on the way (two series
of three): records made in the list `records` -20%, `scan` -5%; copies
without loops and the constants of `Words` `descend` -11%, `scan` -4%;
fields read from a block `descend` -5%, `choices` -5% (with the constant
switch); `BrAndK`, `IMulAddK` and the tick `collatz` -35%, `loops` -12%;
the operation read in place -2 to -7% on nine programs and +4-7% on
`records` (kept: its loop loads the operands of four branches after each
dispatch now).

**WebAssembly** (the playground's build as `playground/build.sh` makes
it, `opt-level = "z"` then `wasm-opt -Oz`, run in Node 22 in one process,
a tenth of each size, best of five after one run, two series):

| program | before | after | change |
|---|---|---|---|
| loops | 77.1 | 59.6 | -23% |
| collatz | 264.5 | 209.0 | -21% |
| fib | 39.1 | 35.7 | -9% |
| lists | 34.8 | 31.8 | -9% |
| records | 68.7 | 62.1 | -10% |
| tables | 98.8 | 78.8 | -20% |
| text | 206.6 | 120.3 | -42% |
| choices | 55.7 | 45.0 | -19% |
| scan | 51.1 | 35.7 | -30% |
| descend | 71.8 | 53.3 | -26% |
| names | 101.0 | 81.9 | -19% |

The `.wasm` file: 1,482,397 → 1,499,991 bytes (+1.2%), 493,755 → 496,336
compressed with brotli (+0.5%). The same build at `opt-level = "s"` was
measured too: `tables` 55, `names` 58, `lists` 25, `descend` 42, `text`
100, `scan` 33, `fib` 32 ms (another 10-30% on the programs whose work is
in the kernel, Rust's own hashing and sorting), for a file of 1,806,158
bytes, 559,026 with brotli (+12.6%). Not made: the profile was chosen for
a small download, and that trade is the project's to make, not this
ticket's.

**What is left.** The dispatch itself (one `match` the processor guesses
from history; threaded code needs computed jumps or guaranteed tail
calls), which keeps branchy code (`collatz`'s `rem` test, `fib`'s
returns) at 10-20 cycles an operation; calls (`fib`, `descend`: a frame
pushed, the values given copied, where to come back kept: some 60
instructions each); records copied into and out of frames (`records`: a
body read from the list into the frame, then into the next list); and
blocks made and freed (`descend`'s results).

**Risks.** The new operations repeat what the ones they fuse do; each is
taken both ways by the tests below, against the dynamic virtual machine.
`WithPush`/`RecordPush` write the list's new length before the item (the
item is written before anything reads the list); a record pushed this way
is never in the frame, which relies on `Push`'s `once` (no other read of
its register, unwinds included). The lane without `Deep` relies on the
depth not changing while a frame runs; every path that changes it (`Call`,
`t_call`, `Ret`, failures) gives it back before the frame's next
operation. `copy_bytes` of 16-64 bytes relies on its two places being the
same or apart, as every caller's are.

**Tested.** `runtime::tvm::tests` gains `t30ops` (the fused operations:
Collatz's walk, a bit test, records made in their lists with and without
room and with a text field, a switch on a constant choice of a flow put in
place, fields read from a block, a record with one text copied) and
`t30_tick` (`repeat while` past its limit through the fused tick, a list
held), on generated values and at their edges (`3 * x + 1` at and past the
largest integer, the least integer), against the dynamic virtual machine,
and under Miri; `tests/fixtures/offline/fused.prom` (the same on every
engine, through `tests/engines.rs`: Collatz's walks, `3 * x + 1` past the
largest, records made in their lists, a list held twice, fields of a
holder, flows put in place at 900 levels and past the limit).
The whole suite (`cargo build -p prom-rt --release && cargo test
--workspace`); `tvm::tests::miri` under Miri (Stacked and Tree Borrows,
`-Zmiri-strict-provenance`, and with `PROM_BLOCK_CACHE=1`
`-Zmiri-disable-isolation` for the arena), `typed::` under Miri (Stacked
and Tree Borrows, and with the arena); `--selfhost=compare`, `check` and
`test --offline`, `native` and `vm`, cold, warm and `--no-cache`, on every
example and `selfhost/` (120 runs, no difference, the same output on both
engines); every offline fixture on all five engines (the same output);
`scripts/bench.py` on all five engines (every checksum Rust's);
`scripts/native-smoke.sh`; `scripts/bench-selfhost.py --threshold 1.5`
(0.33 of the baseline); fmt; clippy by default, without default features
and for the playground in WebAssembly; `playground/build.sh`.

### 6.31. Calls on `native`, measured, not changed (T31, PROM-89)

T31 was to make flow calls cheaper on `native` (Apple M1 Max), where
`descend` had the worst ratio to Rust of the bench programs (about 46-48
ms against 12-13.5, 3.6-3.9x; `records` 2.3x, `collatz` 1.6x, `fib` 1.5x,
`loops` 1.3x). It measured where a call's time goes and found that the
call itself costs little. Two prototypes that took out what the profile
did point at gained 1-2% on `descend` and were not kept. No code changed.
This section records the measurements, so that the next ticket starts
from them.

**Profiled first** (`samply` at 8,000 samples a second, `PROM_PERF_MAP=1`
and `PROM_NATIVE_DUMP`, each sample given to its instruction of the code as
it ran; `descend` at ten times its size with `max_repeat` raised, 25
million calls):

- `sum` had 25% of the samples, `primary` 25%, `product` 24% and
  `make_cursor` 21%. `make_cursor` stores 2.75 million texts of 24 bytes
  into lists: that is the program's shape.
- In the three flows of the parse, the samples sit on loads:
  - the items of `codes` and `values` (a text of three words, an
    integer): 12-13% of each flow;
  - the values given on the machine stack at the entry. Of the seven words
    of arguments, four go in registers after the four words every flow's
    code takes first (the context, the `Env`, the depth and `out`); the
    spot's three words go on the stack;
  - the registers spilled before a call;
  - the frame pointer's pair, popped at each exit.
- Two costs were specific (below): the chain of moves of the stack
  pointer at each entry and exit, and a float conversion kept in a 16-byte
  slot.

**Measured: what a call costs.** These builds took out or changed one part
of a call, or of the program. They are not sound and were for measuring
only. Each build ran in its own project folder. The table gives `descend`,
best of three series of five runs, in ms (or at ten times its size where
noted):

| change (not kept) | `descend` | gain |
|---|---|---|
| none (main) | 47.3; 458 at ten times | |
| no depth check at the entry, no failure read after a call, no `deep` | 446 at ten times | 2.7% |
| any one of those three alone | 46.8-48.0 | within the noise |
| flows that run flows put in place as the only call of a loop (`primary` in `product`, then that in `sum`): 40% fewer calls run | 449 at ten times | 2%; on `vm` 300 → 285 ms, 5% |
| the arguments given in the reverse order (the spot in registers, the cursor on the stack) | 47.7 against 48.0 | within the noise |
| no count of the blocks on the arena's lists | 47.6 against 47.3 | none |
| 16 more stores at each entry | +10% | for scale |
| the same program with `errors` an integer (no list) | | 6% |
| the same program with `expr` without `kind`: `parsed` then fits in 64 bytes and is kept in place | | 12% |
| the same program with `codes` as integers | | 13%, mostly `make_cursor` |

A call's own work takes about 1 ns, three cycles of this machine, out of
the 14 ns each call of the parse takes. That work is saving registers,
passing the arguments, checking the depth and the failure, finding the
callee through its `Env`, and returning. A machine this wide runs it
alongside the rest of the call. The time goes on what each call does with
the program's values:

- a `parsed` block made, written, read and freed;
- a spot record and its list given and dropped;
- texts read and compared.

The program in Rust keeps all of this in registers, and its codes are
bytes.

**The two specific costs, prototyped.**

- **The chain of moves of the stack pointer.** Cranelift 0.138 saves the
  registers calls keep with pushes, each of which moves the stack pointer
  (`stp x27, x28, [sp, #-16]!`, five or six of them in the parse's flows).
  It then makes the rest of the frame with `sub sp`. Each exit gives the
  frame back and pops the registers the same way. That is a chain of six
  or seven dependent moves before the first load of a value given on the
  stack, and again before the return. A prototype rewrote the entry and
  exits after Cranelift, in the same number of instructions: one `sub`,
  the registers stored and loaded at offsets from the frame pointer, and
  one `mov sp, x29`. It found Cranelift's exact shape in 317 of the
  selfhost front end's 326 flows. Alone it made `descend` about 1.5%
  faster (458 → 455 ms at ten times its size, in noisy series).
- **A float conversion kept in a 16-byte slot.** `at > cur.size` compares
  integers as floats (they may not be exact). Cranelift made `cur.size`'s
  conversion once, at the entry. The register allocator then kept it
  across the calls in a 16-byte slot: stored on every path through the
  entry and read again after each call. This was 6-8% of `primary`'s and
  `product`'s samples. A prototype made the conversion again where it is
  used after a call, as §6.29 does for constants.
- **Both together** made `descend` faster in every series: 46.1 → 45.5 ms
  (3.91x → 3.86x Rust), 46.8 → 45.9 in four more series, and 435 → 428 ms
  at ten times its size. Every other bench program on `native` was the
  same within the noise.
- On `vm`, whose code was unchanged, the binary's new layout made
  `descend` 2.4% slower and `collatz` 1.6% faster. A build that differed
  only in how the passes were written moved the slowdown to `records` and
  `text`.

**Why the code was not kept.** A 1-2% gain on one program does not pay for
what it costs:

- rewriting Cranelift's machine code after the fact, tied to the exact
  shape 0.138 emits its entries and exits in (a later Cranelift would
  silently skip the rewrite);
- unwind information that is no longer exact inside the entries and exits;
- a change of the cache's formats.

The conversion pass alone is small and sound, but its share of the gain
is within the noise of a single series. It can be taken up again if a
program shows a float kept across calls in a hot loop.

**Pitfalls met while measuring.**

- **The address base of code made at run time.** The profile gives these
  addresses from the first flow's entry, not from the start of the folder
  of code. Read from the wrong base, each sample fell on an instruction 60
  bytes before its own, and the first experiments were chosen from that
  reading. Checking the profile's own symbol table (`nativeSymbols`)
  against `PROM_PERF_MAP` gives the right base.
- **The project's own `.prom-cache/` mixes builds.** The compiled code of
  a project is kept in its folder as well as in `PROM_CACHE_DIR`. Builds
  run in the same folder, even with different user caches, load each
  other's code unless a cache version changes. The first round of
  experiments did this and showed nothing. A/B runs of different builds
  need a copy of the project for each build.

**Recommended next step.** On `native`, the cost is the work each call
does on values, not the call sequence:

- a boxed record of 88 bytes holding a text (`parsed`, with `expr.kind`),
  made, written, read and freed on every call;
- texts used as codes, three words to load and compare where Rust reads a
  byte.

The levers are therefore:

- keep records that hold a text in place. That means a larger limit than
  64 bytes, or results built in the caller's frame;
- make short texts cheaper to hold, copy, compare and drop.

Both change layouts for every engine and should be measured on every
program, `records`, `scan` and the selfhost front end first.

**Tested.** Nothing shipped. The prototypes passed the whole suite,
`--selfhost=compare` (`check` and `test --offline`, `native` and `vm`,
cold, warm and `--no-cache`, every example and `selfhost/`), every offline
fixture on all five engines, `scripts/native-smoke.sh`,
`scripts/bench-selfhost.py --threshold 1.5` and `scripts/bench.py`'s
checksums before they were withdrawn.

### 6.32. Records holding texts kept in place, as built (T32, PROM-90)

T32 takes the lever §6.31 left: `descend` on `native` was 3.8-3.9x Rust
(about 46-48 ms against 12), its time on the work each call does with
values, above all a boxed record of 88 bytes holding a text (`parsed`)
made and freed on every call, and texts used as codes. The aim was the
program as written, not a rewritten benchmark. The code is in
`src/typed/layout.rs` (the limit), `src/runtime/tvm/tnative/codegen.rs`
(native code), `src/runtime/tvm/ops.rs` and `src/runtime/tvm.rs` (the
typed virtual machine). TIR, ownership and the verifier are unchanged:
records holding texts were already kept in place up to 64 bytes of fields
(`token`, two texts and two integers, §3.10), each field's ownership
followed on its own (`DropField`, `Part`, §4.6), so a larger limit needs
no new rule.

**Profiled first** (`samply` at 8,000 samples a second, `PROM_PERF_MAP=1`
and `PROM_NATIVE_DUMP`, each sample given to its instruction; `descend`
at twenty times its size, 5 million groups, `max_repeat` raised):

- `primary` 26% of the run's thread, `sum` 26%, `product` 24%,
  `make_cursor` 21%; no call of the kernel shows.
- In the three flows of the parse no instruction dominates: the loads of
  `codes`' items (three words each, about 10% of each flow), the stores
  of the 11 words of each `parsed` block, the arena's free list, the
  entry and the exit.
- `make_cursor`'s samples are on the stores of its 2.75 million texts of
  24 bytes into `codes` (and their integers into `values`): memory, not
  code.
- **Short texts are already cheap to handle.** A text of at most 14 bytes
  is kept in the value (§3.10): `"int"` is never allocated, `c is "int"`
  is two words compared with constants inline (§6.21), and copying or
  dropping it is one load of its data word and a branch. What a code
  costs against Rust's byte is its size: 24 bytes an item, 66 MB of
  `codes` at the bench's size against Rust's 2.75 MB.

**Why records of 80 bytes were slower before.** §6.23 and §6.25 tried
keeping records of up to 80 bytes of fields in place and found `descend`
the same or 10% slower; the 88-byte record "copied through `out`" was
blamed. Built again on 0.11 (`IN_PLACE_BYTES` 80 alone), `descend` was
11% slower on `native` (46.6 → 51.8 ms) and 8% on `vm` (295 → 319 ms).
Its profile put 16% of all samples on one load in `primary`: the record
was made in the frame by storing a word of zeros, then the `ok` byte
over it, then copied word by word to `out`; the load of the word that
holds the byte came a few instructions after the byte's store, and a
load that covers a narrower store still on its way to the cache waits
for it (store-to-load forwarding fails on Apple's cores, and on most
others). A second load of the same kind, in another path of `primary`,
had 4%. The copy to `out` itself (11 loads, 11 stores) was the rest.

**What was built.**

- **Records of up to 80 bytes of fields kept in place**
  (`IN_PLACE_BYTES`, 64 before): `parsed` (a yes/no, `spot` of an
  integer and a list, `expr` of a text and two integers, each with its
  `extra` word: 73 bytes) is now in the caller's frame, given back
  through `out`, its text and its list counted field by field as any
  record kept in place.
- **Words of narrow values written once** (native code,
  `Gen::record_body`). A word of a record that holds values narrower than
  a word (a yes/no, an optional yes/no, the bytes a field left out has)
  is put together in a machine register (its constant bytes, then each
  value shifted into place) and stored once, instead of a word then the
  bytes over it. No load then waits for a byte's store.
- **A record given back at once made where the caller asked for it**
  (native code). When a block's last instruction makes a record kept in
  place and the block gives that register back (`r = record {..}` then
  `ret r`), the record is written straight to `out`, not to the frame
  and then copied. Every value the record is made of is read before
  anything is written (as before), so one may even live in the caller's
  room.
- **The typed virtual machine** (§6.22, §6.30) had the same records
  copied more: `left.next.at` became a copy of the 24-byte `spot` and
  then of the integer, `left.node.value` of the 48-byte `expr` then the
  integer, and dropping a `spot` or an `expr`, and the `extra` word of a
  record changed field by field, went through the layouts' general code
  or the slow path. Now a field of a field copied just before and read
  only there is copied from where it is (one operation); `Dup` and
  `Drop` of a value with up to three blocks, texts or `extra` words (and
  `DropField` of such a field) are one operation per pointer
  (`DupBlock`, `DropBlock`, `DupText`, `DropText`, and a new
  `DropExtra`, whose rare non-null case is a call out of the loop).
- Cached formats: the layouts changed and native code is generated
  differently, so the cache's entries are `prom-cache 12` and the native
  code's fingerprint `typed-native flow 12`; kept TIR's format (4) is
  unchanged (its entries name the build of prom).

**Measured** (Apple M1 Max, release builds of `origin/main` at cbba23f
and of this branch, `scripts/bench.py --engines native,vm --runs 5
--no-selfhost --no-build`, the two alternated three times, best of the
fifteen runs of each; each run of `bench.py` copies the programs and uses
a user cache of its own, so no build loads the other's code; the machine
was shared with other agents building, testing and running Miri; ms, and
the ratio to Rust):

| program | Rust | `native` before | `native` after | `vm` before | `vm` after |
|---|---|---|---|---|---|
| startup | 3.0 | 5.0 (1.7x) | 5.4 (1.8x) | 4.8 (1.6x) | 5.1 (1.7x) |
| loops | 91.0 | 118.3 (1.3x) | 118.1 (1.3x) | 356.6 (3.9x) | 356.5 (3.9x) |
| collatz | 136.9 | 226.0 (1.7x) | 225.9 (1.7x) | 1,950.7 (14.2x) | 1,933.2 (14.1x) |
| fib | 20.7 | 32.0 (1.5x) | 31.9 (1.5x) | 277.2 (13.4x) | 279.4 (13.5x) |
| lists | 53.6 | 52.3 (1.0x) | 53.0 (1.0x) | 214.5 (4.0x) | 214.0 (4.0x) |
| records | 13.5 | 32.4 (2.4x) | 32.4 (2.4x) | 454.4 (33.7x) | 452.6 (33.5x) |
| tables | 256.4 | 243.1 (0.9x) | 240.7 (0.9x) | 330.6 (1.3x) | 328.8 (1.3x) |
| text | 105.8 | 173.2 (1.6x) | 175.6 (1.7x) | 581.6 (5.5x) | 598.0 (5.7x) |
| choices | 45.5 | 65.6 (1.4x) | 65.4 (1.4x) | 386.1 (8.5x) | 381.5 (8.4x) |
| scan | 73.4 | 58.8 (0.8x) | 57.9 (0.8x) | 249.8 (3.4x) | 245.3 (3.3x) |
| descend | 12.2 | 46.9 (3.8x) | 40.8 (3.3x) | 295.9 (24.3x) | 269.4 (22.1x) |
| names | 166.4 | 228.9 (1.4x) | 225.7 (1.4x) | 348.4 (2.1x) | 347.2 (2.1x) |

`descend` is 13% faster on `native` (3.8x → 3.3x Rust; 14% in an
earlier round of the same three series) and 9% faster on `vm` (10%).
`scan` is the same or a little faster on `native` (1.5% here, 7% in the
earlier round, its main's runs the noisiest): its `end_of` gives back a
record made by its last instruction, now made in `out`. The other
programs on `native` are the same within the noise; `text` is 1-1.5%
slower in both rounds, at the edge of it. `startup` is 0.1 ms slower
timed alone, alternated, best of 100 (4.8 against 4.9 ms on `native`, 4.7
against 4.8 on `vm`); the table's 0.4 ms is its row, first of each round,
on a busy machine. On `vm`, `text` is 2-3% slower and `fib` about 1%
slower in every series, though neither has a record whose layout changed
and their operations are byte for byte the same (written out with
`PROM_OPS_DUMP` and compared): a build of this branch with
`src/runtime/tvm.rs` and `src/runtime/tvm/ops.rs` exactly as on main was
as slow (`text` 596 ms against main's 579 and this branch's 594), so it
is where the binary's code falls after the other changes, as §6.31 found
of `descend` and `collatz`. It is reported, not chased.

| `prom check --selfhost --no-cache selfhost` (alternated, best of 21 and 15) | before | after |
|---|---|---|
| `native`, user cache filled | 27.3 ms | 27.5 ms |
| `vm` | 79.5 ms | 80.2 ms |

The selfhost front end is the same: its records between 64 and 80 bytes
of fields are now in place, which neither helps nor costs it.
`scripts/bench-selfhost.py --threshold 1.5`: 0.29 of the baseline.

**Tried and dropped.**

- **Records of 80 bytes in place without the two changes of native
  code** (above): 11% slower on `native`, 8% on `vm`. Not kept alone.
- **Short texts made cheaper.** Not built: the profile does not support
  it. Short texts are already kept in the value, compared inline and
  copied and dropped for a load and a branch; what `descend` pays for its
  codes is 24 bytes an item in memory. A smaller text (16 bytes, say)
  would change the layout every engine, the kernel, the cache's images
  and `prom build`'s runtime read, and would keep fewer bytes in the value
  (6 or 7 instead of 14), so more of the texts of `text`, `names`, `scan`
  and `tables` would be allocated. §6.31's measure, the same program with
  integers for codes, bounds what it could give: 13%, mostly
  `make_cursor`.
- **Choices with fields whose options hold texts kept in place.** Not
  built: their pointers would depend on the option (§6.25's risk), a
  change of every copy, drop and image, and no bench program or profile
  of the selfhost front end shows a choice with fields where it would
  pay; `descend` has none.
- **The result variable made in `out`** (`left` of `product` and `sum`,
  given back at every exit, copied there: 11 loads and 11 stores per
  call). Not built: a register would have to live in the caller's memory
  for the whole flow, which every read, write, spill and unwind of the
  code generator assumes is the frame, and the caller's room must then
  never be one the flow reads its inputs from.

**What is left.** `descend` (3.3x): the codes' 24 bytes an item
(`make_cursor` about a quarter of the run), the copies of `left` to `out`
at each exit, the float conversions of `at > cur.size` (§6.31), and the
entries and exits. `records` (2.4x) and `choices` (1.4x): as §6.25-§6.26
left them.

**Risks.** A record of up to 80 bytes of fields is now copied where a
block was shared: a `set` of a whole record, a list's item (a list of
`parsed` is 88 bytes an item, not 8), `with` on a record held twice. A
program that keeps many such records in lists, or passes them around
whole without reading them, may be slower than with a block; the bench
programs and the selfhost front end are not. Frames grow (`primary` of
`descend` from 1,168 to 1,568 bytes; still on the machine's stack,
§6.24). The record made in `out` relies on every value being read before
anything is written, which `record_body` does by construction, and on
the record being the flow's result type exactly. A word put together in a
register relies on the bytes a given value covers being zero in the
record's constant bytes, which holds because only a field left out has
bytes there. The cache's formats changed (`prom-cache 12`, `typed-native
flow 12`): entries of earlier versions are misses.

**Tested.** `tests/fixtures/offline/held.prom` (new) on every engine: a
recursive descent giving back `parsed` from every call, failing at each
kind of error; records of 73 bytes in lists and a table, compared with
`is`, changed with `with` (a field holding a text longer than 14 bytes, a
nested record holding a list); a record of exactly 80 bytes with an
optional text left out, given and `missing`; one a byte over (boxed);
one in an optional field; a flow failing while it holds two of them;
records given as inputs and given back as results (JSON). The typed unit
tests gain `parsed`, an 80-byte and an 81-byte record, an optional
`parsed`, and lists and tables of them, in every property they check
(layouts, round trips, `is` against `==`, copies and drops, `from_dyn`
against `conform`, images), under Miri with Stacked and Tree Borrows;
`tvm::tests::miri_flows_run_typed` runs a recursive descent of 73-byte
records holding a text and a list (made in `out`, changed with `with`, a
flow ending early with one held), under Miri with Stacked and Tree
Borrows. `tests/fixtures/typed/own.prom`'s `big` gains a field to stay
boxed (what its tests are about). The whole suite; `--selfhost=compare`,
`check` and `test --offline`, `native` and `vm`, cold, warm and
`--no-cache`, on every example and `selfhost/` (120 runs, no
difference); every offline fixture on all five engines (64 comparisons
with the tree interpreter, no difference); `scripts/native-smoke.sh`;
`scripts/bench-selfhost.py --threshold 1.5`; `scripts/bench.py` on all
five engines, every checksum Rust's; clippy by default, without default
features and for the playground in WebAssembly; the playground built.
x86_64 was not run here (the code uses no instruction of either
machine; CI runs it).

### 6.33. Ranges, loops and failing paths in native code, as built (T33, PROM-93)

T33 was to make `records` faster on `native` (Apple M1 Max), the bench
program with the worst ratio to Rust after `descend`: about 32-34 ms
against 13-15 (2.3-2.4x). Each of its 10,000 rounds runs `step` on 1,000
records of five integers (a `body`) and adds the result to a new list.
`step` is already put in place in `main`'s loop (§6.26), so the run is one
loop of `main`. The code is in `src/runtime/tvm/tnative/codegen.rs`. TIR,
ownership, the verifier and the typed virtual machine are unchanged.

**Profiled first** (`samply`, `PROM_PERF_MAP=1`, `PROM_NATIVE_CLIF` and
the disassembly of the code as it ran, each sample given to its
instruction, minding the code's address base, §6.31; `records` at ten
times its size). Because wall time on this busy machine moves by 5-10%
from run to run, every decision below was also taken on the cycles and
instructions `/usr/bin/time -l` counts for the process, which move by
under 1%:

- `main` had 87-90% of the samples and the arena's `free_block_of` 7-9%
  (freeing the round's old list). No kernel call showed in the loop.
- In `main` no instruction dominated. A body took about 67 instructions
  and 8.6 cycles (Rust: about 23 and 3.9). At almost eight instructions a
  cycle, the loop was bound by how fast the core takes in instructions,
  not by any one of them, so it pays to cut instructions and taken
  branches.
- Each body spilled three registers to the frame and read them back.
  The values were the list being built and the fields of the body, and
  they were never needed in the frame on the hot path. The cause was the
  failure paths: an overflow check (`b.x + b.vx`) that fails calls the
  kernel to say so (`K::Fail`), then unwinds, which needs what the loop
  holds. A value live across a call, even a call on a cold path, is kept
  by the register allocator in a register that calls keep, or spilled and
  reloaded around the loop.
- `x < 0 or x > 10000` was two comparisons and two branches, each in a
  block of its own.
- A round of each loop took two taken branches where one would do. Every
  loop's head branched into the body when true; Cranelift lays out a
  branch's second target right after it (unless the first reaches it),
  so the body sat after the exit and was jumped to.
- The fast path of `add ... to` (room left, list not shared) was jumped
  to. The code of each record's `extra` word, null for every `body`, sat
  inline between the field copies.
- Overflow checks: on aarch64 Cranelift does not fuse a branch on
  `sadd_overflow`'s flag with the add (`adds`, `cset`, `tst`, `b.ne`, where
  `uadd_overflow` and the multiplications' flags do fuse). They are
  language semantics and stay. A cheaper form tried here gave nothing
  (below).
- Each round also checks the depth (`Deep`, §6.24) and the list's
  capacity. Both are a few instructions that the core runs alongside the
  rest.

**What was built.**

- **What a failing check unwinds is written to the frame before the
  failure is told** (`Gen::check`). A failing check of a flow that holds
  something now writes those registers to the frame first, then calls
  `K::Fail`, then unwinds from the frame (`K::Unwind`, a cold block per
  unwind). No held value then lives across a call on the failing path,
  and the loop keeps them in registers that need no save. Checks whose
  two numbers are constants (overflow: the failure and no numbers) share
  one cold block per unwind and failure, so the code does not grow by a
  spill block per check. A check whose numbers are made at run time (an
  item's position) has a block of its own. A flow compiled without a
  frame, or holding nothing, is as before. `records` -5.5% in cycles on
  its own.
- **A range tested with one comparison** (`Gen::range_test`). Two exact
  comparisons of one integer with constants, the second alone in its
  block with both going to one place (`x < 0 or x > 10000`, `x >= 0 and
  x <= 9`, either order, strict or not), become `x - lo` compared
  unsigned with `hi - lo` and one branch. The second block stays for any
  other way into it. This is done only when the second block holds
  nothing but its comparison (and maybe the constant), and nothing else
  reads what it writes.
- **Loops laid out with their body first** (`loop_heads`, `Gen::term`). A
  loop's head that goes on into the body when its condition is true
  branches on the inverted condition to leave the loop. The body is then
  laid out next, and a round takes one branch, the jump back. Cranelift's
  optimizations fold the inversion into the comparison, so this is done
  only for flows Cranelift optimizes (`at_speed`, or
  `PROM_NATIVE_OPT=speed`). It accounts for `collatz`'s 8%.
- **`add ... to` with its slow path out of the way** (`Gen::push`). The
  two checks are inverted (shared, or full) and branch to the slow path,
  now a cold block. The fast path falls through.
- **The `extra` word's code out of the way.** The copy and the drop of a
  record's `extra` word are cold blocks behind their null test.

**Tried and dropped.**

| change (not kept) | measured | why dropped |
|---|---|---|
| the spill before `K::Fail` in every failing block, each its own | `records` -5%; `text` +1.8%, `scan` +2.2% (cycles) | the code grew in loops with many checks; replaced by blocks shared per unwind |
| one shared block per unwind with the failure and its numbers as block parameters, flows holding nothing included | `fib` +12%, `collatz` +8% | the numbers kept live to the shared block cost registers on hot paths |
| merging block parameters that always hold the same value (Cranelift's `remove_constant_phis` misses them) | `lists` +3%, `scan` +10% | slower |
| the same, only for parameters equal on every edge | fewer instructions, the same cycles; `lists` slower | no gain |
| the list's length kept in a variable while adding to it in a loop | `records` about 20% slower | the variable lived across the slow path's call |
| the range test's branch the other way round | `records` +10 million instructions, the same cycles | no gain |
| an overflow flag widened before its branch, for a fused test | the same code | Cranelift folds it back |

**Results.** These are wall times, best of three alternated series of
five runs each, in ms, against main 9bad5c2 on a busy machine. Rust is the
best of all runs:

| program | Rust | `native` before | after | `vm` before | after |
|---|---|---|---|---|---|
| startup | 2.9 | 4.8 | 4.8 | 4.6 | 4.7 |
| loops | 89.0 | 116.4 | 116.1 | 350.4 | 351.1 |
| collatz | 133.8 | 221.5 | 203.2 (-8%) | 1889 | 1953 (+3%) |
| fib | 20.2 | 31.1 | 30.9 | 277.6 | 274.5 |
| lists | 51.4 | 51.2 | 50.3 | 207.5 | 209.4 |
| records | 13.1 | 31.9 (2.4x) | 28.5 (2.2x, -11%) | 445.2 | 447.1 |
| tables | 253.7 | 238.7 | 242.8 | 327.5 | 326.7 |
| text | 103.6 | 169.8 | 167.8 | 583.5 | 583.1 |
| choices | 41.7 | 61.0 | 58.2 (-5%) | 374.7 | 367.5 |
| scan | 66.6 | 50.9 | 51.1 | 235.2 | 236.2 |
| descend | 11.4 | 39.2 | 37.6 (-4%) | 264.8 | 260.2 |
| names | 165.2 | 226.0 | 221.9 | 347.0 | 345.6 |

In cycles (best of three series of five runs each), `records` went from
96.7 to 85.2 million (-12%) and from 702 to 612 million instructions.
`collatz` went from 703 to 647 million cycles and `text` from 528 to 522.
`lists` and `scan` stayed the same (152-154 and 149-150). Native
`tables`' 1.7% is within its noise: its series overlap. `vm`'s `collatz`
was 2-3% slower in each series although the typed virtual machine's code
did not change. That comes from where the binary's code falls, as with
`text` and `fib` in §6.32. `records` is still 2.2x Rust. What is left is
the overflow checks' unfused flags (three adds a body), freeing the old
list's blocks (`free_block_of`, 7-9%), the depth and capacity checks,
and making each record, where Rust updates the record in place.

**Risks.** The range test relies on `int_test` accepting only exact
integer comparisons (`ICmp` with `exact`, an `Integer` register held in a
variable): a comparison made as numbers (§6.21) is left alone. It also
relies on the second block's writes being read nowhere else (counted by
`reg_uses`). The failing path's new order (spill, tell, unwind) relies on
`K::Fail` touching neither the frame nor the registers the unwind drops,
which it does not. It also relies on the unwind reading the same frame
slots `Gen::unwind_block` fills. Loops are found from TIR's block order
(a latch is a predecessor at or after the head), which lowering
guarantees, and a wrong guess only changes the layout. The cache's
formats changed (`prom-cache 13`, `typed-native flow 13`): entries of
earlier versions are misses.

**Tested.** `tests/fixtures/offline/ranges.prom` (new) runs on every
engine. It covers:

- the bodies moved;
- every form of range (outside, inside, constants on the left, strict,
  an upper bound alone, a range that is never and one that is always
  true);
- counted ranges;
- overflow failing in a loop that holds a list, a record and a text;
- an item missing in a loop;
- records with an `extra` word added to lists;
- a shared list added to.

Two of its tests fail on purpose, alike on every engine. The checks that
ran:

- the whole suite, through `scripts/temp-check.sh`;
- `--selfhost=compare`, for `check` and `test --offline`, on `native` and
  `vm`, cold, warm and `--no-cache`, on every example and `selfhost/`: 120
  runs, no difference;
- every offline fixture on all five engines: 68 comparisons, no
  difference;
- `scripts/native-smoke.sh`;
- `scripts/bench-selfhost.py --threshold 1.5`;
- `scripts/bench.py` on all five engines, every checksum Rust's;
- clippy by default, without default features, and for the playground in
  WebAssembly.

No unsafe Rust changed, so Miri was not run. x86_64 was not run here: the
code uses Cranelift's portable instructions only, and CI runs it.

### 6.34. Results kept where the caller wants them, and records read where they are, as built (T34, PROM-94)

T34 was to make `descend` faster on `native` (Apple M1 Max). It was the
bench program with the worst ratio to Rust: about 37 ms against 11.4
(3.2x). It parses a list of 250,000 tokens (`make_cursor`) with a
recursive descent (`sum`, `product`, `primary`, `peek`), each level giving
back a `parsed`: 88 bytes, kept in the caller's frame since §6.32. The
code is in `src/runtime/tvm/tnative/codegen.rs`, with one kernel function
added in `src/runtime/tvm/tnative.rs` and `src/runtime/tvm.rs`. TIR,
ownership, the verifier and the typed virtual machine are unchanged.

**Profiled first** (`samply` with `PROM_PERF_MAP=1`, the code's
disassembly with each sample given to its instruction, `PROM_TIR_DUMP`,
and, for every decision, the cycles and instructions `/usr/bin/time -l`
counts for the process, which move by under 1% where wall time moves by
5-10%). At the bench's size the run took about 124 million cycles; Rust's
takes about 32 million, of which about 6 million start the process:

- About 10 million cycles start prom and load the cached code (a flow
  that does nothing, at `n` 1).
- `make_cursor` took about 37 million. Of those, about 22 million were
  page faults: its two lists hold 2.5 million items, texts of 24 bytes
  and integers, about 94 MB touched for the first time (about 5,900
  pages of 16 KB at about 1.15 µs each, measured alone). Rust's tokens
  are a byte each. The rest was the `add`s, two checks each.
- The parse took 65-67 million: about 175 instructions a call to
  `primary`, at close to 7 instructions a cycle, bound again by how fast
  the core takes in instructions (§6.33).
- In the parse, no single instruction dominated. What stood out: each
  flow's entry and exit (saving and restoring registers, about a quarter
  of `primary`'s samples, §6.31); `parsed` built in the callee's frame
  and copied, 11 words, into `out` at each `finish with`; the `spot`
  given to each call copied word by word into the callee's frame; the
  `cursor` (32 bytes) given to every call in four words and stored to the
  frame; each text comparison (`peek(...) is "*"`) making a yes/no that
  was tested again; each integer comparison made as numbers
  (`at > cur.size`, §6.21), its float register spilled around calls.
- The arena's `free_block_of` had about 3% of the samples.

**What was built.**

- **The result kept where the caller asked for it** (`home_reg`,
  `Gen::base`). A flow whose result is not a word (a record of more than
  a word, say) now keeps the register it gives back most often in `out`,
  the room its caller gave for the result, instead of in its frame.
  `finish with` that register copies nothing. A `finish with` another
  register copies it into `out` as before. When a kernel function reads
  the frame (an instruction run by the typed engine, a failure's unwind,
  the end of a flow run in place), the register is copied to its frame
  slot first and, after an instruction the typed engine ran, back.
  Flows that give a word, that run `together`, or that `yield` are left
  as they were. This is sound because nothing reads `out` but the flow
  until it ends: the caller's register given as `out` holds nothing while
  the call runs, an input that is that same register is copied to the
  frame before anything is written (below), and a flow that fails leaves
  `out` to nobody. `descend` -6% in cycles on its own.
- **Records of four words or more given by their address, and read
  there** (`by_address`, `read_in_place`). A record kept in place of 32
  bytes or more (`descend`'s `cursor`) is now given to a flow by its
  address, even when it would fit in the words left for inputs, as
  records over 80 bytes already were. A flow that only reads such an
  input (borrowed, never written) reads it in the caller's register,
  without copying it to its own frame. If the caller gave the same
  register as the input and as `out`, the input is copied to the frame
  first, on a cold path. How an input is given still depends on its type
  alone, so code compiled apart agrees (§6.24). `descend` -3.4% in
  cycles on top of the above.
- **A text comparison compiled with its branch** (`Gen::text_branch`). A
  block that ends with `a is b` (or `is not`) on texts, read only by the
  block's branch, now branches from each path of the comparison (both
  short: the words compared; a constant: its words; else the kernel)
  straight to where it goes, instead of making a yes/no that the branch
  tests again. -1.3%.
- **Runs of `add`s to one list with their room made once** (`push_runs`,
  `Gen::room`, `K::Room`). In a block, `add`s to one list with nothing
  between them that reads or writes the list (other instructions and
  `add`s to other lists may come between) are a run. The first checks
  once that the list is held once and has room for the whole run, and
  otherwise calls the kernel to make it so (`room_items`: the list grown
  or copied as `add`'s slow path does, for all the items at once); every
  `add` of the run then writes its item and the length. Each `add` still
  sets the length as it goes, so a failure in the middle unwinds the list
  as far as it got. The list's count is read whatever TIR's `once`
  says, as `add` does (a block that crossed into a dynamic value is held
  by the crossing too). `make_cursor`'s ten `add`s a
  round to each list became one check each: `descend` -6% in
  instructions, -1.5% in cycles.

**Tried and dropped.**

| change (not kept) | measured (`descend`, cycles) | why dropped |
|---|---|---|
| integer comparisons made exactly when the left side is within ±(2^53-1), else as numbers on a cold path, merged in one yes/no | +2.6%, 18 million more instructions | the merge added instructions and the float conversion was still made early and spilled |
| the same, each path branching straight to where it goes (as the text comparison) | the same cycles, 11 million more instructions | no gain |
| inlining flows that run flows (`product` into `sum`) | +10%, 22 million more instructions | the bigger flow spilled more; T31 measured `primary` into `product` at 2% |
| a bigger stack reserved for flows (`RESERVE_BYTES` 1 GB) | +4-5%; `make_cursor` alone +10% | more pages touched |

`at > cur.size` made with a constant instead of the cursor's size gave
about 2.8%: that is all an exact comparison could win there, and it
cannot be proved exact without knowing the list's length is below 2^53.

**Not built, and why.**

- Records whose type says they hold no other fields (closed records):
  without their `extra` word, `parsed` would be 64 bytes and its nested
  records shorter. This needs the checker to know a type is never given
  fields it does not declare, the whole program considered, and a change
  of layout on every engine. It is the next lever for `descend`. Built
  in T35 (§6.35).
- Shorter texts. A token is a text of 24 bytes; the page faults of
  `make_cursor` (about 22 million cycles, a fifth of the run) come from
  them. Kept as they are, as §6.32 decided.
- Cheaper entries and exits: §6.31 measured them at 1-2%.

**Results.** These are wall times, best of three alternated series of
five runs each, in ms, against main d017461 on a busy machine. Rust is the
best of all runs:

| program | Rust | `native` before | after | `vm` before | after |
|---|---|---|---|---|---|
| startup | 2.8 | 5.4 | 4.9 | 5.2 | 4.7 |
| loops | 89.0 | 115.7 | 118.1 | 354.0 | 356.3 |
| collatz | 133.5 | 203.3 | 206.8 | 1949 | 1953 |
| fib | 20.4 | 31.5 | 31.4 | 277.5 | 277.8 |
| lists | 51.8 | 51.0 | 50.9 | 212.2 | 213.5 |
| records | 13.2 | 29.2 | 28.5 (-2%) | 450.8 | 451.4 |
| tables | 256.5 | 245.8 | 244.6 | 330.9 | 328.4 |
| text | 105.0 | 168.3 | 165.8 (-1.5%) | 588.3 | 588.5 |
| choices | 41.8 | 58.6 | 58.5 | 372.8 | 368.5 |
| scan | 67.9 | 51.5 | 51.2 | 240.3 | 241.4 |
| descend | 11.7 | 38.3 (3.3x) | 34.5 (2.9x, -10%) | 264.4 | 265.1 |
| names | 165.9 | 225.0 | 227.5 | 348.9 | 352.1 |

`descend`, `records`, `choices`, `fib` and `text` are the best of three
alternated series; the other programs ran one series each. The
differences of one series (native `loops` +2.1%, `collatz` +1.7%, `names`
+1.1%, `startup` -9.5%) are within their noise: counted in cycles, two
runs each, `loops` (363 million), `collatz` (646) and `names` (704-705)
are the same on both binaries, to 0.2%.

In cycles (best of several runs), `descend` went from about 116 to 101
million (-13%) and from 620 to 531 million instructions. It is
2.9x Rust on `native`, above the 2.5x aimed at: what is left is
structural for now. Startup and loading the code (about 10 million
cycles against Rust's 6), `make_cursor`'s page faults (about 22
million), and the per-call work on 88-byte records with `extra` words,
which closed records would shrink.

**Risks.** Keeping the result in `out` relies on nothing reading `out`
while the flow runs. The caller's register is written only by the call,
an input given at the same address is copied first, and every path that
hands the frame to a kernel function copies the register there
(`Gen::spill_frame`); a new such path must do the same. Inputs read in
place rely on the caller not running while the callee does and on the
input never being written (counted from TIR: no instruction defines it,
and no `with` or lift takes it). Giving records of 32 bytes or more by
address changes how flows call each other: code compiled before is not
used (the cache's formats changed, `prom-cache 14`, `typed-native flow
14`, and entries of earlier versions are misses). Runs of `add`s rely on
nothing between two `add`s of a run changing the list's block or length:
any instruction that reads or writes the list's register ends the run,
and no other register holds the list's block while it is held once.

**Tested.** `tests/fixtures/offline/descent.prom` (new) runs on every
engine. It covers:

- a recursive descent that gives `parsed` back from every kind of place:
  a sum of products, a value missing, a `)` missing, a parse that stops
  early, nesting 200 levels deep and past the depth limit (failing);
- a result changed in a loop, given back early, made in another
  register, and held by a flow that fails (an overflow);
- a record given back in the register it was given in (input and `out`
  the same);
- a record of four words given by address, passed on, and changed by the
  flow it is given to;
- texts compared with their branches: short and long, constants on
  either side, `is` and `is not`;
- runs of `add`s: to one list and two in turn, to a list held twice, past
  the list's room, of long texts and of lists, and failing in the middle
  of a run.

Three of its tests fail on purpose, alike on every engine. The checks that
ran:

- the whole suite, through `scripts/temp-check.sh`;
- `--selfhost=compare`, for `check` and `test --offline`, on `native` and
  `vm`, cold, warm and `--no-cache`, on every example, offline fixture
  and `selfhost/`: SHC_RUNS runs, no difference;
- every offline fixture on all five engines (`tests/engines.rs`);
- `scripts/native-smoke.sh`;
- `scripts/bench.py` on all five engines, every checksum Rust's;
- clippy by default, without default features, and for the playground in
  WebAssembly;
- Miri on the typed VM (`tvm::tests::miri`), Stacked and Tree Borrows.
  The new kernel function (`room_items`) is native code's only and is not
  built without the `native` feature, so Miri does not run it; it does
  what `push_item` does, for several items.

### 6.35. Closed records, as built (T35, PROM-95)

T35 was to take the `extra` word out of the record types that never hold
a field they do not declare (§3.5), on every typed engine (`vm` and
`native`) and in the cached images, for `descend` on `native` first:
33.9 ms against Rust's 11.4 (2.9x) after T34. Its `parsed` was 88 bytes:
`ok`, a `spot` (`at`, `errors`, `extra`), an `expr` (`kind`, `at`,
`value`, `extra`) and its own `extra`.

**The analysis** (`src/runtime/tir/closed.rs`). Inside a typed program a
value gets fields its type does not declare in two ways only. It is made
of a `Value` (`FromDyn`: an `ask`'s answer, a value read from `dyn`; or
what a flow on the dynamic engine gives), or it is widened from a record
of another type that has more fields or has extra fields itself
(`Convert` with `Widen`). Every other instruction makes a record of its
declared fields, or keeps a value at the very type it is wanted at (the
verifier checks it for copies, moves, `with`, `add`, lists, the fields of
a record, calls and `finish with`). So, over the TIR of every flow of the
project, after lowering and before layouts are made:

- every record type that a `FromDyn`, a call of a flow on the dynamic
  engine or a call of a flow of unknown mode can give is **open**, and so
  is every record type inside it, at any depth (fields, items of lists
  and tables, optional values, the options of choices with fields);
- a widening from `a` to `b` opens `b` when `a` is open or has a field
  `b` does not declare, and goes on into the fields they share and into
  the items of lists and tables widened; widenings are taken again until
  nothing changes;
- every other record type, declared or structural, is **closed**.

**The values given from outside.** The inputs of a run (`prom run
--input`, tests, `prom serve`, a flow on the dynamic engine running a
typed one) and the trees the selfhost programs read do not open a type:
that would open nearly every type a real program declares, which is why
§4.8 and §6.24 did not build this. Instead, when a value given to a typed
run holds a field a closed type does not declare, it cannot be made
typed (`adopt_body` fails with `typed::mem::CLOSED`). `t_enter` then
drops what it made, and `typed_run` runs the flow on the dynamic engine,
which gives the same result, output and messages (`PROM_TYPED_STATS`
says so when it happens). No run of the selfhost programs, the examples
or the fixtures takes that path, except the ones made to
(`tests/engines.rs`).

**The layout** (`src/typed/layout.rs`). `Body::extra` is now an
`Option`: `None` for a closed type, which has no `extra` word, no
`Ptr::Extra` in its pointer map, and its fields' bytes rounded up to a
word. Everything that read the word reads it only when there is one:
`ToDyn` (no extra fields to merge), comparison, adoption, widening (a
widening to a closed type has nothing to put in `extra`: the analysis
makes sure, and an assertion checks it), the images of
`.prom-cache/selfhost/` (their fingerprint now names a type without the
word; image version 2), and native code (`widen_record` to a closed type
has no test of the word and no slow path, and no drop of the word is
made). Choices with fields keep their word.

**Where layouts are made** (`Runtime::tir_closed_all`). Lowering does not
depend on layouts. It runs first, with every type open; the analysis
runs on what it gives; the layouts are made with the closed types; every
flow's frame is laid out again; and ownership and the verifier run on
the final layouts. The kept programs (`tir/keep.rs`, format 5) store
which types are closed after the types. When a kept program is read, the
analysis runs again on the flows read, and a kept program whose closed
types differ is a miss. The typed engine's `adopt_ahead` (values made
typed before the kept program is read) waits for the kept program's
layouts. The cache's formats changed: `prom-cache 15`, `typed-native
flow 15`.

**Which types close.**

| program | closed | open, and why |
|---|---|---|
| `bench/typed/kernels.prom` (`scan`, `descend`) | all 7: `token`, `place`, `cursor`, `spot`, `expr`, `parsed`, and the structural record `make_tokens` adds | none |
| `bench/programs/` (`records`) | `body` | none |
| `selfhost/` | 90 of 96, `token`, `node`, `parsed` and `file_read` among them | `module_summary` and the structural `{ answers: table of expr, target, visiting }` are made of a `Value` (a `FromDyn` of a list of `module_summary`, and of that record); `flow_summary`, `field_value`, `argument` and `path_cx` are reached from them (as fields, or in the options of `expr`) or widened from them |

Sizes in `descend`: `parsed` 88 → 64 bytes, `expr` 40 → 32, `spot` 24
→ 16, `cursor` 32 → 24. In `scan`, `token` 56 → 48. In `records`,
`body` 48 → 40.

**Profiled.** Closed records alone made `descend` on `native` slower:
33.9 → 36.6 ms, 7% more cycles and 6% more instructions (`/usr/bin/time
-l`, best of six runs, as in §6.34). The disassembly of `product` showed
why. At 64 bytes, `parsed` fell under the 80 bytes of values held in
machine words (§6.32), so the register each flow gives back was held in
eight words instead of kept in `out` (§6.34: `home_reg` takes only
registers in memory). Each call's result was read back into eight
registers, spilled around the next call, and copied into `out` at
`finish with`.

**What was built besides.** When a flow's result is a record kept in
place of four words or more (what `by_address` says for inputs), the
registers it gives back are no longer held in words (`held_in_words`):
the one given back most is kept in `out`. That is always allowed: a
register in memory is the general case. With it, `descend` runs 3% fewer
cycles than on main, and 1% fewer instructions.

**Tried and dropped.**

| change (not kept) | measured | why dropped |
|---|---|---|
| closed records without the rule above | `descend` on `native` 33.9 → 36.6 ms, +7% cycles | the result held in words (above) |
| values held in words up to 56 bytes instead of 80 | `descend` as with the rule kept (-3% cycles against main); `scan` 39.7 → 42.6 ms in one series, the same in cycles | it changes every record of 57-80 bytes in every flow; the rule kept changes only results |
| records given by address from 24 bytes (so that `cursor`, now 24 bytes, still is) | `descend` cycles -0.2%, within noise | no gain |

While measuring which closed type helps (by opening some on purpose), a
closed record holding an open record in place crashed the typed engines:
ownership took the `extra` word of the inner record for the outer one's
(it looked for any `Ptr::Extra` in the flattened pointer map, not for
the outer body's own word). Fixed (`Slots::new` asks `body.extra`), and
covered by the fixture (`walk`).

**Results.** Wall times in ms against main aecae5b, Apple M1 Max.
`descend`, `records`, `choices`, `fib`, `text` and `names` are the best of
three alternated series of five runs; the others, one series each:

| program | Rust | `native` before | after | `vm` before | after |
|---|---|---|---|---|---|
| startup | 2.8 | 4.8 | 4.8 | 4.8 | 4.6 |
| loops | 88.5 | 115.6 | 114.8 | 353.1 | 353.1 |
| collatz | 132.9 | 203.2 | 202.7 | 1911 | 1899 |
| fib | 20.1 | 31.1 | 31.2 | 278.3 | 276.0 |
| lists | 51.5 | 50.6 | 50.5 | 210.2 | 208.8 |
| records | 13.0 | 28.2 | 23.4 (1.8x, -17%) | 447.2 | 441.4 (-1%) |
| tables | 252.9 | 242.9 | 243.1 | 325.9 | 325.6 |
| text | 104.1 | 165.1 | 167.3 (+1.3%) | 582.5 | 585.2 |
| choices | 40.9 | 57.9 | 57.3 | 368.6 | 371.3 |
| scan | 66.7 | 50.3 | 39.3 (0.6x, -22%) | 234.0 | 219.2 (-6%) |
| descend | 11.4 | 33.8 | 33.0-33.4 (2.9x, -1 to -2%) | 264.5 | 248.6 (-6%) |
| names | 163.8 | 223.2 | 223.6 | 345.3 | 347.1 |

In cycles (best of six runs): `descend` -3.0% on `native` and -6.8% on
`vm`; `scan` -9.2% on `native`. `text` holds no record and its code is
the same; its cycles are the same to 0.1% (instructions +0.2%), so its
1.3% of wall time is the binary's layout. `prom check selfhost/`
(`scripts/bench-selfhost.py`, best of 11): 26.6 → 26.0 ms, median 26.9
→ 26.5.

`descend` is still 2.9x Rust. Its records are smaller and copied in
fewer words, but `cursor` (24 bytes) is given in three words again, and
the start, `make_cursor`'s page faults and the flows' entries and exits
are as §6.34 left them.

**Risks.** Soundness rests on the list of ways a value gets extra fields
inside a typed program: `FromDyn`, the dynamic engine's results and
widening. A new instruction that makes a record from something other
than its declared fields, or a kernel function that gives a record of
another type than its arguments', must be added to the analysis. A value
from outside is checked where it is made typed (`adopt_body`); a new way
into a typed run must go through it or open the types it reaches. The
analysis runs on the whole project's TIR before layouts are made, and
again when a kept program is read. Kept programs, images and native code
made for other layouts are misses (their keys name the layouts). The
rule that keeps large results in `out` only makes a register live in
memory, which is always allowed.

**Tested.** `tests/fixtures/offline/closed.prom` (new) runs alike on
every engine. It covers:

- closed records in lists, tables and optional values, compared (`is`,
  `is not`), changed with `with`, swapped and given back; records boxed
  (over 80 bytes) and in place;
- an open type (a record with more fields given where one is wanted)
  that keeps the field and shows it, held by a closed one;
- an `ask`'s answer of a record type (open) in offline mode;
- a closed record holding an open one in place, taken apart in a loop
  (`walk`, the crash above);
- a run that fails holding closed records, and an item past the end of a
  list of them.

Three of its tests fail on purpose. `tests/engines.rs`
(`closed_types_given_more_fields_from_outside`) gives closed types more
fields from outside (`prom run --input`: fields at the top and deeper,
in a list, and of the wrong type) on every engine and compares each run
with `vm-dyn`. The checks that ran:

- the whole suite, through `scripts/temp-check.sh`;
- `--selfhost=compare`, for `check` and `test --offline`, on `native` and
  `vm`, cold, warm and `--no-cache`, on every example, offline fixture
  and `selfhost/`: no difference;
- every offline fixture on all five engines;
- `scripts/native-smoke.sh`;
- `scripts/bench.py` on all programs, every checksum Rust's;
- clippy by default, without default features, and for the playground in
  WebAssembly;
- Miri on the typed VM (`tvm::tests::miri`), Stacked and Tree Borrows.

### 6.36. Large lists kept in place, and a faster start from the cache, as built (T36, PROM-96)

T36 was to take on the two costs §6.34 left in `descend` on `native`
(33.4 ms against Rust's 11.5, 2.9x): `make_cursor`'s page faults (about
22 million of about 100 million cycles) and the start (about 10 million:
starting prom and loading the cached code). The start is also all of
`startup` (4.8 ms against Rust's 2.8). Apple M1 Max, macOS; every number
below is the process's cycles, instructions and page reclaims as
`/usr/bin/time -l` counts them (best or median of 20-60 runs alternated
between the builds), or wall time where it says so.

**Page faults, measured.** A page is 16 KB; a fault on a page touched for
the first time costs about 0.7-1.2 µs.

| run | page reclaims | largest memory | cycles |
|---|---|---|---|
| `descend`, Rust | 2,483 | 27 MB | 31 million |
| `descend`, `native`, main | 7,483 | 86 MB | 98-100 million |
| `descend`, `native`, T36 | 5,430 | 86 MB | 96-101 million |
| `startup`, Rust | 285 | | 6 million |
| `startup`, `native`, main | 557 | | 11.6-12 million |

Of `descend`'s 7,483 on main, about 4,900 are the pages its lists and
texts take: 2.5 million tokens, a text of 24 bytes each, and their
positions (Rust's tokens are a byte each). About 550 are prom's start
(`startup`'s). The other **2,048** came from how lists grew. A list's
block of 2 MB or more is grown by the system allocator's `realloc`, and
on macOS a large block that cannot grow where it is gets its pages moved
to a new address (remapped, not copied). Each moved page then faults
again the first time it is read at its new address: a list grown from
1 to 64 MB pays for its pages about twice. Memory freed and touched
again was not the cause: the arena keeps blocks under 1 MB (§6.17), and
the allocator keeps large freed blocks mapped.

**Large blocks** (`src/typed/mem.rs`, `mod large`). On macOS, a block
of 2 MB or more (`LEAST`) is now a mapping of its own: 32 bytes of head
(its length, a mark, and how many bytes were ever used), the block, and
room after it, eight times the block or 1 GB, whichever is more.
Untouched room costs addresses only, not memory. Growing:

1. in place, when the room holds the new size (nearly always);
2. else by mapping more room right after the mapping (`mmap` with the
   address as a hint, never `MAP_FIXED`), if nothing is there;
3. else into a new mapping, the old one's pages moved there with
   `mach_vm_remap` (as `realloc` does), or copied if that fails.

A freed large block is kept for the next one (one mapping for the whole
process, if at most 1 GB of it was used), zeroed up to what it held when
it is taken for a block that must be zero. Without the arena
(`PROM_BLOCK_CACHE=0`), on other systems (Linux's `realloc` moves a
large block's pages with `mremap` and keeps their mappings) and under
Miri, every block is the allocator's, as before. Lists grow the same
way (`grow_list`, §6.26); only where their large blocks live changed.

Result: `descend` 7,483 → 5,430 page reclaims and about 2.5% fewer
cycles; `lists` 4,058 → 3,085 and 1% fewer; `scan`, `choices` and
`text` the same. The 4,900 faults of `descend`'s own data remain: they
are the size of its texts (§6.34 says why shorter texts were not built).

**The start, measured.** A warm `startup` on `native` (`n` 1), from
`cli::main`, with marks put in for the measure and then taken out:

| phase | µs |
|---|---|
| the project read: 10 sources and 9 trees from `.prom-cache/` (opening a file costs about 23 µs of this machine's time, a `stat` 1.2) | 700-950 |
| the check | about 200 |
| the program's key | about 40 |
| the kept types read (on their own thread) | about 72 |
| the kept flows read and verified (§6.25, kept on purpose) | about 254 |
| on the code-ahead thread: the code generator's target (about 84 of it the CPU's features, `sysctl`) | about 215 |
| on the code-ahead thread: the pack read and loaded | about 176 |
| `compile_all`: the fingerprints of the flows | about 85 |
| `compile_all`: the rest, then the flow | about 25 |
| the project and the runtime freed at the end | about 75 |

`prom --version` takes 3.1 ms of wall time against 2.7 for Rust's hello:
the binary itself (8,818 fixups for `dyld`, the system libraries)
accounts for most of the gap to Rust. A warm `startup` takes about 4.4.
The process opens 21 files: 10 sources, 9 trees, the typed program and
the native pack.

**What was built for the start.**

- **The trees of a project in one entry** (`ParseCache::parse_all`,
  `src/cache/mod.rs`; `Project::load_parts`). A project of two files or
  more keeps the trees of all its files in one `asts` entry, found by
  the texts of all of them (each after its length). When it is there, the
  project reads one file instead of one per source; when it is not, each
  file's own `ast` entry is used as before, and the `asts` entry is
  written. `startup`: 1.6 million fewer instructions (-4.7%), about 3%
  fewer cycles.
- **A pack bound to the kept TIR it is the code of** (`pack_binding`,
  `LoadedPack::bound_to`, `src/runtime/tvm/tnative.rs`). A pack (the
  machine code of the whole program, §6.12) now holds a binding: the
  checksum of the kept program's bytes its flows were read from (the
  checksum the cache entry stores and checks, `Payload::sum`), with the
  level they are compiled at (`PROM_NATIVE_OPT`, which picks the flows
  compiled at `speed` and is not in the pack's key). A run whose
  program was read from where the project keeps it, from bytes of that
  same checksum, takes the pack without making the fingerprints of its
  flows (§6.12). The same key and the same bytes of TIR read the same,
  so the fingerprints are those the pack was found to have. Any other
  run makes the fingerprints and checks them, as before; a pack written
  by a run that made its program (no binding yet) is written again with
  the binding by the first run that reads the program and finds the
  pack's fingerprints right. `compile_all` on `startup`: about 140 →
  37 µs. Pack format 2.
- **The kept program read while the project is checked**
  (`check_json::run_cached_then`, `load_checked_with`). Once the
  project is read, its key is made and its kept program read on a
  thread of its own (`KeptAhead`, as the selfhost programs do, §6.14),
  so the reading of its types overlaps the check.
- **No teardown at the end of `prom run`** (`run_flow`). The runtime
  and the project are not freed piece by piece when the command ends;
  the native engine's compiling thread is stopped and waited for first
  (`Shapes::stop_workers`), as dropping them did. About 75 µs.
- **`hash128` in one pass.** Its two FNV halves now run side by side
  over the bytes, the same values (a test checks them against the
  definition before). The program's key hashes every source.

Together, `startup` (best of 40 runs alternated with main): `native`
11.8 → 11.0 million cycles (-6%), 33.7 → 31.4 million instructions
(-7%); `vm` 10.6 → 10.1 million cycles (-5%). `prom check --selfhost
--no-cache selfhost` (`scripts/bench-selfhost.py`, best of 11, two
series each): 26.5-26.7 → 25.6-25.9 ms, median 26.9-27.0 → 26.0-26.3
(-3%).

**Tried and dropped.**

| change (not kept) | measured | why dropped |
|---|---|---|
| room of eight times the block, at least 64 MB, copied when it runs out | `scan` and `choices` +3 to +15% cycles | their lists start small and pass 64 MB: copied. Room of at least 1 GB, more room mapped after it, and pages moved instead |
| a freed large block kept only if at most 256 MB was used | `scan` +3% cycles | its 268 MB list was unmapped when freed: about 0.1 µs and 1,000 instructions of the kernel a page. Kept up to 1 GB |
| `madvise(MADV_WILLNEED)` on a new large block's room | alone, 17% less a page; in `descend`, no gain where blocks are made and a loss where they grow (20 MB more memory) | no gain |
| reading the sources and trees on several threads | the time to open a file is spent in the kernel whatever the thread | no gain |
| no verifying of the kept flows | | §6.10 and §6.25 keep kept flows verified: not tried |

**Results.** Wall times in ms against main d1f889b, Apple M1 Max, on a
machine shared with other work (load 7-16 while measuring; the cycles
above are the firmer numbers). `startup`, `lists`, `records`, `text`,
`scan`, `descend` and `names` are the best of three alternated series of
five runs; the others, one series each:

| program | Rust | `native` before | after | `vm` before | after |
|---|---|---|---|---|---|
| startup | 2.9 | 5.0 | 4.6 (-7%) | 4.8 | 4.4-4.8 |
| loops | 88.6 | 119.6 | 115.0 | 424.1 | 354.4 (noise: the same in cycles) |
| collatz | 138.0 | 213.0 | 209.9 | 1930 | 1909 |
| fib | 21.2 | 31.6 | 31.6 | 277.6 | 278.0 |
| lists | 52.7 | 51.9 | 50.3 (-3%) | 212.5 | 210.8 |
| records | 13.3 | 23.6 | 23.7 | 455.5 | 449.2 |
| tables | 256.2 | 244.6 | 244.7 | 328.8 | 332.1 |
| text | 106.2 | 169.6 | 167.3 | 588.3 | 592.3 |
| choices | 45.0 | 63.5 | 60.5 | 380.3 | 398.1 (noise: the same in cycles) |
| scan | 72.0 | 43.8 | 43.8 | 225.1 | 229.2 |
| descend | 12.0 | 35.7 | 34.0 (2.8x, -5%) | 251.2 | 252.2 |
| names | 167.1 | 227.0 | 225.0 | 348.2 | 347.5 |

In cycles (best of 6-8 runs, alternated): `descend` on `native` -2.5%
(103.6 → 100.9 million, 7,479 → 5,424 page reclaims), `lists` -1.3%,
`scan` -1.5%, `choices` the same on `native` and `vm`, `loops` the same
on `vm`.

**Risks.** The large blocks are `unsafe` code on the system's own calls
(`mmap`, `munmap`, `mach_vm_remap`), on macOS only and not under Miri:
Miri runs the allocator's path, which every other system takes. A block
is large by its size alone (and the arena being on, which does not change
in a process), so a block is always freed and grown the way it was made;
a head with the wrong mark stops the process rather than freeing the
wrong memory. Room is addresses: a process that makes a hundred large
lists at once reserves a hundred GB of its 128 TB, none of it memory. A
pack is taken without its fingerprints only when the program's TIR is
the very bytes the pack was checked against; a cache entry changed on
disk fails its checksum first, and a pack of other layouts or targets
is under another key. The `asts` entry is found by every file's text,
and decoded as each file's own entry; a mismatch is a miss. A warm run
reads only the `asts` entry, so the files' own entries age in the cache
and may be swept first: an edit after that parses every file again
(slower once, never wrong). Leaving the
project and runtime unfreed at the end of `prom run` relies on nothing
being written when they are dropped: the typed program is kept before
(`keep_program`), and the native worker is stopped and joined.

**Tested.** `tests/fixtures/offline/large.prom` (new) runs alike on every
engine: lists grown one item at a time to 8 MB (through every size of
block, then in place and by more room), large lists held twice while
they grow, lists of texts and of records past 2 MB made and let go round
after round (each made in the block the last let go, read back whole),
and a loop that stops while its list is large (it fails on purpose).
`tests/cache.rs` now counts the `asts` entry, and checks that a pack is
bound once and stays the same after. `keep_tests.rs` checks that a
pack's binding is read back and that a pack of format 1 or 3 is not
read; `hash128_is_two_fnv_halves` checks the new `hash128` against the
definition before. The checks that ran:

- the whole suite, through `scripts/temp-check.sh`;
- `--selfhost=compare`, for `check` and `test --offline`, on `native` and
  `vm`, cold, warm and `--no-cache`, on every example, offline fixture
  and `selfhost/`: no difference;
- every offline fixture on all five engines;
- `scripts/native-smoke.sh`;
- `scripts/bench.py` on all programs, every checksum Rust's;
- clippy by default, without default features, and for the playground in
  WebAssembly; `cargo check` for Linux (the large blocks are compiled
  out there);
- Miri on the typed VM (`tvm::tests::miri`), Stacked and Tree Borrows (the large blocks are compiled out under
  Miri: it runs the allocator's path).

### 6.37. The typed VM joins more operations, as built (T37, PROM-97)

T37 was to make `vm` faster where it was furthest from Rust: `records`
(449 ms, 34x Rust) and `descend` (249 ms, 21x), then whatever the
profile showed was cheap elsewhere. `vm` is also the engine the browser
playground runs, built for WebAssembly at `opt-level = "z"` (kept). Apple
M1 Max; profiles taken with `samply` at 4 kHz, and the operations counted
by a counter built in for the measuring only (not kept).

**Profiles, measured.** In `records`, a round of the loop over the
bodies ran 10 operations: the loop's test, the item read, the place
counted, two `+`, two branches for `x < 0 or x > 100` and two for `y`,
and the record made in the list. Dispatching them took about 46% of the
time, `with_fields` (the record's copies) about 15%. In `descend`,
`t_record_plan` (records made field by field, each copy branching on its
size) was 16-17%, calls and returns most of the rest besides dispatch.
`fib` is calls and returns (about 43% of its time, a chain of loads that
depend on each other); `text` spends 18% in switching on short texts
(building each one-character text from its view) and 15% in `malloc`;
`names` is its hashing; `scan` is 97% the loop of operations itself.

**Built** (`src/runtime/tvm/ops.rs`, `src/runtime/tvm.rs`). Operations are
still made when a flow first runs, never kept: no cache or kept-program
format changes.

- `BrIRangeK`: two branches on one integer against a bound below and one
  above, where the second is the whole block the first goes to (`x < lo
  or x > hi`, `x >= lo and x <= hi`), are one test of a range. Bounds
  must fit `i32`, and `lo <= hi` (otherwise the two stay).
- `BrItemAt`: the test of a loop over a list's items (`i < n`), with the
  item read and the place counted at the start of its body, is one
  operation; the body goes on after the two it took in.
- `BrTick`: a branch on a yes/no whose way back starts with the round's
  `Tick` counts the round (as `BrICmpKTick` does for integers, §6.30), so
  `repeat while going` is one operation a round.
- `BrIndexTextEqK`: an item of a list of texts compared with a constant
  where it is in the list, when the item is read nowhere else (`codes[at]
  is "+"`): no copy of the text, no count taken and given back.
- Short blocks taken into the block before them more often: a block that
  goes on into the next one, or jumps to it, takes it in when it is three
  operations or fewer, up to four a block; a branch on a yes/no or a
  switch on a choice the block has just written as a constant (as a flow
  put in place that gives one does) is a jump to the way it takes.
- Copies forwarded further: past operations that only count or drop a
  pointer (they write nothing in the frame), copies of fewer than 8
  bytes, and into the fields of a record about to be made (`set p to {
  ok: p.ok, next: ... }` copies each field from where it is, not through
  a register), unless the source is in the record's own room.
- A copy of a pointer whose count is taken and given back by the
  original just after (a value moved out of a record) is a plain copy.
- Records kept in place made with fewer copies: copies next to each
  other in the frame and the body merged (whole words), and only the
  words no copy writes zeroed first, not the whole body. The record is
  made in the loop of operations itself on the native build; in
  WebAssembly it stays a call (below).

`records`' round is now 6 operations: `BrItemAt`, two `+`, two
`BrIRangeK`, and the record made in the list.

**Dropped.**

| attempt | measured | why dropped |
|---|---|---|
| record plans as moves of whole words (no branch on each copy's size) | `descend` +1.7%, `scan` -0.7% | worse or noise |
| reading whether the engine is `native` once per run, not per call | 0% | no change (kept, harmless) |
| making a record kept in place in the loop of operations in WebAssembly | playground `loops` +10-16% (57 → 63-66 ms), records the same | the larger loop slowed the other operations; compiled out there |
| cheaper calls and returns (`fib`) | not built | the cost is loads that depend on each other, not work to remove |
| switching on short texts from their bytes (`text`) | not built | 18% of `text`, but a change to every text switch; left for later |

**Results.** Wall times in ms against main 1fc760d (best of three
alternated series of five runs for `records`, `descend`, `collatz`,
`fib`, `choices` and `text`; one series each for the others):

| program | Rust | `vm` before | after | `native` before | after |
|---|---|---|---|---|---|
| startup | 4.0 | 5.2 | 4.6 (noise) | 4.8 | 4.6 (noise) |
| loops | 89.5 | 354.9 | 355.7 | 115.9 | 116.8 |
| collatz | 134.2 | 1922 | 1929 | 204.1 | 203.8 |
| fib | 20.6 | 276.7 | 276.6 | 31.2 | 31.3 |
| lists | 52.5 | 209.8 | 185.2 (-12%) | 50.1 | 50.2 |
| records | 13.2 | 449.3 | 248.9 (34x → 19x, -45%) | 23.4 | 23.4 |
| tables | 255.0 | 328.4 | 327.0 | 244.6 | 243.8 |
| text | 105.1 | 589.9 | 571.3 (-3%) | 167.8 | 167.9 |
| choices | 42.7 | 376.3 | 340.0 (-10%) | 58.5 | 58.9 |
| scan | 69.4 | 226.1 | 213.4 (-6%) | 40.5 | 40.6 |
| descend | 11.8 | 249.2 | 201.0 (21x → 17x, -19%) | 32.5 | 32.5 |
| names | 166.6 | 348.9 | 347.1 | 224.7 | 224.0 |

The playground, built as `playground/build.sh` builds it and run in Node
22 on a tenth of each size (best of five, three alternated series):
`records` 57.2 → 35.1 ms (-39%), `descend` 38.3 → 33.0 (-14%),
`choices` 44.0 → 40.1 (-9%), `lists` 31.0 → 28.4 (-8%), `scan` 32.4 →
30.0 (-7%), `text` -1%, the others the same (`loops` 56.6-59.2 against
56.5-56.8). The module is 9.8 KB larger (1,510,898 → 1,520,732 bytes,
+0.7%).

**Risks.** Every new operation is made only where the operations it
replaces would run in the same order with the same results: a range only
when both bounds fit `i32` and `lo <= hi`; `BrItemAt` only when the body
starts with that very item read and count; `BrIndexTextEqK` only when the
item's register is read nowhere else and is neither the list nor the
place. A constant branch or switch is followed only when the last write
of its whole operand in the block is that constant at that place. A
forwarded copy is taken back only when nothing between writes its source
or its register (operations that only count or drop a pointer write
nothing in the frame) and the source is not in the record's own room, so
a record made from its own fields (`b { x: b.y, y: b.x }`) still reads
them before it writes them. The zeroed words are those no copy writes
whole, so a byte field (a yes/no) next to padding still has its word
zeroed. Failures keep their messages: an item before the first or past
the last, a loop past `max_repeat`.

**Tested.** `tests/fixtures/offline/joined.prom` (new) runs alike on every
engine: ranges at and past the edges of `i32` and `i64` (and `x < 3 or x
> 2`, which is not a range), records moved through loops (an empty list,
a list added to while it is read), switches and branches on what flows
put in place give, `repeat while` on a yes/no, texts compared in their
list (an item before the first, failing on purpose), records made of
fields of others and from their own fields swapped, an open record.
`tvm::tests` gets `t37ops` (ranges at the largest and least integers,
items before the first and past the last) and `t37_tick` (a `repeat
while` on a yes/no up to and past its limit), against the dynamic VM and
under Miri. The checks that ran:

- the whole suite, through `scripts/temp-check.sh`;
- `--selfhost=compare`, for `check` and `test --offline`, on `vm` and
  `native`, cold, warm and `--no-cache`, on every example, offline
  fixture and `selfhost/`: no difference;
- every offline fixture on all five engines (`tests/engines.rs`);
- `scripts/native-smoke.sh`;
- `scripts/bench.py` on all programs, every checksum Rust's;
- clippy by default, without default features, and for the playground in
  WebAssembly;
- Miri on the typed VM (`tvm::tests::miri`), Stacked and Tree Borrows.

### 6.38. The typed VM without waiting on its branches, as built (T38, PROM-98)

T38 was to make `vm` faster on what T37 left: `collatz` (1,920 ms, 14x
Rust), `fib` (277 ms, 13x, calls and returns about 43% of it), `loops`
(4x) and `text` (5.4x: switching on short texts 18%, `malloc` 15%). `vm`
is also what the browser playground runs (WebAssembly, `opt-level = "z"`,
kept). Apple M1 Max; profiles taken with `samply` at 4 kHz, each sample
given to its instruction in `t_exec`.

**Profiles, measured.**

- `collatz`: a round of its walk was four operations (`BrAndK`, `IShrK`
  or `IMulAddK`, `IAddK`, `BrICmpKTick`), about 47 cycles. Half of the
  samples sat on the first instruction of `IShrK` and of `IMulAddK`, the
  two ways of `x mod 2 is 0`: the processor guessed the way wrong about
  half the time. A fifth sat on the dispatch's load of the jump table.
- Every branch of the loop wrote its place with a choice of values
  (`pc = if c { t } else { f }`, a `csel`), not a branch. The processor
  then guesses nothing: the next operation, read at `ops[pc]`, and the
  frame words it names, wait until the test is known, which waits for the
  frame words the test reads. A loop's test, which a branch would guess
  right every round, puts the whole round on one chain of loads and
  stores through the frame. This was the largest cost the profiles
  showed, in every program with a loop.
- `fib`: after a call, the callee's first operation waited on a chain of
  loads: the plan, the flow, its operations (a `OnceLock`), `deep`, then
  `starts[lane]`; after a return, on the saved flow's operations, then
  their address. Each operation after a `Ret` also waits on the value the
  `Ret` stored.
- `text`: `set line to line + more` copied `line` into a new string every
  time (`Concat` took a count of `line`, so `push_str` found it shared,
  and the `Drop` after freed the old one): that was the `malloc`. Each
  character of `for each c in characters of doc` was cut by a call of
  `chars_range` and switched on by a call of `t_switch_text`, which made
  the character's words again from the text.
- `loops`: eight integer operations a round, straight on, about 5 cycles
  each: dispatch, and values through the frame. Not changed.

**Built** (`src/runtime/tvm.rs`, `src/runtime/tvm/ops.rs`, two helpers in
`src/value/text.rs`). Operations are still made when a flow first runs,
never kept: no cache or kept-program format changes.

- **Branches as branches.** Every branch of the loop (`BrICmp`,
  `BrICmpK`, `BrIRangeK`, `BrAndK`, `BrTextEq`, `BrIndexTextEqK`,
  `BrWord`, `BrByte`, `BrVariant`, `BrCharTest`, `Br`, the step of
  `ForStep`) chooses its place with a branch (`way`, its way when false
  marked cold so the compiler keeps it a branch): the processor guesses
  it and reads on. A branch it guesses wrong costs what it costs in Rust.
- **`Select`**: a branch on a test of an integer or a yes/no whose two
  ways each start with one integer operation writing the same register
  (a copy, a constant, `+`, `-`, `*`, `*` then `+`, `div`, `rem`, a
  shift, a mask of constants), then go on with the same operations to
  the end of each block (as they do once the short block after them is
  taken into each): both operations worked out, the one of the way taken
  kept (`select_unpredictable`, no branch), and on after the first way's
  operation, wherever the test went (the two are the same from there, so
  the next operation does not wait for the test either). A way past the
  integers fails only when taken, with its own unwind. `collatz`'s round
  is three operations, none guessed.
- **Switch places by branches**: `SwitchOption` of option 0 to 3 reads
  its place by a `match` (a jump the processor guesses), not by the
  option's place in the table.
- **Returns and calls with fewer loads in a row**: what a `Call` keeps to
  go back to holds the caller's operations' address; a flow's operations
  hold where its first block starts in the second lane (`Code::lane`), so
  a call's first place is `0` or that, told by a branch (`Code::entry`).
- **`ConcatTake`**: `a + b` whose `a` is dropped just after (and is
  neither `b` nor the result) takes `a` over and appends in place when
  its string is held once (`Text::concat_taken`, as `native` does since
  T21); the drop is taken in.
- **`CharAt`**: `characters i to i of t` reads the character's byte where it is
  when the text is all ASCII (`Text::ascii_byte`: from the value, or from
  the string a view shares) and makes it a text kept in the value
  (`Text::ascii_char`); anything else goes to `chars_range` as before.
- **Short texts switched on in the loop**: `SwitchText` on a text kept in
  the value (at most 14 bytes, so no longer case can be it) looks for its
  two words in the switch's cases there (in turn, or by the hash for more
  than four cases); a view still goes to `t_switch_text`.

**Dropped.**

| attempt | measured | why dropped |
|---|---|---|
| the callee's frame size, bytes to zero and engine in each call's plan (no reads of the callee) | `fib` +2.7%, `records` +4.2%, `descend` +0.4% | worse (the loads it saves are not on the chain) |
| `Select` going on at the way taken's place (`t` or `f`, chosen by value) | `collatz` -12% (against -45% going on at `t`) | the next operation waited for the test again |
| `ForStep`'s step as a choice of values (to find the playground's `loops` +1.6%) | the playground's `loops` 56.6-59.5 ms against 57.4-57.6 | noise; the branch kept |
| an `IAddK` joined into the branch after it (`collatz`'s count of steps) | not built | no room in an operation of 24 bytes |
| joining `loops`' straight runs of integer operations | not built | each pair is particular to the program |

**Results.** Wall times in ms against main d7e654e, `scripts/bench.py
--engines vm,native --runs 5`, three alternated series of `collatz`,
`fib`, `loops`, `text`, `records` and `descend` (best of each), then one
series of every program (load average 4-7 from other work on the
machine):

| program | Rust | `vm` before | after | `native` before | after |
|---|---|---|---|---|---|
| startup | 3.0 | 4.6 | 4.7 | 4.9 | 4.7 |
| loops | 89.5 | 354.2 (4.0x) | 330.5 (3.7x, -7%) | 115.3 | 115.6 |
| collatz | 134.2 | 1,919.6 (14.3x) | 1,055.2 (7.9x, -45%) | 204.0 | 203.7 |
| fib | 20.5 | 275.3 (13.4x) | 206.7 (10.1x, -25%) | 31.3 | 31.2 |
| lists | 52.6 | 184.4 (3.5x) | 131.5 (2.5x, -29%) | 50.1 | 50.0 |
| records | 13.2 | 249.0 (18.9x) | 159.3 (12.1x, -36%) | 23.5 | 23.5 |
| tables | 255.3 | 326.9 | 323.5 (-1%) | 244.0 | 244.0 |
| text | 105.6 | 570.4 (5.4x) | 396.4 (3.8x, -31%) | 168.2 | 170.3 |
| choices | 42.8 | 340.1 (7.9x) | 222.8 (5.2x, -34%) | 59.0 | 59.2 |
| scan | 69.3 | 215.8 (3.1x) | 148.8 (2.1x, -31%) | 40.8 | 40.5 |
| descend | 11.9 | 201.2 (16.9x) | 178.9 (15.0x, -11%) | 32.8 | 32.5 |
| names | 165.7 | 347.1 (2.1x) | 317.4 (1.9x, -9%) | 223.8 | 225.7 |

`native` does not run these operations; its times are the same within
the noise (`text` +1.2%, `names` +0.8%: the binary's layout).

The playground, built as `playground/build.sh` builds it and run in Node
22 on a tenth of each size (best of five after one run, three alternated
series, best series): `collatz` 199.7 → 133.6 ms (-33%), `records` 35.1
→ 22.3 (-37%), `text` 113.9 → 77.9 (-32%), `choices` 40.0 → 30.3
(-24%), `fib` 34.5 → 27.9 (-19%), `scan` 29.7 → 24.4 (-18%), `lists`
28.1 → 25.1 (-11%), `names` -2%, `tables` -2%, `descend` -1%, `loops`
56.5 → 57.4 (+1.6%, within its spread: a build with `ForStep` as before
ran 56.6-59.5). The module is 8.2 KB larger (1,520,732 → 1,528,979
bytes; 503,931 → 504,685 with brotli).

**Risks.** A branch written as a branch changes no result, only what
the processor guesses. `Select` is made only where its two ways start
with an operation of the kinds above writing the same register (a
division or remainder only by a constant above zero, a shift below 64),
followed by the same operations with the same unwinds to the end of each
block, so going on after the first way's operation runs what the other
way would; both operations only read the frame, the result is written
once, after both, and a way past the integers fails only when it is the
way taken, at that way's operation (its unwind). `ConcatTake` is made
only where the TIR drops `a` just after and `a` is neither `b` nor the
result (`a + a` stays `Concat`); `concat_taken` copies `b` first when it
is a view of `a`'s string. `CharAt` reads a byte only of a text whose
bytes and characters are as many (all ASCII) and at a place below its
length (from 1: a place below 1 wraps past every length); a view's byte
is read from its string's first byte (`TextData::bytes`, set whenever
the string changes) plus `start`. A text switched on in the loop is
compared by its two words only when it is kept in the value, whose bytes
past its length are zero, as the cases' are.

**Tested.** `tests/fixtures/offline/chosen.prom` (new) runs alike on
every engine: Collatz's walks, every kind of way on tests of integers,
bits and yes/no (at `i64`'s largest and least, a way past the integers
taken, failing on purpose, and not taken), `div` and `rem` by a register
of zero on either way (failing on purpose), texts appended to past 14
bytes, held elsewhere, not ASCII and to themselves, every character of
texts of 2, 14 and 21 bytes, not ASCII, long and not ASCII, and of a part
(before the first and past the last), switches on texts of every length
from 0 to 16 bytes and not ASCII (few cases and hashed), on choices of
six options, recursion at the depth limit and past it (failing on
purpose). `tvm::tests` gets `t38ops` (a way past the largest integer
taken and not, the least integer, texts kept in the value, shared and not
ASCII), against the dynamic VM and under Miri. The checks that ran:

- the whole suite, through `scripts/temp-check.sh`;
- `--selfhost=compare`, for `check` and `test --offline`, on `vm` and
  `native`, cold, warm and `--no-cache`, on every example, offline
  fixture and `selfhost/` (132 runs): no difference;
- every offline fixture on all five engines: the same output;
- `scripts/native-smoke.sh`;
- `scripts/bench.py --runs 1` on all programs and all five engines, every
  checksum Rust's;
- fmt; clippy by default, without default features, and for the
  playground in WebAssembly;
- Miri on the typed VM (`tvm::tests::miri`), Stacked and Tree Borrows.

### 6.39. Cheaper calls on the typed VM, as built (T39, PROM-99)

T39 was to make calls and recursion cheaper on `vm`, which the browser
playground also runs (WebAssembly, `opt-level = "z"`, kept): `fib` (205
ms, 10x Rust), `descend` (179 ms, 15x), `prom check --selfhost` of
`selfhost/` (60 ms). Apple M1 Max; profiles taken with `samply` at 8 kHz,
each sample given to its instruction in `t_exec`; instructions retired
counted by `/usr/bin/time -l`; operations counted by a counter built in
for the measuring only (not kept).

**Profiles, measured.**

- `fib` (34): 9.2 million frames of the VM (`fib` is put in place in
  itself once, §6.24), 7.7 operations each (two `BrICmpK`, two `ISubK`,
  `Call`, `Ret`, `IAdd`, half a `Copy8`): 2.44 billion instructions
  retired, 264 a frame, 3.8 a cycle. A `Call` ran about 110 instructions
  and a `Ret` about 40: the callee found through the program's list of
  flows (whose address the loop keeps on the machine stack) and its mode
  read; two `OnceLock`s read (the callee's operations, then its bytes to
  zero); the caller's place pushed on a `Vec` (its length, room and
  address read and written). A `Ret` read the `Vec`'s length, then its
  address, then the place, and held the place's words on the machine
  stack across the copy of the value given (which may call `memmove`).
- `descend` (25,000): 6.3 million operations, 250,000 of them calls (4%);
  the records made and copied are most of its time.
- The selfhost check: 12.6 million operations, 367,000 calls (3%).

**Built** (`src/runtime/tvm.rs`, `src/runtime/tvm/ops.rs`). Operations
are still made when a flow first runs, never kept: no cache or
kept-program format changes.

- **`CallOwn`**: a call of the flow itself (known when its operations are
  made) keeps the caller's operations, frame size and bytes to zero: no
  callee to find, no `OnceLock` to read. `fib`'s calls are all of this
  kind; flows that run each other (`descend`'s) are not.
- **The caller's place before the callee's frame**: a call makes room
  for its `Saved` (the caller's flow, operations, frame, place, where the
  value goes, the stack's mark, the levels) in the words just before the
  callee's frame, in the same chunk of the stack (64 bytes; 40 in
  WebAssembly), and writes it there. A `Ret` reads it from its own frame,
  with no load before; it is the loop's first flow's `Ret` when the depth
  is the one the loop started at (each call goes at least one level
  deeper). A failure walks the places back the same way. The `Vec` of
  places is gone.
- **A `Ret` copies its value first**, then reads the rest of the place,
  so that nothing is held across the copy.
- **A call's plan holds the flow it runs** (its address in the program,
  whose flows never move once made), not its number; a flow's operations
  hold its bytes to zero, so a call reads one `OnceLock`, not two.

`fib`'s frame is now 224 instructions retired (from 264, -15%) and its
`Call` about 70.

**Dropped.**

| attempt | measured | why dropped |
|---|---|---|
| the caller's place held in variables of the loop (not on the `Vec`) | `fib` +6%, `descend` +6.5% | the dispatch then kept a value on the machine stack |
| the caller's place at a fixed place of the stack, the one before it pushed on the `Vec` | `fib` -0.6%, `descend` +1.2% | noise: the `Vec`'s work stayed |
| room for a place at every level made on the `Vec` once (no growth to test) | `fib` -0.3%, `descend` -1% | noise; places before frames took the `Vec` away |
| the depth worked out once a call; the first place by one comparison with a bound kept in the operations | `fib` +1.5%, `descend` +1%, instructions +2% | worse (the loop's registers) |
| `Call` and `CallOwn` as one operation with a flag | `fib` -10% (against -15%), a pair of flows running each other -0.4% (against -11%) | worse |
| inputs written by the caller straight into the callee's frame | not built | a copy of about 10 instructions of a frame's 224; calls through `t_call`, the debug fill of new frames and frames that start a new chunk would all have to know |
| small flows that run no other put in place on `vm` as on `native` | not built | both engines run the same TIR, whose flows are put in place already (§4.8, §6.24) |

**Results.** Wall times in ms against main 714c5c1, `scripts/bench.py
--engines vm,native --runs 5`, three alternated series of `fib`,
`descend`, `records`, `choices`, `text` and `collatz` (best of each), then
one series of every program (load average 4-7 from other work on the
machine):

| program | Rust | vm before | after | native before | after |
|---|---|---|---|---|---|
| startup | 3.0 | 4.8 | 5.4 (noise: 4.2 → 4.1 in three more series) | 4.6 | 4.9 (noise: 4.3 → 4.3) |
| loops | 88.6 | 330.1 (3.7x) | 329.9 (3.7x, -0.1%) | 114.5 (1.3x) | 114.5 (1.3x, +0.1%) |
| collatz | 133.3 | 1055.9 (7.9x) | 1054.5 (7.9x, -0.1%) | 202.7 (1.5x) | 202.7 (1.5x, -0.0%) |
| fib | 20.2 | 207.2 (10.2x) | 172.5 (8.5x, -16.7%) | 31.0 (1.5x) | 31.1 (1.5x, +0.3%) |
| lists | 52.1 | 131.4 (2.5x) | 132.4 (2.5x, +0.7%) | 49.7 (1.0x) | 49.8 (1.0x, +0.3%) |
| records | 13.1 | 158.9 (12.1x) | 155.3 (11.8x, -2.2%) | 23.3 (1.8x) | 23.3 (1.8x, +0.0%) |
| tables | 254.0 | 321.6 (1.3x) | 322.7 (1.3x, +0.3%) | 243.4 (1.0x) | 243.4 (1.0x, +0.0%) |
| text | 104.7 | 395.6 (3.8x) | 399.2 (3.8x, +0.9%) | 169.7 (1.6x) | 170.1 (1.6x, +0.2%) |
| choices | 42.6 | 221.4 (5.2x) | 224.8 (5.3x, +1.5%) | 59.1 (1.4x) | 59.0 (1.4x, -0.1%) |
| scan | 69.3 | 148.4 (2.1x) | 150.8 (2.2x, +1.7%) | 41.2 (0.6x) | 41.9 (0.6x, +1.7%) |
| descend | 11.7 | 179.3 (15.4x) | 175.9 (15.1x, -1.9%) | 32.6 (2.8x) | 32.4 (2.8x, -0.6%) |
| names | 165.6 | 317.0 (1.9x) | 317.1 (1.9x, +0.0%) | 224.7 (1.4x) | 226.1 (1.4x, +0.6%) |

`native` does not run these operations; its times are the same within
the noise (`scan` +1.7% in this series, -0.7% in three more). The few
`vm` programs without calls in their loops that moved (`scan` +1.7%,
`choices` +1.5%, `text` +0.9%) measured +0.8 to +1.1% in three more
alternated series: the layout of the loop. A pair of flows
that run each other (`ping` and `pong`, each a call of the other and six
integer operations; `fib(33)`'s shape): 210 → 187 ms (-11%). The selfhost
check on `vm` (`prom check --selfhost --no-cache selfhost`, best of 33):
59.9 → 59.4 ms (-0.8%).

The playground, built as `playground/build.sh` builds it and run in Node
22 on a tenth of each size (best of five after one run, three alternated
series): `fib` 27.8 → 21.2 ms (-24%), the pair of flows 31.3 → 26.6
(-15%), `descend` 31.9 → 31.2 (-2%), `records` 21.5 → 22.2 (+3.4%: no
call in its loop, the same operations; V8's code for the changed loop,
the same in every variant tried), `tables` +1%, the others within 0.7%.
The module is 1 KB larger (1,528,983 → 1,530,018 bytes; 505,227 →
505,043 with brotli).

**Risks.** A place is written before the frame it belongs to and read by
that frame's `Ret` or by the unwind of a failure, and only by them: the
frame is made in the same chunk as its place (`Stack::push_linked`), so
`fr - LINK` is the place, and the stack's mark taken before the place
gives the room back. Whether a `Ret` goes back to a flow of this loop is
read from the depth, which each call raises by `1 + more` and its `Ret`
lowers by as much: it is the loop's start depth exactly when no call of
this loop is open. `CallOwn` is made only for a call whose callee is the
flow decoded (the same `Flow`), which runs typed since the loop runs it;
the native engine and a call past the depth limit still go through
`t_call`. A plan's flow is an address into the program's flows, which are
made once and never added to, and outlive every run.

**Tested.** `tests/fixtures/offline/linked.prom` (new) runs alike on every
engine: a flow running itself and two running each other, given and
giving back a record of a text, a list, an integer and a yes/no, at the
depth limit and one level past it; a record of ten integers (larger than
a 64-byte copy) through every level; failures at the bottom while every
level holds texts and lists, through one flow and through two (and past
the limit); runs from loops, one going past the limit in its last round;
runs from the branches of `together`. `tvm::tests` gets `t39` and
`t39_deep` (the same calls, a failure at the bottom holding values, 997,
998 and 999 levels), against the dynamic VM and under Miri. The checks
that ran:

- the whole suite, through `scripts/temp-check.sh`;
- `--selfhost=compare`, for `check` and `test --offline`, on `vm` and
  `native`, cold, warm and `--no-cache`, on every example, offline
  fixture and `selfhost/` (396 runs): no difference;
- every offline fixture on all five engines: the same output;
- `scripts/native-smoke.sh`;
- `scripts/bench.py --runs 1` on all programs and all five engines, every
  checksum Rust's;
- fmt; clippy by default, without default features, and for the
  playground in WebAssembly;
- Miri on the typed VM (`tvm::tests::miri`), Stacked and Tree Borrows.

### 6.40. The lexer's tokens given back for less, as built (T40, PROM-100)

T40 was to make the prom lexer faster on `native`: in the 0.13.0 numbers
(`scripts/bench.py --phases`, the `phases` test of
`tests/selfhost_bench.rs`) it took 14.4 ms on `selfhost/` against the Rust
lexer's 2.4 (6x), the parser 12.9 against 3.4 and the checker 14.2 against
4.6. Apple M1 Max; profiles taken with `samply` at 8 kHz on
`loop_check` with `PROM_BENCH_LEX=1` (new: `lexed_of` of each file of
`selfhost/`, as the `phases` test times it, 300 times in one process),
the flows' machine code named by `PROM_PERF_MAP=1`, the hottest ones
disassembled from `PROM_NATIVE_DUMP`; page faults and memory read from
`/usr/bin/time -l`.

**Profiled first.** The `lexer` column times `Session::run` of
`lexer.lexed_of`, which gives its tokens and problems back to Rust as
`Value`s; `prom check --selfhost` never does that (the lexer, parser and
checker run as one flow, §6.13), but `prom lsp --selfhost`, the
selfhost cache of `Value`s and every `Session::read` do. Of the run's
thread:

- **Making the tokens `Value`s was 64% of the run**, the lexer itself
  36% (5.1 ms of the loop's 14.3). Each token record was made by putting
  its fields in a `Vec`, sorting it by name (an insertion sort comparing
  texts: 4.5%), then moving them into the record: two allocations a
  token, one of them `malloc` on a thread whose cache of record blocks
  (32 of each size) was always empty, 13% of the run in `malloc` alone.
- **Every run's tokens stayed alive.** The program's crossings (§6.11)
  keep each list a run gives back, typed and as a `Value`, so that it is
  found if it crosses again; they let go only past 131,072 entries. A
  caller that drops what it was given (the bench, or an editor reading a
  file again on each change) left it there: the process grew by 26 MB a
  run of the lexer (2.67 GB after 100 runs, 164,980 page faults), and
  each run made its tokens in fresh pages (the growth of the file's list
  of tokens, `realloc` into new pages, was 10% of the lexer).
- **The lexer's own time** was spread over `read_line` (29%) and
  `name_at` (24%, about 27 cycles a character of a name: the loop's
  values hoisted out by Cranelift and spilled, the loop's bound stored
  and loaded again each round), then `lexed_of`, `shape_of` and `split`.
  Three operations went to the kernel through the slow path on each
  line: `problems + read.problems` (`list_concat`, almost always of an
  empty list), `last of levels` (twice), and `length of line` of a line that
  is a view (`K::TextLen`).
- Each run starts a thread of its own (`Runtime::run`): about 30 µs, and
  thread-local caches that start empty.

**Built**, each step measured on the loop (best of 50 to 60, wall time;
a machine shared with other work, so only the steps of one series are
compared):

| Step | before | after |
|---|---|---|
| a record without extra fields made a `Value` field by field, in the order of its names (`Layouts::record_to_dyn`) | 14.3 ms | 9.0 ms |
| crossings nothing else holds let go at the start of a run (`Crossings::prune`) | 8.75 | 8.4 |
| record blocks kept up to 2 MiB a thread | 8.3 | 7.8 |
| a thread's record blocks left to the next one | 7.8 | 7.5 |
| `first`, `last` and `+` of lists with an empty one in native code | 7.5 | 7.02 |
| the length of a view in native code | 7.02 | 6.88 |

- **Records made in place** (`src/typed/mem.rs`). A record whose `extra`
  word is null (or that has none, a closed record: §6.35) is made straight into a
  `value::Record` of room for its fields, written in `by_name` order,
  which is the order of their names a record keeps; integers, yes/no and
  texts are made without looking for a crossing (they are never one). A
  record with extra fields is made as before (its fields, the extra ones,
  sorted).
- **Crossings let go of what nobody holds** (`Crossings::prune`, called by
  `Runtime::typed_run` when the program's crossings are taken at the start of
  an outer run, unless blocks are counted). An entry whose `Value` is held
  by the entry alone (`Value::held_once`: its list, table or record held
  once) can never be given back, so it goes: its block's count and its
  `Value` are let go, on the run's thread, whose caches take the blocks
  again. An entry held only by another one goes in the same call. Over
  100 runs of the lexer: 2.67 GB → 47 MB, 164,980 → 5,015 page faults.
- **Record blocks kept by bytes** (`src/value.rs`, `blocks`): a thread
  keeps blocks of records of up to 12 fields, at most 2 MiB of them in all
  (enough for a file's tokens, let go by the next run before it makes the
  next file's), not 32 of each size.
- **Left to the next thread.** A thread that ends gives what it kept to a
  stash of at most four sets; the next thread that runs out of blocks
  takes one set, once, joined to its own lists in constant time (the last
  block of each list is kept). The rest goes back to the allocator as
  before.
- **Lists in native code** (`src/runtime/tvm/tnative/codegen.rs`). `x + y`
  where `y` (or else `x`) is empty is the other list, one more count of its
  block, as the kernel gives it (lists never change while held twice);
  otherwise the kernel. `first of l` and `last of l` copy the item and count
  it once more; an empty list goes to the kernel, which fails as before.
- **The length of a view** is its `char_end - char_start`, read from its
  second word in the generated code; `K::TextLen` is gone.

**Dropped.**

| attempt | measured | why dropped |
|---|---|---|
| 8,192 blocks of each size kept (a count, not bytes) | 7.84 / 7.81 ms, as the 2 MiB of bytes | as fast, but up to about 5 MB a size |
| the stash joined by walking the lists to their ends | 7.65 ms; the walk 5.9% of the run | the last block of each list kept instead (7.5) |
| runs on the caller's thread (a switch made for the measuring only) | 8.32 → 7.75-7.91 ms | not built: a thread kept for runs would keep a deep run's stack (256 MB reserved) touched, and its thread-local state, from run to run |
| Cranelift at `none` or `speed` for every flow (`PROM_NATIVE_OPT`) | 7.94 / 7.87 ms against 7.89 | the same |
| `name_at`'s loop rewritten in the generated code | not built | its cost is the register allocation of a loop whose values Cranelift hoisted (spills, a store and load of the bound each round), a change of the code generator as a whole |

**Measured** against `origin/main` (41b30cc), three alternated rounds of
`scripts/bench.py --engines vm,native --runs 5` and of `--phases` (best
of each), Apple M1 Max, load 5 to 11:

| phase (`selfhost/`, processor time) | Rust | `native` before | after | `vm` before | after |
|---|---|---|---|---|---|
| lexer | 2.3 | 14.2 ms (6.0x) | 6.9 (3.0x, -51%) | 25.0 | 19.8 (-21%) |
| parser | 3.4 | 13.3 | 13.2 | 27.8 | 28.8 (+4%) |
| checker | 4.5 | 14.3 | 13.9 (-3%) | 22.5 | 22.6 |
| in-process | 10.3 | 16.1 | 15.4 (-4%) | 50.1 | 53.2 (+6%) |
| command (wall) | 15.7 | 24.2 | 23.4 (-3%) | 58.9 | 58.4 |

The programs: `prom check --selfhost` -2.0% on `native` and -0.8% on
`vm`; every other program within 1.1% on `vm`, and on `native` within
0.8% but `choices` +2.3%, `descend` +1.5% and `scan` +5.5% (40.8 against
43.1 ms; three more alternated series of `scan`, `choices` and `descend`
alone: `scan` 39.7 against 40.9, the others even). Their flows' machine
code is the same size as before (only the kernel's numbers in it
changed), and they make no `Value`s, so these are the machine's noise.
The `vm` parser and in-process rows move with the layout of the test
binary, not with the work: a build of the same code with two reads of
the environment added in `value.rs` measured 18.3, 27.9, 22.5 and 50.4 ms
on `vm`, and the `vm` command, which runs the same flows, is even.

**Risks.** `Crossings::prune` lets go of entries that the next run of
another runtime could not find anyway (it needs the `Value`, which only
the entry held); it releases typed blocks made by earlier runs on other
threads, as `Crossings::clear` did at the end of a run for what other
runtimes kept, with the table taken out of the program (no other run reads
it meanwhile). `held_once` reads a count: a count of 1 means no other
holder exists to make another one. The stash moves blocks no one uses
between threads under a mutex; each thread keeps up to 2 MiB of freed
record blocks until it ends, and the stash up to four such sets (8 MiB)
for the life of the process. A list shared by `x + []` is held twice, so
an `add` to either copies it first, as for a list the kernel shared; the
new fixture adds to both sides after each kind of join.

**What is left.** The lexer's own code is now about 4.2 ms of the loop's
6.9 (`name_at` 1.4, `read_line` 1.4): the register allocation of loops
whose invariants Cranelift hoists, and a switch on a character as a tree
of comparisons. Making `Value`s is still about 1.5 ms (writing 216 bytes
a token into a new record) and letting them go 0.5; a thread-local lookup
for each record block taken or given is 3%; a thread a run.

**Version.** The machine code changed: `typed-native flow 17`,
`prom-cache 17`, and the kernel's table one function shorter.

**Tested.** `tests/fixtures/offline/crossing.prom` (new) runs alike on
every engine (and as on `origin/main`): a file read into records of
texts, integers and optional fields, given back whole, empty and with a
line longer than a view's 14 bytes and not ASCII; `+` of lists of
integers and of texts with the left, the right, both or neither empty,
both sides added to after; notes joined over a thousand lines; `first`
and `last` of lists of integers, texts and records; `last` and `first` of
an empty list failing while texts and lists are held; lengths of views
ASCII and not and of empty texts; records with a field their type does
not declare given back. The checks that ran:

- the whole suite, through `scripts/temp-check.sh`;
- `--selfhost=compare`, for `check` and `test --offline`, on `vm` and
  `native`, cold, warm and `--no-cache`, on `selfhost/`, every example
  and every offline fixture (408 runs): no difference;
- every offline fixture on all five engines: the same output;
- `scripts/native-smoke.sh`;
- `scripts/bench.py --runs 1` on all programs and all five engines, every
  checksum Rust's;
- fmt; clippy by default, without default features, and for the
  playground in WebAssembly;
- Miri, Stacked and Tree Borrows, on `tvm::tests::miri` (with the new
  `miri_crossings_let_go`: one runtime's runs giving back lists of
  records, some dropped before the next run and let go by it, one kept
  and given again, each run's thread leaving its blocks to the next) and
  on the typed tests of values given back and taken, copies and blocks
  (`values_round_trip`, `from_dyn_checks`, `the_edges_of_equality`,
  `copies_share`, `blocks_`).

### 6.41. The parser's tree given back for less, as built (T41, PROM-101)

T41 was to make the prom parser faster on `native`: after T40, the
`parser` column of `scripts/bench.py --phases` (the time of
`parser.read_of` of each file of `selfhost/`, less the lexer's) was
13.2 ms against the Rust parser's 3.4 (3.9x). Apple M1 Max; profiles
taken with `samply` at 8 kHz on `loop_check` with `PROM_BENCH_READ=1`
(`read_of` of each file, as the `phases` test times it, 300 times in one
process; the mode was there already), the flows named by
`PROM_PERF_MAP=1`, the hottest ones disassembled from `PROM_NATIVE_DUMP`.
The loop of reads took 19.6 ms, the loop of the lexer alone
(`PROM_BENCH_LEX=1`) 6.9.

**Profiled first.** `read_of` gives the file's tokens, its tree, its
problems and its lines back to Rust as `Value`s, as `prom lsp --selfhost`,
the selfhost cache and every `Session::read` take them. Of the run's
thread:

- **Making the result `Value`s was 46% of the run** (9.1 ms of the
  19.6), the parser itself 23% (4.5 ms), the lexer 20%. The tree is
  almost all choices with fields (the nodes of `values.expr`,
  `statements.statement`, `checker.declaration`, ...), about 30,000
  records of about seven fields a file set, and each was made as records
  were before T40: its answer and fields put in a `Vec` grown from empty,
  sorted by name with an insertion sort, then copied into the record
  (`Record::from_sorted` 6.3%, the sort 4.1%, the `Vec`'s growth 2.0%);
  §6.40 had made records without extra fields straight, not choices.
- **Then the typed tree was let go, walked a second time**: after
  `to_dyn_in`, `drop_value` of the run's result went through every block
  again to free it (`free_block_of` 6.5%, `drop_variants` 4.4%), each
  text counted once more by the first walk and once less by the second.
- The lookups of each block in the crossings (`to_dyn_in`) cost nothing
  measurable (taking them out: 14.94 / 14.87 ms against 14.95).
- **The parser's own time** is spread over its flows: `read_of` (the
  loop making `codes`) 11% of it, `primary` 8%, `end_of` 6%, `chunks_of`
  6%, `postfix` 5%; its kernels a few percent each (`lines` 6%, freeing
  temporaries 5%, joining texts 5%). Its machine code compares texts in
  place and switches on them by their words; no flow and no operation
  stands out.

**Built**, each step measured on the loop of reads (best of 60, wall
time; a machine shared with other work, so only the steps of one series
are compared):

| Step | before | after |
|---|---|---|
| a choice with fields without extra fields made a `Value` field by field, its answer among them where its name goes (`VariantOption::kind_at`, `Layouts::fields_to_dyn`) | 19.59 ms | 15.43 |
| what a run gives back taken apart as it is made a `Value` (`Layouts::take_dyn_in`) | 15.45 | 14.96 |
| the thread's arena found once for the whole result, not once a block | 14.96 | 14.85 |
| fields of integers, yes/no and texts made from the field alone (`Field::direct`) | 14.85 | 14.72 |
| fields written straight into the record's room, counted once at the end (`Record::room`, `Record::set_len`) | 14.72 | 14.50 |

The lexer's loop went from 6.9 to 6.8 ms with the last two (its tokens
are records made the same way).

- **Choices made in place** (`src/typed/mem.rs`, `src/typed/layout.rs`).
  Each option of a choice with fields knows how many of its fields'
  names come before `kind` (`kind_at`, found when the layouts are made;
  none for an option with a field of that name). A value of an option
  whose `extra` word is null is made straight into a `value::Record` of
  room for its fields and answer: the fields in the order of their names,
  the answer written when its place comes. Records without extra fields
  are made by the same code (§6.40). Answers outside the list and values
  with extra fields are made as before.
- **What a run gives back is taken apart** (`Layouts::take_dyn_in`,
  called by `t_enter` for the result of an outer run instead of
  `to_dyn_in` then `drop_value`). The walk that makes the `Value` frees
  the typed value as it goes: a block held by the result alone (a count
  of 1: not shared between threads, not immortal) that no crossing has or
  keeps (§6.11, §6.40) has its fields read and its texts moved, not
  counted again, then is freed at once, its parts already gone; a field
  left out is dropped. A record kept in place, an optional value and a
  choice kept in place are taken the same way. Anything else (a block
  held twice, one a crossing has or keeps, a table, a value with extra
  fields, an answer outside the list) is converted, then let go, as
  before. The `here` of the thread's arena is found once.
- **Fields known from the field.** Each field of a body says whether its
  type is an integer, yes/no or a text (`Field::direct`), so making its
  `Value` reads no layout.
- **Fields written in place.** `Record::room` gives the room of a new
  record, its fields written there in order; `Record::set_len` counts
  them once at the end. A failure between the two leaves the fields
  written uncounted: never dropped, never read.

**Dropped.**

| attempt | measured | why dropped |
|---|---|---|
| the crossings not looked in for blocks inside the result | 14.94 / 14.87 ms against 14.95 | the same |
| record blocks of `Value`s made from the typed engine's arena (the blocks the walk frees, of the same sizes) | not built | `malloc` is about 6% of the loop, but a `Record` would have to say which allocator made it everywhere it is freed or grown (`realloc`), and the arena never gives memory back to the system |
| the thread-local lookup of `Record::with_capacity` done once a result | not built | 1.5% of the loop; every function that makes a `Value` would take the thread's blocks as an argument |

**Measured** against `origin/main` (0d6a624), three alternated rounds of
`scripts/bench.py --engines vm,native --runs 5` and of `--phases` (best
of each), Apple M1 Max:

| phase (`selfhost/`, processor time) | Rust | `native` before | after | `vm` before | after |
|---|---|---|---|---|---|
| lexer | 2.4 | 6.9 ms | 6.8 | 18.1 | 18.1 |
| parser | 3.3 | 12.7 | 8.0 (2.4x, -37%) | 27.8 | 22.4 (-19%) |
| checker | 4.5 | 14.1 | 13.9 | 22.5 | 22.4 |
| in-process | 10.3 | 15.4 | 15.5 | 50.0 | 50.3 |
| command (wall) | 15.6 | 23.5 | 23.8 | 58.3 | 58.5 |

The `native` columns are the best of six rounds (one `native` round of
`main` measured the parser at 16.6 ms, the others 12.7 to 13.3); the
in-process and command rows do not make the tree a `Value` (§6.13) and
move within the machine's noise (`scripts/bench.py`'s own row of `prom
check --selfhost`: 25.8 → 24.8 ms on `native`, 60.3 → 59.9 on `vm`).

The programs, best of three rounds (wall time, ms):

| program | Rust | `vm` before | after | `native` before | after |
|---|---|---|---|---|---|
| startup | 2.8 | 4.4 | 4.5 | 4.5 | 4.7 |
| loops | 90.3 | 330.1 | 333.6 | 116.7 | 117.0 |
| collatz | 135.6 | 1061.3 | 1065.2 | 207.1 | 206.4 |
| fib | 20.4 | 172.5 | 175.0 | 31.4 | 30.9 |
| lists | 52.2 | 132.0 | 131.8 | 49.8 | 49.6 |
| records | 13.3 | 155.6 | 155.6 | 23.5 | 23.2 |
| tables | 253.3 | 326.4 | 322.5 | 246.2 | 240.8 |
| text | 105.4 | 398.1 | 394.1 | 171.3 | 168.6 |
| choices | 42.5 | 224.5 | 224.3 | 58.5 | 58.7 |
| scan | 68.1 | 147.6 | 148.6 | 40.2 | 40.2 |
| descend | 11.7 | 178.1 | 177.9 | 32.8 | 32.4 |
| names | 166.7 | 313.5 | 313.1 | 224.7 | 224.8 |

`startup` (+4% on `native`) and `fib` on `vm` (+1.4%) were run again,
alternated, three times with `--runs 9`: `startup` 4.3-4.7 ms before
against 4.4-4.5 after on `vm` and 4.5-4.7 against 4.6 on `native`, the
same; `fib` on `vm` 172.2-174.6 against 174.7-176.0. None of these
programs gives back more than a number, and none of the code they run
changed: the code of the typed VM is the same, so `fib`'s 1.4% is the
layout of the binary, as in §6.40.

**Risks.** `take_dyn_in` frees blocks while it reads them: it takes a
block only when its count is 1 on this thread, so no other holder can
read it afterwards; a count of -1 (shared) or 0 (immortal: the empty
list, an option without fields) is never taken. A block a crossing
keeps (lists and tables at the top of the result or right inside it) or
has is converted and let go as before, so the crossings' entries stay
whole. Texts are moved out of the typed memory, which is forgotten after:
the caller frees nothing again (`t_enter` drops nothing of the result).
`Record::room` writes fields before the record counts them: a panic in
between leaks them, never drops them twice. A choice option with a
field named `kind` is made as before. The `Value`s made are the same,
field for field and in the same order, as `same_value` checks
(`miri_given_back_taken`).

**What is left.** The parser's own code is about 4.5 ms of the loop's
14.5, spread over its flows; making the tree `Value`s is about 2.5 ms
(30,000 records, a `malloc` each, about 80 ns a record), the tokens'
about 2; each run's thread starts empty.

**Version.** No format changed: the machine code is the same, and the
`Value`s given back are the same, so the caches are kept.

**Tested.** `tests/fixtures/offline/taken.prom` (new) runs alike on
every engine (and as on `origin/main`): a tree of choices with fields
300 levels deep, held once and given back two records deep, held twice
(the same nodes in the tree and in lists, a list in two fields, a leaf
in two lists); options with fields named before `kind`, right before
it, after it, all before, all after, none; optional fields there and
left out; texts empty, short, long and not ASCII; choices kept in place,
alone, in a list and optional; an answer given and given back; records
with a field their type does not declare. The checks that ran:

- the whole suite, through `scripts/temp-check.sh` (the engines'
  test counts the blocks of every run of the typed VM and native code);
- `--selfhost=compare`, for `check` and `test --offline`, on `vm` and
  `native`, cold, warm and `--no-cache`, on `selfhost/`, every example
  and every offline fixture (420 runs): no difference;
- `taken.prom` on all five engines and on `origin/main`: the same
  output;
- `scripts/native-smoke.sh`;
- `scripts/bench.py --runs 1` on all programs and all five engines, every
  checksum Rust's;
- fmt; clippy by default, without default features, and for the
  playground in WebAssembly;
- Miri, Stacked and Tree Borrows, on `tvm::tests::miri` (with the new
  `miri_given_back_taken`: a tree of choices with fields given back at
  three depths, against the dynamic VM, blocks counted) and on the typed
  tests of values and blocks (`values_round_trip`, `from_dyn_checks`,
  `the_edges_of_equality`, `copies_share`, `blocks_`).

**Found.** A record literal giving a text where a field's type is a
choice without fields (`tint: "green"` for `tint: colour`) is accepted by
the checker and runs on `tree` and `vm-dyn`, but fails on the typed
engines (`a value of another type than the checker's: expected an
answer, got text`), on `origin/main` too. Left for a ticket of its own;
`taken.prom` gives the answer as an input instead. Fixed by PROM-102: the
lowering makes quoted text that the checker found to be an answer of a
choice without fields that option, a constant (core.md §4.2), and
`tests/fixtures/offline/quoted_answers.prom` covers it on every engine.

### 6.42. The trees given to the checker made typed for less, as built (T42, PROM-103)

T42 was to make the prom checker faster on `native`: after T41, the
`checker` column of `scripts/bench.py --phases` (the time of
`Session::check` of `selfhost/`, each file read before by
`Session::read`) was 13.9 ms against the Rust checker's 4.5 (3.1x); the
target was at most 2.5x. Apple M1 Max; profiles taken with `samply` at
8 kHz on `loop_check` with `PROM_BENCH_CHECK=1` (new: each file read
into a `Session::new`, then its `check` timed, as the `phases` test
does, 300 times in one process), the flows named by `PROM_PERF_MAP=1`.
The loop's best check took 13.5 ms on `native`, 21.8 on `vm`.

**Profiled first.** The column times one run of
`checker.check_sources`, given every file's `read` (its tokens and tree)
as the `Value`s `Session::read` kept; `prom lsp --selfhost` checks this
way. Of the run's thread:

- **Making the trees typed was 42% of the run** (`Layouts::adopt_in`,
  the `FromDyn` of the input), the checker's flows 51%, letting the
  given trees go at the end 8%. The tokens cost nothing: the crossings
  keep each list a run gives back (§6.11, §6.40), so the tokens list a
  read gave back is found there typed. The tree is a record kept in place
  (`checker.tree`) whose `declarations` list is a level deeper than the
  crossings keep, so it is made again, node by node.
- Each record was made by looking every field up by its name in a hash
  map (`Body::index`, the names compared with `memcmp`: 7% of the walk),
  marking it in a `Vec` of the fields seen (an allocation a record), then
  going through the fields again for those left out; each choice with
  fields found its option by comparing its answer with every option's
  name (`Text::eq` called each time: 6.5% of the walk). Of the walk,
  `adopt_body` and `adopt_new` were 47% by themselves.
- **The checker's own time** is spread over its flows (`check_statement`,
  `type_of`, `check_expr`, `lookup`, ...); tables (`TableIndex::get`
  and SipHash, about 9%), texts compared and joined, a few percent each.

**Built**, measured on the loop of checks (best of 40, wall time, three
alternated series):

| Step | before | after |
|---|---|---|
| a record's fields made beside its type's in the order of their names, integers, yes/no and texts written from the field alone (`Layouts::adopt_body`) | 13.38 ms | 9.86 |

- **Fields walked together** (`src/typed/mem.rs`). A `Value` record keeps
  its fields in the order of their names, and so does a body's
  `by_name`: `adopt_body` walks the two together, so each given field
  meets its declared field without a lookup (names compared by address
  first: a record made by the typed engines has the layouts' own names);
  a declared field passed over is left out (`missing` and its bit, as
  before), a given field with no declared one is an extra field (or, for
  a closed record type, the value runs on the dynamic engine, §6.35), and
  `kind` is passed over for a choice with fields. A field whose type is
  an integer, yes/no or a text (`Field::direct`, §6.41) is written from
  the `Value` alone when it is one; anything else goes through
  `adopt_in`, which fails as before. No `Vec` of the fields seen: the
  first required field left out (in the order of declaration) is kept as
  a number, and is the error once the given fields are made, as before.

**Dropped.**

| attempt | measured | why dropped |
|---|---|---|
| a record kept in place and an optional value not a level deeper for the crossings (`KEPT_DEPTH`), so the tree's `declarations` are kept typed by the read that gave them and found by the check | checker 13.50 → 7.10 ms; the loop of reads 14.62 → 15.37 (+5%) | the parser phase slower (each tree converted, not taken apart, §6.41, kept twice, typed and as a `Value`, and let go by the next run's prune); the target is met without it |
| a record not looked for among the crossings unless one was kept there (`Crossings::keep_made`) | 9.72 / 9.73 ms | the same |
| a choice's option found by the two words of a short answer, not by `Text::eq` called for each option: the words kept in a list of the choice's own (`Variant::answers`), in each option (`VariantOption::words`), or read from both texts | checker 9.89 → 9.68 ms (`Text::eq` was 3.7% of the run) | each moved other work by 5%, where no option is looked for: `loops` on `vm` 335 → 351 ms with the list (two alternated series of `--runs 9`), `prom check --selfhost --no-cache` of the examples on `vm` 92.5 → 97.5 ms with the other two (five series of `--runs 15`), against 335 and 91.5 without the step; a gain of 2% not worth such a lottery of the binary's layout |

**Measured** against `origin/main` (912c544), three alternated rounds of
`scripts/bench.py --engines vm,native --runs 5 --phases` (best of each),
Apple M1 Max, a machine shared with other work (load 5 to 14):

| phase (`selfhost/`, processor time) | Rust | `native` before | after | `vm` before | after |
|---|---|---|---|---|---|
| lexer | 2.3 | 6.9 ms | 6.9 | 18.2 | 18.2 |
| parser | 3.4 | 8.1 | 8.1 | 22.7 | 21.7 |
| checker | 4.5 | 13.4 (3.0x) | 9.9 (2.2x, -26%) | 22.2 | 18.5 (-17%) |
| in-process | 10.3 | 15.5 | 15.4 | 51.8 | 50.1 |
| command (wall) | 15.9 | 24.1 | 24.1 | 61.8 | 59.0 |

The in-process and command rows run the lexer, parser and checker as
one flow (§6.13), with no tree given as a `Value`, and do not change.

The programs, best of three rounds (wall time, ms):

| program | Rust | `vm` before | after | `native` before | after |
|---|---|---|---|---|---|
| startup | 3.4 | 4.5 | 4.5 | 4.5 | 4.5 |
| loops | 88.9 | 330.1 | 329.9 | 115.1 | 115.1 |
| collatz | 133.3 | 1060.8 | 1057.5 | 203.0 | 204.1 |
| fib | 20.1 | 172.4 | 172.3 | 30.8 | 31.1 |
| lists | 52.5 | 132.7 | 132.1 | 49.8 | 50.0 |
| records | 13.3 | 155.8 | 155.7 | 23.2 | 23.8 |
| tables | 253.1 | 322.5 | 323.8 | 240.2 | 241.7 |
| text | 105.3 | 399.5 | 397.1 | 171.8 | 172.7 |
| choices | 42.1 | 224.5 | 226.1 | 59.8 | 59.6 |
| scan | 69.3 | 150.7 | 149.9 | 41.7 | 42.0 |
| descend | 12.1 | 177.7 | 176.7 | 33.7 | 33.0 |
| names | 166.7 | 315.1 | 313.4 | 226.5 | 225.7 |
| `prom check --selfhost` | 16.9 | 61.8 | 61.1 | 25.5 | 25.3 |

`records` on `native` (+2.2%) was run again, alternated, three times
with `--runs 9`: 23.3-23.6 ms before against 23.4-23.5 after, the same;
`prom check --selfhost --no-cache` of the examples on `vm` (the phases'
command column, +1.9%), twice with `--runs 15`: 91.9 and 92.8 ms before
against 92.4 and 93.3 after.

**Risks.** `adopt_body` relies on the order of a record's fields (each
name once, sorted, which `value::Record` keeps) and of `by_name` (sorted
by the same order of `str`, when the layouts are made); a given field
out of that order would be taken for an extra one, never written out of
its room. The direct fields are written only when the `Value` is the
field's kind (an integer, yes/no or text); otherwise `adopt_in` reports
the error, after which the caller drops what was made, as before (every
field not reached is zero).

**What is left.** Making the trees typed is about 23% of the run now
(the walk, a block a node, a lookup of each list and record in the
crossings, an option found by comparing texts), letting them go at the
end 12%, the checker's flows the rest: tables hashed with SipHash, texts
compared, joined and split.

**Version.** No format changed: the machine code and the values are the
same, so the caches are kept.

**Tested.** `miri_given_adopted` (new, `tvm::tests`): a tree of choices
with fields given to a run as `Value`s at three depths, options with
fields named before `kind`, after it and both, optional fields there and
left out, integers, texts and yes/no, an option whose name is longer than
14 bytes, an option without fields, and the same tree with a field its type does not declare
(which runs on the dynamic engine), against the dynamic VM, blocks
counted. The checks that ran:

- the whole suite, through `scripts/temp-check.sh`;
- `--selfhost=compare`, for `check` and `test --offline`, on `vm` and
  `native`, cold, warm and `--no-cache`, on `selfhost/`, every example
  and every offline fixture (432 runs): no difference;
- `scripts/native-smoke.sh`;
- `scripts/bench.py --runs 1` on all programs and all five engines, every
  checksum Rust's;
- fmt; clippy by default, without default features, and for the
  playground in WebAssembly;
- Miri, Stacked and Tree Borrows, on `tvm::tests::miri` (with the new
  `miri_given_adopted`) and on the typed tests of values and blocks
  (`values_round_trip`, `from_dyn_checks`, `the_edges_of_equality`,
  `copies_share`, `blocks_`).

### 6.43. `descend` faster on `native`: pages faulted in ahead, integers compared as integers first, the empty list counted with one test, as built (T43, PROM-104)

T43 was to make `descend` faster on `native`: after T42 it took 32.5 ms
against Rust's 11.7 (2.8x), the worst ratio of all the programs; the
target was at most 2.2x, no other program or engine slower. §6.31,
§6.32, §6.34 and §6.36 took it on before: calls measured and left
(§6.31), records holding texts kept in place (§6.32), results kept where
the caller wants them (§6.34), large lists kept in their own mappings
(§6.36). Apple M1 Max, macOS, a machine shared with other work (load 4
to 8); profiles taken with `samply` at 20-50 kHz, the flows named by
`PROM_PERF_MAP=1`; cycles, instructions and page reclaims as
`/usr/bin/time -l` counts them for the whole process (its helper threads
too), medians of 9 to 15 runs alternated between the builds, Rust's own
time watched and rounds where it moved thrown away.

**Profiled first.** `descend` makes a cursor of 2.5 million tokens
(`make_cursor`: a list of texts and a list of their positions), parses
it by recursive descent (`sum`, `product`, `primary`, `peek`), and lets
it go. Wall time, `native`, main:

| part | ms | what it is |
|---|---|---|
| the start | about 4.4 | starting prom, the project and the cached code read (`startup`'s; §6.36) |
| `make_cursor` | about 11.2 | of it, 5.5-6 ms page faults: 5,428 reclaims against Rust's 2,483 (80 MB of lists: a text is 24 bytes, Rust's token one) |
| the parse | about 17 | about 370 million instructions at about 6.5 a cycle: records made and copied per call, counts |
| letting `cur` go | 1.3-2 | 2.5 million texts looked at, 60 MB given back |

In cycles: about 100 million against Rust's 32 (the start about 11
against Rust's 5.8). In the parse, every call copies the cursor's
`errors` list, which is always `[]` (the immortal empty list, count 0):
each count of it took the path for a block counted by one thread first
(above zero?), then the one for a shared block (below zero?), then
nothing, three branches taken; and `peek`'s and `primary`'s comparisons
of positions with the cursor's length, integers neither of which is
known to be below 2^53 (§6.17), were made as numbers: two conversions to
`f64` and a comparison of floats before each branch.

**Built**, each step measured against the one before on `descend`,
`native` (15 runs alternated; wall time with `/usr/bin/time`'s own 2-3
ms in it), then all of them against main (9 to 15 runs):

| step | wall | cycles | instructions | page reclaims |
|---|---|---|---|---|
| pages faulted in ahead, large lists grown by a quarter | -3.7 ms (-11%) | +1 to +3% (the thread's) | the same | 5,428 → about 5,900 |
| integers compared as integers first | within noise | -1 to -2% | -5 M (-1%) | the same |
| the empty list and options without fields counted with one test | within noise | about -4% | -24 M (-5%) | the same |
| all, against main | 36.7 → 32.0 ms (-13%) | 104.0 → 101.3 M (-3%) | 505.9 → 481.0 M (-5%) | 5,428 → 5,914 |

- **Pages faulted in ahead** (`src/typed/mem.rs`, `mod ahead`). A page
  of a new mapping costs about a microsecond the first time it is
  written (the kernel finds it and zeroes it); filling `descend`'s large
  lists is mostly that. Now, when a large block (§6.36) is made, taken
  from the one kept, or grown, the pages past those it ever used up to
  its new size are given to a thread of their own (`prom-pages`, started
  the first time, 64 KB of stack) that calls `madvise(MADV_WILLNEED)` on
  them a megabyte at a time: the kernel faults them in on that thread
  while the list is written on its own. Ranges under 256 KB are left to
  fault as they are written. It only advises: no memory is read or
  written by it, and a range unmapped meanwhile is an error returned,
  not a fault. §6.36 dropped `MADV_WILLNEED` called on the writing
  thread, which only moves the faults; here they overlap with the work.
- **Large lists grow by a quarter.** A list grows to twice its room
  (§6.26); for a large one, all of that room faulted in ahead is memory
  the list may never use (`descend`'s largest memory 86 → 106-111 MB when
  it was). A large list's block now grows by a quarter of its room, or
  to what it needs when that is more (a `Reserve` or a run of `add`s,
  §6.34), never past what it wants (`grow_list` takes `need` and `want`).
  It grows in place in its mapping (§6.36), nothing copied, so growing
  more often costs a call and a range for the thread. The pages faulted
  in ahead and never written are memory still: at most a quarter of the
  list's room. Largest memory (`/usr/bin/time -l`, two runs each):
  `descend` 86-90 → 91-96 MB, `choices` 168-172 → 190-194, `scan`
  199 → 235 (+18%).
- **Integers compared as integers first** (`Gen::int_branch`). A
  comparison of two integers as numbers that ends a block, whose branch
  alone reads it, is compiled with the branch: compared as integers,
  then as numbers only on the side the integers do not settle, on a path
  of its own. The conversion to `f64` never goes down as its integer
  goes up, so `a < b` false of the integers is false of their numbers,
  and `a <= b` true is true (the same for `>`, `>=`, `is`, `is not`);
  only two integers of 2^53 or more that round to one number take the
  other path, where they are compared as before.
- **Counts that never change, one test** (`Gen::often_immortal`). A
  list's block or a choice's (with fields) is often immortal: every `[]`
  is the one empty list, every option without fields of a choice is its
  one block (`Fixed`). Their counts now test for zero first (nothing to
  do, one branch), then for below zero (shared) or above (one thread).
  Other blocks are immortal only as a kept program's constants, and test
  for one thread first, as before: done for every block, `names` was
  1.2% slower in cycles (the code laid out and its registers given out
  otherwise).

**Dropped.**

| attempt | measured | why dropped |
|---|---|---|
| large lists grown to twice their room, all of it faulted in ahead | the same wall time as by a quarter; largest memory 86 → 106-111 MB | memory |
| only half the new room faulted in ahead | -2 ms against -3.7 | less gain |
| pages faulted in with `mlock`/`munlock` on the thread | slower than `madvise` | slower |
| superpages (`VM_FLAGS_SUPERPAGE_SIZE_2MB`) for large blocks | `mach_vm_allocate` fails (`KERN_INVALID_ARGUMENT`) on arm64 macOS | not there |
| other chunk sizes, skipping the first megabyte | within noise | no gain |
| the length of a list kept in a register through a run of `add`s (§6.34), not loaded again after each store | `descend` -4 million instructions (-1%), wall and cycles the same; `make_cursor` alone the same | no gain |
| letting the cursor go on another thread, or later | 1.3-2 ms of the run is letting `cur` go, bound by memory (60 MB) | a block's count is not atomic on its owner's thread (§4.5): another thread cannot let it go; and on a busy machine the wait for that thread could be more than the work |
| no `deep` checks and no `tick`s in the parse at all (an upper bound, not a change) | at most 0.5 ms | not worth one |

**What is left.** About 28-30 ms of `descend` on `native`, against
Rust's 12-13 (both with the start):

- the start, about 4.4 ms against Rust's 2.5-3: files read, the kept
  program verified (§6.25), the binary loaded (§6.36);
- `make_cursor` about 7 ms: 80 MB written (a text is 24 bytes, Rust's
  token one byte; §6.34 says why shorter texts were not built), its
  page faults about 3,400 more than Rust's, now partly off the thread;
- the parse about 15 ms: records made and copied per call, each holding
  the cursor's list (counted), deep checks and ticks, about 2-3x Rust's;
- letting `cur` go, 1.3-2 ms.

The calls themselves were measured in §6.31 (their entries and exits
1-2%); a call saves the twelve registers the callee keeps and finds its
callee through three loads; neither is worth more than a few percent.

**Measured** against main 5b633b0, each program alternated between the
two builds and Rust (`native` 9 rounds, `vm` 5), medians; wall time in
ms with `/usr/bin/time`'s own 2-3 ms in it (so ratios to Rust read lower
than `scripts/bench.py`'s), cycles and instructions of the process. Load
4-6; a run of `scripts/bench.py` over all programs, one build after the
other, was thrown away (load 7 → 27, Rust's own times moved by up to
28%).

`native`:

| program | Rust | before | after | cycles before | after | instructions before | after |
|---|---|---|---|---|---|---|---|
| startup | 5.5 | 7.4 | 7.4 | 12.2 M | 11.8 M | 31.3 M | 31.6 M |
| loops | 92.6 | 118.8 | 119.6 | 365.9 M | 365.6 M | 1,431.5 M | 1,431.8 M |
| collatz | 139.0 | 207.9 | 209.9 | 649.1 M | 648.9 M | 2,239.8 M | 2,240.0 M |
| fib | 23.4 | 33.9 | 34.1 | 95.3 M | 95.2 M | 509.5 M | 509.6 M |
| lists | 58.6 | 54.9 | 52.9 (-4%) | 158.7 M | 159.5 M | 715.7 M | 716.8 M |
| records | 16.1 | 26.2 | 26.5 | 70.6 M | 71.1 M | 494.6 M | 494.9 M |
| tables | 262.3 | 247.0 | 249.0 | 761.7 M | 765.5 M | 3,766.3 M | 3,767.1 M |
| text | 110.6 | 178.6 | 181.7 (+2%) | 545.6 M | 557.0 M (+2.1%) | 2,627.5 M | 2,626.8 M |
| choices | 52.1 | 68.3 | 60.1 (-12%) | 194.5 M | 197.9 M | 729.0 M | 735.2 M |
| scan | 79.7 | 51.4 | 41.1 (-20%) | 139.3 M | 149.8 M | 566.2 M | 580.0 M |
| descend | 14.8 | 36.7 | 32.0 (-13%) | 104.0 M | 101.3 M | 505.9 M | 481.0 M |
| names | 170.8 | 229.9 | 231.1 | 708.4 M | 710.6 M | 3,762.7 M | 3,762.4 M |

`vm`:

| program | Rust | before | after | cycles before | after |
|---|---|---|---|---|---|
| startup | 6.1 | 7.5 | 7.6 | 11.6 M | 11.5 M |
| fib | 24.6 | 180.7 | 179.8 | 542.3 M | 541.8 M |
| lists | 58.0 | 137.4 | 134.1 (-2%) | 415.8 M | 416.7 M |
| records | 16.6 | 161.4 | 159.7 | 489.3 M | 488.3 M |
| text | 112.5 | 410.8 | 415.1 (+1%) | 1,262.3 M | 1,280.1 M (+1.4%) |
| choices | 49.5 | 237.0 | 225.2 (-5%) | 725.1 M | 724.8 M |
| scan | 78.9 | 162.6 | 147.5 (-9%) | 487.6 M | 485.3 M |
| descend | 15.1 | 188.0 | 180.3 (-4%) | 571.1 M | 568.2 M |

`descend` through `scripts/bench.py --engines vm,native --runs 9`, four
rounds alternated between the builds (load 7-8), best of each: Rust
12.8 ms, `native` 35.7 → 28.4 (2.8x → 2.2x), `vm` 180.4 → 175.1.

`scan`, `choices` and `lists` are faster for the pages faulted in ahead
(their lists are large); their cycles grow by the thread's. **`text`
is 2% slower** in cycles on both engines, with the same instructions,
and its native code is not what changed: its flows' machine code with
every count testing for zero first (the first form of the step above)
measured the same as main, and that of the build here differs from it
in two flows that are not hot. The time grew in the Rust kernel's
`integer_of` and `Text::of_int` (+34% and +22% of their samples): the
hot loop of `integer_of`, which reads the digits, sits across a 4 KB
boundary of the binary in this build (at `0x…1ff8`-`0x…200c`), and its
samples went from 108 to 176. The code of the kernel is the same; where
the linker puts it moved with the code generator's size. Neither the
cause nor a cure is in this change, so it is kept and noted here.

**Risks.** The thread that faults pages in only advises the kernel: a
range freed, unmapped or mapped again before it is reached costs at
most a call that fails or pages faulted in for nothing. The queue is
behind a lock; the thread waits on a condition variable when there is
nothing to do and lives as long as the process. Without it (it could
not be started), nothing is faulted in ahead. Growing by a quarter is
only for large blocks, on macOS, with the arena, outside Miri;
everywhere else a list grows as before. `int_branch` is the comparison
as numbers on every path it gives yes or no on its own: integers
compared as integers settle only the side where the numbers must agree.

**Version.** The machine code changed: `typed-native flow 19`,
`prom-cache 19`.

**Tested.** `tests/fixtures/offline/branches.prom` (new) alike on every
engine: every comparison of two integers in a branch at 2^53 and past
it, below -2^53 and at the ends of the integers (`2^53 + 1` against
`2^53`: the same number), the same in a loop walked past them; the empty
list given to flows, kept in records and lists, copied, let go and added
to; options without fields among options with them; two lists grown past
2 MB by runs of `add`s. `a_large_list_grows_by_a_quarter` (new,
`src/typed/tests.rs`): a large list's block grown by a quarter, to what
it needs, and to what it wants, its items kept and its room written to
its end (under Miri and without the arena, grown to what it wants). The
thread and the growing by a quarter are not compiled under Miri, as
§6.36's mappings are not. The checks that ran:

- the whole suite, through `scripts/temp-check.sh`;
- `--selfhost=compare`, for `check` and `test --offline`, on `vm` and
  `native`, cold, warm and `--no-cache`, on `selfhost/`, every example
  and every offline fixture: no difference;
- `scripts/native-smoke.sh`;
- `scripts/bench.py --runs 1` on all programs and all five engines, every
  checksum Rust's;
- fmt; clippy by default, without default features, and for the
  playground in WebAssembly;
- Miri, Stacked and Tree Borrows, on `tvm::tests::miri` and on the typed
  tests of values and blocks (`blocks_`, `a_list_let_go_is_taken`,
  `a_large_list_grows_by_a_quarter`).

### 6.44. Pages faulted in ahead, bounded, as built (T44, PROM-105)

T44 was to bound the memory §6.43 cost while keeping most of its time:
pages faulted in ahead stay resident whether or not the list ever writes
them, and a large list grew by a quarter of its room with all of that
quarter faulted in, so a list that stopped growing kept up to a quarter
of its room resident for nothing (`scan`'s largest memory 190 → 224 MB,
`choices` 160 → 181, `lists` 45 → 51, `descend` 82 → 87). The target:
the largest memory of every bench program within 5% of main before
§6.43 (5b633b0, the 0.14.0 release), and `descend` and `scan` on
`native` keeping at least 80% of §6.43's gain. Apple M1 Max, macOS, a
machine shared with other work (load 4 to 7); largest memory as
`/usr/bin/time -l` reports it (the most of five runs), wall time from
`scripts/bench.py --engines native,vm --runs 9`, four rounds alternated
between the three builds, Rust's own time watched (within 3% in every
round; none thrown away).

**Built** (`src/typed/mem.rs`, `mod large`):

- **A large list grows by at most 512 KB at a time** (`STEP_MOST`): by a
  quarter of its room, at most 512 KB of it, or to what it needs when
  that is more (a `Reserve` or a run of `add`s, §6.34). It grows where
  it is in its mapping (§6.36), nothing copied: a 60 MB list grows about
  120 times, each a call, a head written and a range given to the
  thread.
- **A window faulted in past the end** (`WINDOW`, 512 KB). When a large
  block grows, the pages from where it was asked for before up to 512 KB
  past its new end (within its mapping's room) are given to the
  `prom-pages` thread. The list's next step is then being faulted in
  while this one is written, rather than from the moment the writer
  reaches it.
- **How far was asked for, in the block's head** (its fourth word, at
  byte 24 of the mapping: the head was 32 bytes with three used). A range
  is never asked for twice, the block kept for the next (§6.36) keeps
  it, and a range too short for the thread (under 256 KB) is left for
  the next to start from. A block moved to a new mapping starts it at the
  pages it moved.

So the pages faulted in ahead that a list that stops growing never
writes are at most a step and a window, 1 MB, against a quarter of its
room before.

**Measured first**, one build with the step and the window read from the
environment (for the measuring only, not kept), `native`, 7 to 9 runs
alternated, medians of wall time (with `/usr/bin/time`'s own 2-3 ms),
largest memory in MB:

| step most / window | `descend` ms | MB | `scan` ms | MB | `choices` ms | MB |
|---|---|---|---|---|---|---|
| before §6.43 (main 5b633b0) | 34.2-34.5 | 81.8 | 41.6-41.8 | 189.8 | 60.2-61.5 | 159.6 |
| a quarter / none (§6.43) | 28.5-28.8 | 86.6 | 31.9 | 223.6 | 51.7-52.0 | 180.5 |
| a quarter / 512 KB | 28.4 | 87.6 | 31.5 | 224.1 | 52.4 | 181.0 |
| 2 MB / 2 MB | 28.5 | 87.6 | 31.5 | 192.3 | 51.8 | 162.5 |
| 1 MB / 4 MB | 28.6 | 91.6 | 31.5 | 194.7 | 51.4 | 163.9 |
| 1 MB / 1 MB | 28.7 | 85.5 | 32.0 | 191.6 | 51.5 | 160.9 |
| 1 MB / 512 KB | 28.3 | 84.6 | 31.6 | 191.2 | 51.6 | 160.4 |
| **512 KB / 512 KB (built)** | 28.3-28.6 | 83.6 | 31.3-31.6 | 190.8 | 51.6-51.8 | 160.6 |
| 256 KB / 512 KB | 28.6 | 83.1 | 31.6 | 190.5 | 51.7 | 160.3 |
| 512 KB / none | 28.9 | 82.5 | 35.0 | 190.3 | 55.7 | 160.0 |
| 128 KB / none | 30.4 | 81.8 | 41.8 | 189.9 | 60.8 | 159.7 |

The time is the same from 256 KB to 2 MB, with a window; the memory
grows with the step and the window (`descend` keeps two lists, so twice
their sum). Without a window the thread starts where the writer is and
`scan` loses a third of the gain; steps under the thread's 256 KB give it
nothing to do.

**Dropped.**

| attempt | measured | why dropped |
|---|---|---|
| a window, the list still growing by a quarter | the memory of §6.43 (`scan` 224 MB) | the quarter is what is faulted in |
| small steps without a window | `scan` 35.0 ms against 31.3, `choices` 55.7 against 51.8 | less gain |
| steps of 128 KB without a window | as before §6.43 | ranges under 256 KB are left to fault as they are written |
| steps and windows of 1 MB, 2 MB, 4 MB | the same time, more memory (`descend` 85.5-91.6 MB) | memory |
| 256 KB steps | the same time and memory as 512 KB, twice the calls | no gain |

**Measured** against main before §6.43 (5b633b0) and main after it
(da2df6a). Largest memory, MB, the most of five runs (`/usr/bin/time
-l`); programs without large lists (`startup`, `loops`, `collatz`,
`fib`, `records`, `tables`, `text`, `names`) the same within 0.3 MB on
both engines:

| program | engine | before §6.43 | §6.43 | now | now against before |
|---|---|---|---|---|---|
| lists | `native` | 45.2 | 50.7 | 46.4 | +2.7% |
| lists | `vm` | 44.6 | 50.1 | 45.9 | +2.9% |
| choices | `native` | 159.6 | 180.5 | 160.5 | +0.6% |
| choices | `vm` | 159.0 | 179.9 | 160.0 | +0.6% |
| scan | `native` | 189.9 | 223.7 | 190.9 | +0.5% |
| scan | `vm` | 189.4 | 223.2 | 190.3 | +0.5% |
| descend | `native` | 81.8 | 86.6 | 83.5 | +2.1% |
| descend | `vm` | 81.6 | 86.3 | 83.3 | +2.1% |

Wall time, `scripts/bench.py --runs 9` (best of nine), median of four
rounds alternated, ms; Rust's own `descend` 11.4-11.9, `scan`
66.9-68.8:

| program | engine | before §6.43 | §6.43 | now | §6.43's gain kept |
|---|---|---|---|---|---|
| descend | `native` | 32.5 | 26.6 | 26.3 | 100% (within noise) |
| scan | `native` | 40.1 | 30.1 | 29.3 | 100% (within noise) |
| choices | `native` | 57.9 | 50.0 | 49.4 | 100% |
| lists | `native` | 50.0 | 48.0 | 47.5 | 100% |
| descend | `vm` | 177.3 | 171.6 | 171.9 | 95% |
| scan | `vm` | 148.7 | 137.9 | 138.5 | 94% |
| choices | `vm` | 225.3 | 218.0 | 215.2 | 100% |
| lists | `vm` | 132.5 | 130.5 | 129.9 | 100% |

**Risks.** As §6.43: the thread only advises, and a range unmapped or
mapped again before it is reached costs a call that fails or pages
faulted in for nothing. The word that says how far was asked is in the
mapping's head, written and read only by the thread that holds the
block (the `prom-pages` thread reads no head). A large list that grows
by single `add`s now grows in place about four times as often for a
60 MB list; each grow is a call and no copy. Elsewhere than macOS, under
Miri and with the arena off, nothing changed: large blocks are the
allocator's and lists grow as before.

**Version.** No cache format changed: the machine code is the same
(`typed-native flow 19`, `prom-cache 19`).

**Tested.** `a_large_list_grows_by_a_step` (was
`a_large_list_grows_by_a_quarter`): a 4 MB list grows by 512 KB, not a
quarter, then to what it needs and to what it wants, its items kept.
The checks that ran:

- the whole suite, through `scripts/temp-check.sh --workspace`;
- `--selfhost=compare`, for `check` and `test --offline`, on `vm` and
  `native`, cold, warm and `--no-cache`, on `selfhost/`, every example
  and every offline fixture: no difference;
- every offline fixture alike on all five engines;
- `scripts/native-smoke.sh`;
- `scripts/bench.py --runs 1` on all programs and all five engines, every
  checksum Rust's;
- fmt; clippy by default, without default features, and for the
  playground in WebAssembly;
- Miri, Stacked and Tree Borrows, on `tvm::tests::miri` and on the typed
  tests of blocks (`blocks_`, `a_list_let_go_is_taken`,
  `a_large_list_grows_by_a_step`); the code changed in `mod large` is not
  compiled under Miri (§6.36), only the step in `grow_list_raw` is.

### 6.45. Loops whose lists have room, and flows that check their depth once, as built (T45, PROM-106)

T45 takes `records` on `native`, 1.8x Rust after T44 (23.4 ms against
13.3), the worst ratio after `descend`. The target: at most 1.5x Rust,
with no other program or engine slower and no more memory. Apple M1 Max,
macOS, a machine shared with other work (load 4 to 6); cycles and
instructions as `/usr/bin/time -l` reports them (medians of five to
nine runs), wall time in rounds alternated between builds, Rust's own
time watched (13.3-13.7 ms in every round of `records`; none thrown
away).

**Profiled first** (`samply` at 20,000 samples a second, `PROM_PERF_MAP=1`,
the flows' machine code written out with `PROM_NATIVE_DUMP` and
disassembled):

- Of `records`' 69.8 million cycles (495 million instructions), the
  start is 10.9 million (31.7 million instructions, `n` = 1) against
  Rust's 5.4 million: about 1.4 ms of the 10 ms between them. The loop
  is the rest: 58.9 million cycles against Rust's 32.2 million (1.8x).
- 97.6% of the samples are in `main` (`step` put in place in it);
  allocating and freeing is under 1%. The loop runs about 8
  instructions a cycle, as in §6.33: bound by how many instructions it
  fetches, so fewer instructions are fewer cycles.
- A round of the inner loop (one body moved and added to `next`) was
  46 instructions against Rust's 22. Besides the work itself, it
  compared the depth with the limit (the `deep` of `step` put in place,
  §6.24: 2 instructions), and its `add` tested that the list is held
  once (3) and has room (5), with a call to the kernel when not.

Upper bounds first, from a build that left each check out (wrong in
general, for the measuring only, not kept):

| left out | cycles | instructions |
|---|---|---|
| nothing (main 0caa79b) | 69.8 M | 495 M |
| the `deep` check | 67.3 M | 475 M |
| the test that the list is held once | 66.0 M | 465 M |
| that test and the test for room | 59.8 M | 415 M |
| all three | 57.4 M | 395 M |
| the kernel's call (its arguments and its block) | 67.2 M | 475 M |

All three out: 18.7 ms against main's 22.6 and Rust's 12.9 (1.45x), so
the target is within reach only by all three.

**Built** (`src/runtime/tvm/tnative/codegen.rs`, `src/runtime/tvm/tnative.rs`,
`src/runtime/tvm/tnative/align.rs`):

- **A flow checks its depth once** (`Gen::deep_on_typed`). A flow with
  `deep` instructions (flows put in place in it, §6.24) compares, at its
  start, its depth with the deepest any of them can fail at: `MAX_DEPTH
  - 1 - more`, `more` the most of their `more`s. Where it runs that deep
  or deeper, it runs on the typed engine instead, from its start, given
  what it was given, through its `Env`'s new `interp` word: the
  `INTERP` function for its words of arguments, as a flow not yet
  compiled is run. That engine checks each `deep` where it is, so the
  flow fails where and as it would have, with what it did before the
  failure, and fails at its start where it is too deep itself. Elsewhere
  its code checks no `deep`: the depth is the same all through a run of
  the flow, so none of them can fail. The flow's own check of its depth
  is then the same comparison (the limit is below `MAX_DEPTH`).
- **Loops whose lists have room run a copy whose `add`s check nothing**
  (`roomy_loops`, `Gen::roomy_test`, `Gen::push_known`). A loop qualifies
  when:
  - the block before it makes room in lists (`Reserve`, §6.26) and jumps
    to its head;
  - its head only compares a counter with a bound (`<` or `<=`, both
    integers) and branches into the loop or out of it;
  - it is entered only from that block, and its rounds are the only
    cycles in it;
  - the bound is never written in it, and the counter only by one step
    of 1 that every round passes through;
  - each list is used in it only by `add`s of other values to it.

  Before the loop, its rounds are counted (`bound - counter`, plus one
  for `<=`, each with an overflow check) and each list tested: held once,
  and `rounds * adds` (the `add`s of a round to it, overflow checked) at
  most its room less its length. When all hold, the copy runs: each
  `add` writes the item and the length, the length kept in a variable
  all through the copy; otherwise the loop as it was. A failure, a
  `stop` or a way out of the copy is left through a cold block of its
  own that jumps where the loop's would, so no value is moved on the
  copy's own edges. The values the copy reads and never writes are given
  to its entry anew, so that they are held where it wants them
  (otherwise Cranelift moved them round after round, or spilled one).
  The loop it copies is made cold, after the code that runs.
- **The copy's head is the one aligned** (`align::hottest_first`). The
  loop aligned to a cache line (§6.27) was the deepest of the fewest
  blocks; the copy has more blocks than the loop it copies, which is
  cold. In a flow with a copy, the deepest loop that comes first is
  aligned. Aligned on the cold loop, `records` took 56.0 to 62.5 million
  cycles depending on where its code was put; on the copy, 55.9 to 57.0
  at every padding tried.

**Measured**, `records`, `native`, the start and the loop counted apart
(cycles and instructions, millions; a round of the inner loop in
instructions):

| | cycles | the start | the loop | instructions | a round |
|---|---|---|---|---|---|
| Rust | 37.6 | 5.4 | 32.2 | 230.9 | 21.6 |
| main 0caa79b | 69.8 | 10.9 | 58.9 | 495.0 | 46.3 |
| now | 56.0 | 10.9 | 45.1 | 385.3 | 35.4 |

The loop is now 1.40x Rust's, the whole run 1.41x (wall time, below):
the start's 1.4 ms is a third of what is left. The round's other 14
instructions are mostly the overflow checks of the fields' arithmetic
(an `adds` and its test, 3 instructions where Rust's wrapping add has
none) and `rem`.

Wall time, alternated with main, nine runs each, ms (best; median):

| program | engine | Rust | main 0caa79b | now | change |
|---|---|---|---|---|---|
| records | `native` | 13.3; 13.6 | 23.2; 23.5 | 19.0; 19.2 | -18% |
| records | `vm` | | 155.5; 155.6 | 155.3; 155.8 | 0% |
| startup | `native` | 3.0; 3.1 | 4.31; 4.54 | 4.35; 4.51 | 0% (60 runs) |
| loops | `native` | 89.2; 89.6 | 114.9; 115.2 | 114.8; 115.4 | 0% |
| collatz | `native` | 134.0; 134.8 | 202.9; 203.7 | 203.0; 203.6 | 0% |
| fib | `native` | 20.3; 20.4 | 30.7; 30.8 | 30.5; 30.9 | 0% |
| lists | `native` | 50.8; 51.2 | 46.6; 47.2 | 47.0; 47.5 | +0.7% (cycles 151.4 → 151.8 M) |
| tables | `native` | 251.8; 254.3 | 239.3; 241.1 | 240.5; 241.1 | 0% |
| text | `native` | 104.2; 105.1 | 170.7; 171.6 | 167.8; 168.9 | -1.6% |
| choices | `native` | 41.3; 41.5 | 48.5; 48.9 | 47.3; 47.6 | -2.7% |
| scan | `native` | 66.8; 67.0 | 29.3; 29.6 | 29.2; 29.7 | 0% |
| descend | `native` | 11.9; 12.1 | 25.9; 26.3 | 26.1; 26.3 | 0% |
| names | `native` | 166.6; 167.4 | 223.8; 225.2 | 224.8; 225.5 | 0% |

On `vm` every program is within 1% of main (three runs each, the same
cycles within 0.3% but `text`, -0.8%). `scripts/bench.py --only records
--engines native,vm --runs 9`, four rounds alternated (load 4.3-4.6,
Rust 13.1-13.2 ms in each): `native` 23.3-23.8 → 18.9-19.0 ms (1.8x →
1.4x Rust), `vm` 155.6-155.8 → 155.6-156.0.

Largest memory, MB, the most of nine runs: every program within 0.1 MB
of main on both engines (`records` 5.8 → 5.9 on `native`, a page or
two of a larger binary; `startup` the same at 5.9-6.0 MB in six runs
each).

**Dropped.**

| attempt | measured | why dropped |
|---|---|---|
| the depth's path through the kernel (`k_interp`, the arguments in a stack slot) | `fib` 30.4 → 36.0 ms (+18%), 509.7 → 539.3 M instructions | every flow with a `deep` stored its arguments at its start; the call through the `Env` stores none |
| the copy's ways out on its own edges | 62.1 M cycles against 60.0 M | the head's branch took moves a round |
| the values the copy never writes defined again at each of its blocks | 58.9 M cycles against 57.5 M | the list's address spilled |
| the head's branch turned (the body after it, the way out taken) | 58.5 M cycles, +10 M instructions, against 57.3 M | more instructions |
| the code after the loop made cold too | no change | no gain |
| the cold loop aligned (the fewest blocks), as before | 62.4 M cycles against 56.0 M | depends on where the code is put |

Not tried again: a register for the length through a run of `add`s
alone (§6.43, no gain there; here the length is in a variable only in
the copy, where nothing else reads it: 395.4 → 385.3 M instructions,
57.3 → 56.0 M cycles with the copy aligned).

**Risks.** The copy writes items with no check: its soundness is the
test before it, so `roomy_loops` asks for the counter's single step of
1 on every path through a round, for the bound to be unwritten and for
the lists to be touched by nothing but their `add`s (no `count`, no
item read, no call given them); any other loop runs as it was. A list
held once before the loop stays held once in it, since nothing in it
gives the list away. A flow run deep on the typed engine runs there
whole, slower, only within `more + 1` levels of the limit. The `Env`
has one more word.

**Version.** The machine code changed: `typed-native flow 20`,
`prom-cache 20`.

**Tested.** `tests/fixtures/offline/reserved.prom` (loops whose `add`s
check nothing: with no rounds, two lists and two `add`s a round, a list
held twice, a counter at the end of the integers, an `add` only on some
rounds, and one failing partway) and `tests/fixtures/offline/in_place.prom`
(two flows put in place one in the other, at every level: two below the
limit, at it and one past it). The checks that ran:

- the whole suite, through `scripts/temp-check.sh --workspace`;
- `--selfhost=compare`, for `check` and `test --offline`, on `vm` and
  `native`, cold, warm and `--no-cache`, on `selfhost/`, every example
  and every offline fixture: no difference;
- every offline fixture alike on all five engines;
- `scripts/native-smoke.sh`;
- `scripts/bench.py --runs 1` on all programs and all five engines, every
  checksum Rust's;
- fmt; clippy by default, without default features, and for the
  playground in WebAssembly;
- Miri, Stacked and Tree Borrows, on `tvm::tests::miri`: no unsafe Rust
  changed (the new `Env` word is written once, as the others are); the
  new paths are machine code, which Miri does not run.

### 6.46. The typed VM: records made where they are kept, and more operations joined, as built (T46, PROM-107)

T46 takes `vm` where it is furthest from Rust: after 0.15.0, `descend`
(174.6 ms, 14.6x Rust) and `records` (156.2 ms, 11.9x), then `fib`
(8.2x) and `collatz` (7.9x). `vm` is also what the browser playground
runs (WebAssembly, `opt-level = "z"`, kept). The target: `descend` and
`records` at most 10x Rust, no other program or engine slower, the same
memory. Apple M1 Max, macOS, a machine shared with other work (load 5 to
14, once 40); profiles taken with `samply` at 10-20 kHz, each sample
given to its instruction in `t_exec` and, through the jump table of the
loop's `match`, to the operation whose arm it falls in; operations
counted by a counter built in for the measuring only (not kept); cycles
and instructions as `/usr/bin/time -l` reports them.

**Profiled first** (main 2c9c8e6):

- `records`: a body moved is 6 operations (`BrItemAt`, two `IAdd`, two
  `BrIRangeK`, `WithPush`), 219 instructions, 49 cycles (4.5 a cycle).
  Of the samples, 29% sit on the dispatch (the load of the jump table,
  waiting on the operation's tag), 23% in `WithPush` (its loop over the
  fields, each copy branching on its size, on whether it holds pointers,
  on an optional bit), 17% in the two `BrIRangeK`, 12% in `BrItemAt`, 8%
  in the `IAdd`s.
- `descend` (25,000 groups): 6.30 million operations, 252 a group (Rust
  takes about 150 cycles a group, `vm` 2,240). 28% of the samples are on
  the dispatch; the records made (`t_record_in`, its loops over zeroes,
  copies and bytes, each copy branching on its size) about 20%; calls
  and returns most of the rest. By kind: `Word` 12.7% of the operations,
  `Record` 10.7%, `Copy8` 10.3%, `Push` 7.9% (all in `make_cursor`),
  `Words` 7.1%, `BrICmp` 6.0% (compared as numbers: two conversions to
  `f64`). Many of them only move values the next one reads: constants
  written to a register a record then copies (`ok: yes`, `kind: "int"`),
  the fields of a record worked out into registers and then copied into
  it (`{ at: s.at + 1, errors: s.errors }`), a record copied into the
  one it is given to (`node`), `going` written just before `finish`, a
  `repeat while`'s counter set to 0 then counted by a `Tick` just after.

**Built** (`src/runtime/tvm/ops.rs`, `src/runtime/tvm.rs`). Operations
are still made when a flow first runs, never kept: no cache or
kept-program format changes; `native` runs none of them.

- **Records made where they are kept.** When a record kept in place is
  made, a field whose register the block worked out just before, read
  only by the record, is written by that operation straight into the
  record (an integer worked out, a copy, an item read, a field of a
  boxed record; a pointer copied and counted just after, or moved out of
  a record, counted there). Only when nothing between it and the record
  may fail (an unwind would find the record's place written early), nor
  writes or reads that place. A record all of whose fields are made so
  is no operation at all.
- **A record made in the room of the record it is given to**: a record
  kept in place read only by the record made just after it (`node` of
  `parsed`) is made in that one's room, when neither reads its values
  from there; when it is made just before, its plan is taken into the
  other's: one operation, one record.
- **Constants in plans.** A field given a constant read nowhere else is
  a word (or byte) of the record's plan, not a `Word` or `Words` written
  to a register and copied. A word only constant bytes are written to
  (a yes/no, the bits of fields left out) is written whole as a word,
  not zeroed first. A record kept in place whose fields are one run of
  the frame is a copy.
- **`With` plans of words**: a `with` whose fields are all words holding
  no pointer and not optional writes them as words, without the loop's
  tests (`records`' `WithPush`).
- **Values written just before a `Ret` that it does not give** are left
  out (nothing reads the frame after a `Ret`; not before a `Yield`,
  whose frame may be the flow's in `together`).
- **More joined operations**: `PushK` (a constant added to a list),
  `PushKs` (constants added to lists in a row, from a table: `make_cursor`'s
  21 `add`s a round are 2 operations), `IAdd2` (two sums of words next
  to each other: `b.x + b.vx`, `b.y + b.vy`), `IArithRemK` (`rem` of a
  sum or product by a constant, the sum not written), `CopyBrICmp` (a
  copy then a comparison of it, as numbers), `IAddKCopy` (`{ at: s.at +
  1, errors: s.errors }`'s two values, the second counted or not),
  `CopyDupBlock`, `Word2`, `DropText2`, `Record2`, `DropBlockBr` (a
  value given to a call let go of, then what it gave tested). A `Deep`
  goes before the copies of integers and constants just before it, so
  that they meet the operation after it in the lane without `Deep`s.
- **A `repeat while` entered**: a jump to the loop's first block, whose
  `Tick` counts the counter the block just set to a constant, sets it to
  one round more and takes in the few operations after the `Tick`
  (`JmpTick` where it cannot: the tick made in the jump).
- **Integers compared as numbers, as integers first**: two integers of
  53 bits or fewer (each then a number exactly) are compared as
  integers, without converting them (as `native` does since §6.43).
- **The next operation's address, not its place**: the loop keeps a
  pointer to the next operation (one add a step, no multiply), and a
  `Call` keeps it for its `Ret`; a failure's place is worked out from it.

`descend` now runs 3.40 million operations (from 6.30), `records` a body in 5
(`BrItemAt`, `IAdd2`, two `BrIRangeK`, `WithPush`).

Each step measured on `descend` and `records` (`vm`, five runs each,
alternated, best; the machine's load moved the absolute times):

| step | `descend` | `records` |
|---|---|---|
| main 2c9c8e6 | 177 ms | 162 ms |
| constants in plans, writes before `Ret` left out, `PushK`, `IAdd2`, `CopyDupBlock` | 161 | 143 |
| a record of one run of the frame a copy, `DropText2` | 154 | 146 |
| `CopyBrICmp`, `IArithRemK`, `Word2`, `JmpTick` | 149 | 144 |
| `With` plans of words | 148 | 125 |
| `Deep` before the copies before it | 143 | 126 |
| records made where they are kept, records in the room of the next | 132 | 126 |
| the next operation's address | 131 | 126 |
| `PushKs`, plans taken into the next, the `repeat while` entered | 130 | 128 |
| integers compared as integers first | 127 | 127 |
| constant bytes as words | 123 | 127 |
| `Record2`, `DropBlockBr` | 116 | 127 |

**Dropped.**

| attempt | measured | why dropped |
|---|---|---|
| a `Ret` that makes the `Br` after its `Call` (by a test of the next operation, or by a flag the `Call` keeps) | `descend` -2%, `fib` +2.3% to +3% | `fib`'s `Ret`, never followed by a `Br`, slower |
| the next operation's address, alone first | `records` -5%, `collatz` -6.5%, `fib` -4%, but `descend` +4.7%, `loops` +7% | the loop's layout; kept later, with the rest, where it measured `descend` and `records` the same, `collatz` -6%, `loops` -3% |
| the dispatch copied into each arm (LLVM's `-tail-dup-pred-size`, `-tail-dup-succ-size`) | no change | LLVM kept one dispatch |
| a register given only a copy of an input read where the input is | not built | `descend`'s copies of that kind were already joined into the comparisons that read them |

**Results.** `scripts/bench.py --engines vm,native --runs 7 --no-selfhost`,
main 2c9c8e6 and this branch alternated twice (main, branch, main,
branch), best of each; Rust the best of the four:

| program | Rust | `vm` main | branch | change | `native` main | branch | change |
|---|---|---|---|---|---|---|---|
| startup | 2.9 | 4.6 (1.6x) | 4.3 (1.5x) | noise | 4.7 | 4.4 | noise |
| loops | 89.3 | 331.2 (3.7x) | 290.8 (3.3x) | -12.2% | 116.5 | 117.2 | +0.5% |
| collatz | 133.7 | 1059.5 (7.9x) | 993.6 (7.4x) | -6.2% | 205.9 | 207.1 | +0.6% |
| fib | 20.5 | 172.9 (8.4x) | 169.7 (8.3x) | -1.9% | 31.2 | 31.0 | -0.8% |
| lists | 52.7 | 130.3 (2.5x) | 128.5 (2.4x) | -1.4% | 48.2 | 47.5 | -1.3% |
| records | 13.3 | 156.3 (11.8x) | 123.3 (9.3x) | -21.1% | 19.2 | 19.4 | +0.9% |
| tables | 254.4 | 327.1 (1.3x) | 327.9 (1.3x) | +0.2% | 241.8 | 241.6 | -0.1% |
| text | 106.1 | 397.8 (3.8x) | 403.4 (3.8x) | +1.4% | 171.1 | 174.5 | +2.0% |
| choices | 43.9 | 217.8 (5.0x) | 218.3 (5.0x) | +0.2% | 48.5 | 49.6 | +2.3% |
| scan | 70.2 | 139.3 (2.0x) | 139.7 (2.0x) | +0.3% | 30.8 | 31.7 | +3.0% |
| descend | 12.1 | 171.4 (14.2x) | 115.0 (9.5x) | -32.9% | 27.0 | 27.5 | +1.9% |
| names | 166.1 | 316.4 (1.9x) | 318.7 (1.9x) | +0.7% | 225.8 | 226.4 | +0.3% |

`native` runs none of the new code; in nine more alternated runs of each
(cycles, medians) `scan` +2.0%, `choices` +0.5%, `text` +1.3%, `descend`
+0.9%, `records` -0.5%: the binary's layout, within the noise. In cycles
on `vm` (seven alternated runs, medians): `descend` 567.0 → 381.7
million (-33%, instructions 2,097 → 1,544 million), `records` 490.1 →
386.8 (-21%; 2,187 → 1,766), `loops` -12%, `collatz` -6%, `fib` -1.5%.
Largest memory, `vm`, every program within 0.1 MB of main (`descend`
87.3 MB on both, `scan` 199.6).

**Risks.** A field is written into its record early only when its
register is read by the record alone (unwinds count as reads), the
operations up to the record are of those known not to fail (copies,
constants, counts taken or let go of, records made) and neither write
nor read the field's bytes nor the register's; the record itself is
then never made in a list's room (`RecordPush`), where those fields are
not. A record is made in the next one's room only when its register is
read by that record alone, neither record's values are read from that
room, and (taken into the plan) none of its values from the other's
whole room, which is zeroed first. A word written whole from constant
bytes is never a choice's option word. Values are left out before a
`Ret` only for copies and constants, never before a `Yield`. `PushK`s
are joined from constants read nowhere else. A `Deep` goes before
copies only of registers holding no pointer, so a failure there drops
what it dropped before. `CopyBrICmp` is made only for comparisons as
numbers, so the loops' own steps (§6.37) are found as before. The
`repeat while` is entered past its `Tick` only when the counter's
constant plus one is within `max_repeat`.

**Tested.** `tests/fixtures/offline/made.prom` (new) runs alike on every
engine: fields made into records, past the integers after a list is
counted (failing on purpose), a record made again from its own fields
in a loop, records of constants with fields left out, constants added to
lists in a row (to a list held twice), values written before `finish`
and before a branch of `together` ends, `repeat while` of one round and
of many, two sums of words next to each other (the second past the
integers, failing on purpose), integers compared as numbers at and past
2^53 and at the largest, and a small recursive descent (a missing `)`
and a missing value). `tvm::tests` gets `t46` (the same operations, the
second sum past the integers, integers past 2^53), against the dynamic
VM and under Miri. The checks that ran:

- the whole suite, through `scripts/temp-check.sh --workspace`;
- every offline fixture alike on all five engines (`tests/engines.rs`);
- `scripts/bench.py` on all programs on `vm` and `native`, every
  checksum Rust's;
- fmt; clippy by default, without default features, and for the
  playground in WebAssembly;
- Miri on the typed VM (`tvm::tests::miri`).

### 6.47. The lexer's tokens made and let go of in batches, and names read where they start, as built (T47, PROM-109)

T47 was a step towards the prom front end by default: the prom lexer
on `native`, as `prom::selfhost::Session` runs it (`lexer.lexed_of`,
its tokens and problems given back as `Value`s), took 6.8 ms on
`selfhost/` in the 0.15.0 numbers against the Rust lexer's 2.4 (2.9x);
the target was at most 2x, nothing else slower. Apple M1 Max, a machine
shared with other work (load 8 to 45); profiles taken with `samply` at
4 kHz on `loop_check` with `PROM_BENCH_LEX=1` (400 runs), the flows'
machine code named by `PROM_PERF_MAP=1` and disassembled from
`PROM_NATIVE_DUMP`, the samples of each function given to its
instructions.

**Profiled first** (main 1bd01b3; shares of the run's work, the caller
waiting on the run's thread left out):

- **Making the tokens `Value`s: 27%.** Each token record goes through
  `to_dyn_in`, `to_dyn_new`, `record_to_dyn` and `fields_to_dyn`, and
  takes its block with a lookup of the thread's kept blocks; on macOS
  that lookup is a call (`tlv_get_addr`), about 4% of the run for the
  blocks taken and given.
- **Letting them go: 12%**, at the start of the next run, when
  `Crossings::prune` drops the list the caller let go of: each record
  freed (`Record::free`), its block given back with another lookup.
- **`malloc` and `free`: about 8%.** A file's tokens take up to about
  3.7 MB of record blocks (216 bytes a token); a thread keeps 2 MiB of
  them, so most of the blocks the next file's tokens need come from the
  allocator, and most of those let go of go back to it.
- **The lexer's own code: about 52%**: `read_line` 17%, `name_at` 16%
  (a name is 46% of the characters of `selfhost/`; about 19 cycles a
  character, the loop's invariants spilled), `lexed_of` 9% (the `split`
  of the file into lines 2.6%), `shape_of` 3%, `read_text` 2.7%,
  `open_blocks` 2.3%. A thread started and ended for each run: about 2%.

**Built**, each step measured in alternated runs of the loop against
the step before (best of 60 runs, medians of 6 to 10 rounds):

| Step | before | after |
|---|---|---|
| a list of records whose fields are all integers, yes/no or texts made `Value`s in one loop, the thread's blocks found once for the list; a list let go of by `prune` drops its records the same way | 6.85 ms | 6.17 |
| with that, a thread keeps up to 8 MiB of record blocks (2 before), threads that ended leave at most 8 MiB in all | 6.84 | 5.65 |
| `c is a letter` tested before `c is "_"` (`selfhost/lexer.prom`) | 5.78 | 5.68 |
| a name read in `read_line`'s loop, not by a flow it calls (`name_at` removed) | 5.87 | 5.69 |

- **Records made in batches** (`Layouts::flat_records_to_dyn`,
  `src/typed/mem.rs`). `to_dyn_new` of a list whose items are records
  kept in place, every field of which is `Direct` (an integer, yes/no or
  text, optional or not), makes them in one loop: the fields in the
  order of their names looked up once for the list, each record written
  as `fields_to_dyn` writes it, one with extra fields made as before.
  Such a record is never a crossing and holds none, so the crossings
  are not looked at for it, as before.
- **The thread's blocks found once** (`value::Records`). `Records::with`
  finds this thread's kept blocks of records once for all the records
  made or let go of in it (`blocks::take_in`, `blocks::give_in`; `take`
  and `give` are those with the lookup). `value::drop_all`, called by
  `Crossings::prune` for the `Value` of an entry it lets go, drops a
  list held only there record by record this way; a record still held
  elsewhere is dropped as before.
- **More blocks kept**: 8 MiB a thread (`blocks::KEEP_BYTES`), enough
  for the tokens of the largest file of `selfhost/`, let go of by the
  next run before it makes its own. Threads that ended leave at most
  four sets as before, now at most 8 MiB of blocks in all
  (`STASH_BYTES`), so what is kept while nothing runs is the same order
  as before (8 MiB then). 16 MiB a thread measured the same as 8.
- **The lexer** (`selfhost/lexer.prom`): a name is read by a loop in
  `read_line` itself, which carries on from the character after the
  first, and `is_letter` is tested first; `name_at` is gone. The tokens
  and problems are the same (`--selfhost=compare`, `tests/selfhost.rs`).

**Not built.**

- The loop that reads a name still spends most of its time on `part`
  of a view: its invariants (the view's start, length, whether it is
  ASCII) are hoisted by Cranelift and spilled, and each character is
  made a text before it is tested. Reading a character straight into a
  register for the tests that follow is a change of the code generator
  across `part_text`, `char_test` and text `eq`, left for later.
- A flag on a record whose fields free nothing (numbers, texts kept in
  place, names kept), so that letting it go reads only its head: every
  change of a record would have to clear it; not done.

**Measured** against `origin/main` (1bd01b3; a6dfd4c changed no code),
alternated:

| phase (`selfhost/`, processor time) | Rust | `native` before | after | `vm` before | after |
|---|---|---|---|---|---|
| lexer (`loop_check`, `PROM_BENCH_LEX`; medians) | 2.4 | 6.81 ms (2.8x) | 5.42 (2.3x, -20%) | 19.17 | 16.39 (-15%) |
| lexer and parser (`PROM_BENCH_READ`) | | 14.74 | 13.30 (-10%) | 40.20 | 37.98 (-6%) |
| checker (`PROM_BENCH_CHECK`) | | 10.32 | 10.18 | 18.37 | 18.21 |
| `prom check --selfhost` in one process (`loop_check`) | | 15.56 | 15.20 | | |

The `phases` test, four alternated rounds on `native` (three on `vm`):
lexer 7.0-7.7 → 5.5-5.8 ms on `native` (one first run of 7.1), 19.0-19.9
→ 16.6-18.4 on `vm`; the other columns within their noise (the parser's
column is the difference of two runs measured apart, and moves by ±1 ms
from round to round on both builds). The programs of `scripts/bench.py`
on `native` and `vm`, three alternated rounds and four more of
`startup`, `lists`, `choices` and `scan`: every one within 1.2% of main
(median), the selfhost check -1.8% on `vm`, +1.2% on `native` (within
its spread); `startup` alone, 40 alternated runs each, the same. Largest
memory: 100 runs of the lexer 48.3/48.7 MB on main, 50.6/47.8 MB on the
branch; `prom check --selfhost --no-cache selfhost` 36.0 → 36.7 MB on
`native`, 33.6 → 34.0 on `vm`.

The target of 2x is not reached: 2.3x. What is left is the lexer's own
code (about 63% of the run now), the `Value`s of the tokens (about 20%)
and letting them go (8%), close to what writing and reading 216 bytes a
token costs.

**Risks.** `flat_records_to_dyn` writes what `fields_to_dyn` writes, in
the same order, a field left out skipped by its bit; a record with
extra fields goes the old way. `Records` holds a reference to the
thread's kept blocks only inside `with`; a record made or freed there
by code that runs `with` again would see the same lists through
`Cell`s, as before; `try_with` failing (the thread ending) makes and
frees with the allocator. `drop_all` frees a record only when it is
held once, as `Record`'s drop does. More blocks kept a thread is more
memory held while a thread lives: at most 8 MiB, as much as the tokens
it was made for.

**Version.** No format changed: the native code and the kept programs
are the same; the selfhost sources' hash keys the selfhost cache.

**Tested.** The whole suite through `scripts/temp-check.sh` (lists of
records in place of every kind, optional fields and extra fields, given
back and made typed again, in `values_round_trip_and_compare_as_today`;
crossings let go of in `tvm::tests`); `check --selfhost=compare
selfhost`, cold and with `--no-cache`, on `native` and `vm`;
`tests/selfhost.rs`, which compares both lexers on every `.prom` file of
the repository; `scripts/bench.py` checksums; fmt; clippy by default,
without default features, and for the playground in WebAssembly; Miri
on `tvm::tests::miri` (crossings let go of, values given back and
taken) and on `values_round_trip_and_compare_as_today`.

### 6.48. A character read and tested in one word, and a line's bytes found where the flow starts, as built (T48, PROM-110)

T48 goes on from T47: the prom lexer on `native`, as
`prom::selfhost::Session` runs it, took 5.4 ms on `selfhost/` against
the Rust lexer's 2.4 (2.3x); the target was at most 2x (about 4.8 ms),
nothing else slower. Apple M1 Max, shared with other work (load 7 to
14); profiles as in §6.47 (`samply` at 4 kHz on `loop_check` with
`PROM_BENCH_LEX=1`, 400 runs, the flows' machine code from
`PROM_NATIVE_DUMP`).

**Profiled first** (main 971ce29; shares of the run's work, the caller
waiting on the run's thread left out): `read_line` 37%, making the
tokens `Value`s 19%, letting them go 8%, `lexed_of` 4%, `shape_of`
4%, `split_byte_each` 3%, `read_text` 3%. Of `read_line`'s own samples
43% were in the loop that reads a name, a character at a time. Each
round of it:

- made the character a text (`characters next to next of line`): the line's
  data word, its start and its length and whether it is all ASCII
  (hoisted by Cranelift out of the loop, but spilled to the stack, as
  was `next`, stored and loaded again each round) read back, the byte
  loaded through the string's address read from its data;
- then tested it as a text: `is_letter` looked at its lengths and its
  data word, `d is "_"` at its data word and two words, its drop at its
  data word, each a branch, though the text was made just before (the
  path that calls the kernel for it, rare, joins there, so Cranelift
  cannot know).

**Built**, each step measured in alternated runs of the loop against
the step before (best of 60 runs, medians of 6 to 8 rounds):

| Step | before | after |
|---|---|---|
| a text register only ever one character or none held in one word, its tests reading that word alone | 5.45 ms | 5.10 |
| the bytes of a line read one character at a time found once, where the flow starts | 5.42 | 4.79 |
| the fields of the tokens' records read side by side when they are made `Value`s | 4.80 | 4.72 |

- **One character in one word** (`one_char_regs`,
  `src/runtime/tvm/tnative/codegen.rs`). A text register held in machine
  words (§6.18) that is not an input and is written only by `part(t, i,
  i)` (one register for both ends) is at most one character, which
  `Text::chars_range` always keeps in place in at most four bytes: its
  second word and its data word are zero wherever it is read (a register
  read before it is written is zeroed). Its first word alone is held
  (`Gen::chars`): the other two read as the constant 0, and what is
  written there is not kept. So `is_letter`, `is_numeric` and `is_mark`
  test its lengths only (one ASCII character: the test in place, else
  the kernel), `c is "_"` compares one word with the constant's first
  word (a constant with a second word is never equal), a `when` on it
  looks at its first word only, `length` reads its byte, and a drop or a
  copy of it is nothing. It is written to the frame as before (its two
  other words as zeros) wherever the kernel, the typed engine or an
  unwind reads it. In `read_line`, `c` and `d` are such registers.
- **The line's bytes found once** (`char_view_regs`, `Gen::char_view`).
  For an input text held in words that the flow never writes and reads
  a character of with `characters i to i of t`, two variables are set where the
  flow starts: when the text is a view of a shared string all ASCII,
  the address of its first byte and how many bytes it has; else 0 and
  0. `characters i to i of t` first tests `i - 1` against that length (unsigned,
  so `i` < 1 is not in it) and loads the byte from that address; any
  other case goes the way it went before (a text kept in place, a text
  not ASCII, a place outside it). The loop reads two values that do not
  change in it instead of five. `part` of the same register at both ends
  no longer tests whether they are equal (they are).
- **The fields side by side** (`Layouts::flat_records_to_dyn`,
  `src/typed/mem.rs`): each field's name, offset, optional bit and kind
  copied into one list once for the list of records, not reached through
  the body's fields for each record.

After these, a name's character takes about 30 instructions (from about
60), `next` stays in a machine register, and the loop's samples in
`read_line` went from 43% to about 37% of a shorter run.

**Not built.**

- `part` of a few characters (a name cut out of the line) read from
  the same two variables (and a third, the bytes of the string from the
  first): 1.4% slower, one more value held across the flow; taken out.
- The same for `vm`: its registers are words of the frame, read and
  written by each operation, and `characters col to col of line` and the tests
  of a character after it are already joined operations there
  (`Op::CharAt`, `Op::BrCharTest`); nothing in this to take over.
- Calls of the kernel on the loop's cold paths still make Cranelift
  keep some of the flow's values on the stack across the loop (the size
  of the line, the line's words); a calling convention that keeps every
  register (`preserve_all`) would need a stub of its own for each
  function of the kernel; not done.

**Measured** against `origin/main` (971ce29), alternated:

| phase (`selfhost/`, processor time) | Rust | `native` before | after | `vm` before | after |
|---|---|---|---|---|---|
| lexer (`loop_check`, `PROM_BENCH_LEX`; medians) | 2.4 | 5.43 ms (2.3x) | 4.79 (2.0x, -12%) | 16.42 | 16.34 |
| lexer and parser (`PROM_BENCH_READ`) | | 13.34 | 12.61 (-5%) | 37.84 | 38.00 |
| checker (`PROM_BENCH_CHECK`) | | 10.34 | 10.26 | 18.29 | 18.27 |
| `prom check --selfhost` in one process (`loop_check`) | | 15.18 | 14.48 (-5%) | | |

The `phases` test, four alternated rounds on `native` (three on `vm`):
lexer 5.4-7.1 → 5.1-5.8 ms on `native` (one first run of 5.8), 16.5-17.0
→ 16.3-16.5 on `vm`; the other columns within their noise. The programs
of `scripts/bench.py` on `native` and `vm`, three alternated rounds:
every one within 2% of main (median) but `text` -4.2% and `scan` -5.5%
on `native` (both read characters one at a time); `lists` (+3.1%) and
`records` (+1.5%) on `native` and the selfhost check (+6.2% `native`,
+2.9% `vm`, one slow round each) again in four more rounds: `lists`
-2.2%, `records` +2.6% (its machine code is the same byte for byte:
noise), the selfhost check -2.1% on `native`, +1.7% on `vm`; `startup`
-14% on `native` (5.7 → 4.9 ms, noise of a 5 ms process). Largest
memory: 100 runs of the lexer 46.8/46.1 MB on main, 46.5/46.6 MB on the
branch; `prom check --selfhost --no-cache selfhost` 34.2/33.7 →
34.0/34.2 MB on `native`, 32.1/31.4 → 32.0/32.3 on `vm`.

The target is reached, just: 2.0x. What is left is the lexer's own code
(about half of the run), the `Value`s of the tokens (about a fifth) and
letting them go.

**Risks.** A one-character register's other words are taken to be zero
by what reads it in machine code: right only while every write of it is
a `characters i to i of t`, checked over the whole flow (any other write, an
input, a `With` or `Lift` of it, and it is held as before), and while
`Text::chars_range` keeps a character in place (`Text::inline` for
every part of at most `INLINE` bytes). The line's variables are set
once: right only for a register the flow never writes, checked the same
way; its string does not change while a view of it is held.

**Version.** The machine code changed: `typed-native flow 21`,
`prom-cache 21`.

**Tested.** The whole suite through `scripts/temp-check.sh`, with
`words_read` in `tests/fixtures/offline/characters.prom` (names read a
character at a time from a text kept in place, a long view and one not
ASCII, with combining marks, `when` on the character, out of range),
run by every engine in `tests/engines.rs`; `check --selfhost=compare
selfhost`, cold and with `--no-cache`, on `native` and `vm`;
`tests/selfhost.rs`, which compares both lexers on every `.prom` file of
the repository; `scripts/bench.py` checksums; fmt; clippy by default,
without default features, and for the playground in WebAssembly; Miri
on `values_round_trip_and_compare_as_today`.

### 6.49. The selfhost program's code kept whole by the first command, and its flows read before the project, as built (T49, PROM-112)

T49 takes the start of `prom check --selfhost`, the part of a command
that does not depend on the project. On main (76402bf), as the ticket
measured it: `examples/shop` 9.5 ms against the Rust front end's 3.6,
`examples/` 10.3 against 4.5, `selfhost/` 18.6 against 13.5, so about
6 ms more for any project, however small. The targets: at most 3 ms over
Rust on a small project on `native`, a much faster first command with an
empty user cache, no output changed and `vm` not slower. Apple M1 Max,
shared with other work (load 5 to 45); wall time of whole processes,
the binaries of main and of the branch alternated, best and median of
15 to 41 runs.

**Profiled first.** A warm check of `examples/shop` on `native`, from
temporary timers on each thread (µs after `main`; taken with the flows
read ahead, the second step below: main does the same work, its flows
read and verified on the thread that makes the program, once the
selfhost programs' trees are made):

| what | thread | ends at |
|---|---|---|
| the kept program's entry read (434 KB) | `prom-kept` | 310 |
| its type table | `prom-kept` | 570 |
| the project's trees (the Rust loader, the whole project) | main | 260 |
| the layouts of the types | `prom-kept` | 1,310 |
| the selfhost programs' trees made from the ones built into `prom` | `prom-prepare` | 2,330 |
| the kept flows read (on threads) | `prom-kept-read` | 2,770 |
| the program's machine code read and loaded (its pack) | `prom-code-ahead` | 4,380 |
| the kept flows verified (on threads) | `prom-kept` | 4,600 |
| the flows checked against the project, the program made | `prom-prepare` | 5,250 |
| the code put in place | `prom-prepare` | 5,400 |
| the check's run | `prom-run` | 5,720 |
| the report written, `main` returns | main | 5,820 |

A process that does nothing (`prom --version`) takes 3.7 ms here, and
the Rust check 3.9: Rust does about 0.2 ms of work, the prom check about
5.8 ms, of which the run is 0.4. The rest is making the program ready.
In one process, best of 100 (`samply` on the same loop with one
thread): the entry and its types 0.17 ms, the layouts 0.22, reading the
327 flows 0.70 on threads (1.7 on one), verifying them 1.07 (4.4 on
one), the checks against the project 0.29. Of reading and verifying,
the count balance is 52% (`balance::Checker::region` 21% on its own,
mostly copying each block's state), `malloc` and `free` 23%,
`read_tir` 20%. A process does the same work in about twice the time
(threads started, memory faulted in, the other threads of the start).

**And what the profile did not show**: on main, a command that ends
before the program's machine code is compiled (any small project) never
gets the whole code in the user's cache. Its compiling thread starts
after the run and is cut short when the process ends; the next command
makes the fingerprints of every flow again, finds the few flows whose
code was written, and compiles again. From an empty user cache, 25
commands in a row on `examples/shop`: none had the whole code, each
took 12 to 31 ms (12 to 23 in a second series) and used about 70 ms of
processor time. On `selfhost/`, whose run is longer, the code was whole
from the sixth.

**Built**, each measured against the step before:

| Step | before | after |
|---|---|---|
| the code of the whole program kept by the first command (`examples/shop`, the 24 commands after the first, median; two series) | 14, 13 ms | 11, 10 |
| the flows read and verified before the project, the code put in place before the run, less copying (`examples/shop`, warm, both with the whole code, best of 25, then 31) | 9.95, 9.59 | 9.41, 9.14 |

The smaller steps of the second row (each 0.1 to 0.3 ms by the timers)
are below what alternated runs tell apart on this machine; they were
measured together.

- **The code kept whole by the first command** (`selfhost::wait_for_native_code`,
  called by `cli::main` once the command's output is written;
  `Shapes::finish_workers`, `Native::finish_worker`). When the selfhost
  programs ran and their code is still being compiled, the process
  waits for it, the pack of the whole program written (§6.36), before
  it ends. This costs the first command with an empty user cache about
  100 ms more before it ends (not before its report: that is written as
  before); every command after it reads the code whole. Nothing changes
  when the code was found.
- **The flows read and verified before the project**
  (`tvm::KeptAhead`, `tir::keep::read_flows`, `verify_flows`,
  `flows_of_project`). The thread that reads the kept program's types
  (§6.14) now goes on: once the type table is read, the flows are read
  on threads while the layouts are made, then verified with them, all
  while the selfhost programs' trees are made. Verifying needs only the
  types, their layouts and the signatures ownership gave the flows. What
  needs the project is checked when the program is made, as before: the
  flows are the project's, in order; each call runs one of them with a
  value for each input; each input's shape is there as written (the
  shapes are now made here, the project's own); the record types are
  closed as these flows close them. Whether a flow runs branches
  together is found while it is verified, and the modes of the flows
  are worked out once (`tvm::modes_of`), not again for the closed
  records and the program.
- **The code put in place before the run** (`compile_program`). When
  the pack read ahead is bound to the program (§6.36), its code is put
  in place on the calling thread instead of on a thread started for it:
  the run then starts on machine code from its first flow, not on the
  typed engine for the flows it reaches before that thread is done.
- **Less copying.** The layouts are made without copying each record's
  fields and each choice's options (`Builder`), the pointers of a record
  kept in place found once (the layouts, and the machine code made with
  them, are the same byte for byte); the count balance keeps each
  block's state in one vector, not three.

**Not reached.** The first target is not reached: `examples/shop` is
9.1 ms against Rust's 3.9 here, 5.3 ms more (5.7 before). Reading and
verifying the kept flows are about 6 ms of work for one thread, 1.8 ms
on threads in the best case and about 4 ms in a command; the selfhost
programs' trees 2.2 ms, loading the code 1.7 ms. Under 3 ms would need
one of:

- not verifying the kept flows (the program ready about 1.8 ms sooner):
  §6.10 keeps every kept flow verified, so not done;
- verifying (and reading) a flow when it first runs, not all 327 at
  the start: the count balance of a flow's calls checks the signatures
  of the flows it calls, and a flow refused late would have to stop a
  run that has started; not done here;
- the selfhost programs' trees not made when the program is read from
  the cache (they are used for the declarations the kept program is
  checked against): a large change of `Runtime`.

The second target is reached in part: the first command writes its
report as soon as before (about 37 ms on `examples/shop`; 290 ms in the
ticket's numbers was not seen here) and then waits about 100 ms for the
code; but it is then the only slow command, where on main every command
on a small project went on compiling. Its own time is the checker
making the program (about 28 ms) and Cranelift compiling 327 flows
(about 600 ms of processor time on threads).

**Not built.**

- `Native` keeping, for each flow, the number of the first instruction
  of each block instead of a copy of all its instructions, so that an
  instruction run through the kernel is found by a search: less to copy
  when the program starts, but `tables` 9% and `names` 12% slower on
  `native` (`scripts/bench.py`, two rounds), each of their kernel calls
  making that search; taken out.
- Starting to read the pack as soon as the layouts are made, not once
  the selfhost programs' trees are: the pack is loaded before the flows
  are verified in nearly every run (4.4 against 4.6 ms above).
- A cheaper count balance (states shared between blocks until they
  differ): 52% of verifying, but a change of the verifier's algorithm;
  not for this ticket.
- Considered, not tried: waiting for the code only when the output is
  not a terminal, or compiling it in a process of its own that outlives
  the command: either the next command is slow again, or a process is
  left running after the command (and writing to a cache a test may
  have removed).

**Measured** against main (76402bf), alternated (best, median; ms):

| `prom check --selfhost` | `native` before | after | `vm` before | after |
|---|---|---|---|---|
| `examples/shop`, warm | 9.59 / 10.09 | 9.14 / 10.00 | 10.34 / 11.51 | 10.55 / 11.55 |
| `examples/`, warm | 10.27 / 11.03 | 10.10 / 10.68 | 11.26 / 11.77 | 11.30 / 12.01 |
| `selfhost/`, warm | 18.14 / 18.98 | 17.86 / 18.58 | 26.10 / 27.53 | 26.03 / 27.66 |
| `selfhost/`, `--no-cache` | 25.02 / 26.31 | 24.41 / 25.53 | 58.92 / 60.51 | 58.53 / 60.59 |
| `examples/shop`, empty user cache: the report | 37.1 / 38.8 | 36.1 / 37.2 | 35.5 / 43.1 | 35.6 / 43.4 |
| the same, the process ended | 37.8 / 40.4 | 137.3 / 141.6 | 36.5 / 44.1 | 36.6 / 44.6 |
| the same, the next command | 12.0 / 12.5 | 11.2 / 11.7 | 10.7 / 14.1 | 11.0 / 11.7 |
| `selfhost/`, empty user cache, the process ended | 63.4 / 64.4 | 147.4 / 148.2 | | |
| the same, the next command | 33.1 / 36.6 | 19.3 / 19.9 | | |

"Warm" is with the whole code in the user cache for both (main's filled
by checks of `selfhost/` until it was); best of 31 (15 with
`--no-cache`), 7 and 5 runs with an empty user cache. An earlier series
of 41 on `vm` gave `examples/shop` 11.66 / 12.43 → 11.49 / 12.42 and
`examples/` 12.66 / 13.55 → 12.15 / 13.37: `vm` is within noise. The
Rust front end: `examples/shop` 3.87 ms, `examples/` 4.76, `selfhost/`
13.54.

The 12 programs of `scripts/bench.py` on `native` and `vm`, two
alternated rounds: every one within 2% of main (best of both rounds)
but `tables` and `names` on `native` with the instruction table taken
out above; without it, two more rounds: both within 0.3%. `fib` (+1.5%)
and `scan` (+1.7%) on `native`, three more rounds of 15 runs: -0.1% and
-0.8%; `startup` within noise (41 runs alternated, with and without
`PROM_NATIVE_BACKGROUND=0`). The machine code of `fib`, `tables` and
`records` is the same byte for byte (`PROM_NATIVE_DUMP`).

**Risks.** A command that ran the selfhost programs with the code not
yet whole now ends only when it is compiled: a fresh user cache (a new
build of prom, CI) costs one command about 100 ms more, and one
interrupted then leaves the flows compiled so far, as before. The kept
flows are verified before the types are checked against the project's
declarations: only types read from a whole entry reach the verifier,
and nothing runs before every check has passed.

**Version.** No format changed: kept programs and packs are written and
read as before. The cache stays `prom-cache 21`, `typed-native flow 21`.

**Tested.** `tvm::keep_tests`: a program read ahead is the program
made, flow for flow; read ahead for another key, or for another project
(one flow more), it is not used; an entry missing, empty, cut, changed,
not an entry, of the version before, of another key or lengthened, read
ahead, is a miss and is written again; TIR that is not sound, in a whole
entry, is refused by the verifier run ahead. `tests/cache.rs`: the
first `prom check --selfhost` with an empty user cache writes the pack
of the whole program, and the next command reads it whole and gives the
same report. The whole suite through `scripts/temp-check.sh`;
`check --selfhost=compare` on `selfhost/`, `examples/` and each example,
with and without `--no-cache`, with the user cache filled and empty, on
`native` and `vm` (88 runs, all the same); fmt; clippy by default,
without default features, and for the playground in WebAssembly; Miri
on `tvm::tests::miri`, Stacked and Tree Borrows, and on `typed::tests`
(values laid out with the layouts made without copies).

### 6.50. The selfhost programs compiled when prom is built, and linked into it, as built (T50, PROM-116)

After T49 the start of `prom check --selfhost` was still about 5 ms more
than the Rust front end's on any project: each command read the selfhost
programs' typed program from the user's cache, verified its 327 flows,
loaded their machine code, and made the trees of 7,000 lines of
`selfhost/`. The Rust front end does none of that: it is compiled and
linked into `prom`. T50 does the same for the selfhost programs: they
are compiled when prom is built, and their typed program and machine
code are part of the binary. The targets: `examples/shop` warm and cold
on `native` within 0.5 ms of the Rust front end; the first command with
an empty user cache as fast as the ones after it; no output changed;
`vm` not slower; every CI target built.

**How prom is built.** `build.rs` depends on `prom-stage0` (`stage0/`),
a package whose library is the very sources of `src/` (`path =
"../src/lib.rs"`), built for the machine that builds prom; its own
`build.rs` gives them empty selfhost files, so nothing of it is linked
twice. The root `build.rs` calls `selfhost::linking::build` with the
target cargo builds for (its triple, its target features, its pointer
width and byte order, whether it has `native` and debug assertions):

1. the selfhost programs are read with the Rust lexer and parser and
   checked by the Rust checker, as when they ran in a process; their
   trees go into `selfhost.ast` as before (`ParseCache::prebuilt`);
2. their typed program is made as in a process (`typed_program`: the
   checker's types, lowering, ownership, the verifier of §2.5) and
   written (`tvm::linked::write`): the type table and the record types
   it closes, then for each flow its mode, the flows it calls, the size
   of its frame and its TIR in the form of the kept program (§6.10), and
   which record types get a shape for their inputs;
3. for `native`, each flow that runs typed is compiled by Cranelift for
   the target (`tnative::linked::compile`, the flows on threads), at the
   level a process compiles it at (`none`, or `speed` for the flows with
   loops, §6.2.1), with the target's baseline features (those cargo builds
   prom for: SSE2 on x86-64, NEON on arm64, not the machine's); the code
   of all flows is laid out one after the other (`selfhost.code`, 1.3 MB),
   and for each flow where its code starts, how it is called and the
   constants it needs (only those kept in pools: long texts and `dyn`
   values; the rest are in the code);
4. `selfhost.image` holds, in this order, the trees of the files with
   their declarations only (no flow's body: the program replaces them),
   the program, the section of the code, and whether every flow runs
   typed (556 KB on arm64).

The code goes into prom's text by a `global_asm!` that `build.rs` writes
(`selfhost_code.rs`): `.incbin` of `selfhost.code` at a symbol of its own
(`prom_selfhost_code`, hidden), aligned as the flows ask, in `__TEXT` on
Apple targets, `.text` on Windows, `.text.prom_selfhost` elsewhere. It
needs no relocation: the code Cranelift makes for prom's flows calls the
kernel, its constants and the flows it calls through the context and
each flow's `Env`, never by an address in the code, which is why
the code cache can already copy it to any address (§6.36). So
the linker only places the bytes; the code is read-only and executable
as the rest of prom's text, and no page is mapped or made executable at
run time.

**At run time** (`selfhost::load_selfhost`), on the typed engines:

- a thread (`prom-linked`) reads the type table, makes the layouts and
  reads each flow's mode, callees and frame; a flow's TIR and its
  registers' slots are read the first time they are needed (`LazyTir`,
  `LazySlots`): the typed VM needs the TIR of the flows it runs, the
  native engine only that of the instructions it runs through the kernel
  (about 30 flows on `examples/shop`);
- for `native`, another thread (`prom-linked-code`) makes each flow's
  `Env` point at its code in the binary and its constants' pools;
- meanwhile the project the program runs in is made from the trees of
  the declarations (`project::from_memory_trees`): its modules, records,
  choices and the flows' signatures, which the program's types name and
  the run's values are given by; the bodies are never decoded;
- once the program is there, the shapes of the record types the flows'
  inputs need are made from those declarations (`Read::program`).

Nothing is read from or written to the user's cache for the selfhost
programs, nothing is parsed, lowered, verified or compiled. The project
with every tree (`selfhost::whole`, from `selfhost.ast`) is made only
when something needs it: the dynamic engines (`vm-dyn`, `interp`), a
flow that leaves the typed engines (`Entered::Closed`), which runs on
the same declaration of that project (`dyn_run`), and tests.

**Why trusting the linked program is sound.** The verifier (§2.5) and
the checks of a kept program (§6.10) are there because the user's cache
is outside the binary: another process, another build or a disk can
change it, and a checksum only tells a cut or changed file from a whole
one. The linked program is not read from outside: it is bytes of the
binary, made by the same sources (`prom-stage0` is `src/` built for the
building machine), verified once when they were made (step 2 runs the
verifier, as for any program made in a process), and placed by the
linker in read-only data and text, as the code of the Rust front end
is. Anyone who can change them can change any instruction of prom. The
same holds for the machine code: it is what the JIT would make of the
same TIR for the same target, and it is trusted as the JIT's is. What
the build could get wrong is what makes the code differ between the
building machine and the target, and the build refuses those cases:

- layouts are made by the build script with the building machine's
  sizes: nothing is linked unless both the building machine and the
  target are 64-bit and little-endian (every target the typed engines
  run on); otherwise a `cargo:warning` says so and the selfhost
  programs are made when they first run, as before T50;
- code made with debug assertions checks more (`K::Track`):
  machine code is linked only when the build script and prom are both
  built with or both without them (a warning otherwise; the program is
  still linked, its code compiled when it first runs);
- no code is linked without the `native` feature, for a target that is
  not 64-bit, under Miri, or when a flow cannot be compiled (a warning
  names it); prom then compiles the code when the selfhost programs first
  run and keeps it in the user's cache, as before (§6.49);
- the WebAssembly playground links nothing (it has no selfhost programs).

The verifier stays for everything that comes from a cache: kept
programs of a user's projects (§6.10) and the packs of their machine
code (§6.36) are read and verified as before, and so are the selfhost
programs' when nothing is linked or `PROM_SELFHOST_LINKED=0`.

**`PROM_SELFHOST_LINKED=0`** ignores what is linked: the program is
made from the trees when the selfhost programs first run, the code
compiled then and kept in the user's cache (§6.49). Tests use it to keep
the cache's paths tested; `--selfhost=compare` gives the same with and
without it. `PROM_NATIVE_OPT` set when prom runs changes only the code
compiled then; set when prom is built, the linked code is compiled at
that level (the build script runs again when it changes).

**What was removed.** The selfhost programs' kept program and the
thread that wrote it (`program_key`, `program_to_keep`), and the
selfhost path of reading it ahead: the machinery stays for the user's
own projects. `ParseCache::prebuilt` and the trees in `selfhost.ast`
stay for the whole project.

**Measured** against main (e5e5545), Apple M1 Max (10 cores), load 7,
alternated, best and median of 31 (15 for an empty user cache), ms:

| `prom check examples/shop` | main | T50 |
|---|---|---|
| Rust front end, warm | 4.14 / 4.62 | 4.13 / 4.76 |
| `--selfhost`, `native`, warm | 11.36 / 12.25 | 7.64 / 8.49 |
| `--selfhost`, `native`, empty user cache | 138.78 / 142.57 | 6.99 / 7.87 |
| `--selfhost --no-cache`, `native`, empty user cache | 138.78 / 145.22 | 7.22 / 7.97 |
| Rust front end, `--no-cache` | 4.11 / 4.51 | 3.87 / 4.61 |
| `--selfhost`, `vm`, warm | 12.16 / 13.31 | 10.82 / 12.27 |
| `--selfhost`, `vm`, empty user cache | 39.75 / 40.31 | 10.28 / 11.15 |
| `prom --version` | 3.36 / 4.00 | 3.30 / 3.94 |

The first command with an empty user cache is now the same as the ones
after it (it was the slowest, compiling every flow); `vm` is faster.

`scripts/bench.py` (`native` and `vm`, two rounds each, best): `prom
check --selfhost --no-cache selfhost` 27.2 → 22.9 ms on `native` (the
first run 163 → 25 ms) and 70.7 → 67.2 on `vm`, the Rust front end 19.0
to 20.0. The 12 programs within 3% but `startup` on `native` (+15%),
`records` on `native` (+7%) and `scan`, `descend`, `choices` (-4 to
-10%); `startup` on both engines, `records` and `fib` on `native` timed
again alternated (41 runs): within 1% (`startup` 6.07 → 6.00 ms,
`records` 20.14 → 20.32, `fib` 32.38 → 32.35, best). The programs'
own code is compiled and run as before.

**Not reached**: `native` warm is 7.6 ms against 4.1, 3.5 ms more, not
0.5. Profiled (`samply`, 300 commands, processor time per command): the
run of the check 0.94 ms (of it 0.43 reading the TIR of the flows whose
instructions run through the kernel, 0.11 the tables of `TypedReads`),
the program read 0.82 (the layouts 0.44, the type table 0.23), the
project of the declarations 0.58 (decoding the trees 0.50), the code put
in place 0.39; the rest is threads started and joined and the process's
own start, which grows with the work done. What is left, not done here:

- the layouts and the type table as constant data, made by the build
  script (a format of their own for `Layouts`, whose builder now makes
  them from the types);
- the instructions the kernel runs kept apart from the TIR, so the run
  needs no TIR at all;
- the declarations as constant data rather than trees decoded (the
  types of the inputs and the records and choices are all the run
  needs);
- one thread fewer (the code put in place on the thread that reads the
  program).

**Build.** A clean `cargo build --release` (load 7): 86.3 → 98.6 s
(+12.3 s; processor time 159 → 224 s); after touching `src/lib.rs`:
70.9 → 79.5 s (the library is built twice, once for the
target and once for the build script, and the build script compiles the
selfhost programs: 0.3 s for the program and about 0.8 s for the code on
threads, built with the build script's default `opt-level` 0). The
binary: 10,040,272 → 12,040,720 bytes (+2.0 MB: 1.33 MB of code and the
image of 0.56 MB). The playground builds `prom-stage0` too (a build
dependency is built for every target) but links nothing.

**Targets.** Built and run here: macOS arm64 (debug and release),
macOS x86-64 cross-built on arm64 and run under Rosetta (code linked;
`--selfhost=compare` the same on `selfhost/` and `examples/shop`,
`scripts/native-smoke.sh` passes); `cargo build --lib` for
`x86_64-unknown-linux-gnu` and `x86_64-pc-windows-msvc` (the
`global_asm!` assembled, the code in the library); the playground
(`wasm32-unknown-unknown`, nothing linked). Linux musl and arm64 and
Windows linked and run in CI.

**Tested.** `tvm::keep_tests`: a program written by `linked::write`
and read back is the program made, flow for flow (the shapes of the
inputs made later, so left out), and its flows run the same on `vm`
and `native` on values made from their inputs' types; the selfhost
programs' program linked into prom is the one made from `whole()`, and
the project of their declarations has the declarations of the whole
one. `tvm::tests::miri_flows_run_typed` runs its flows on a linked
program too (Miri, Stacked Borrows). `tests/cache.rs`: the selfhost
programs linked into prom write nothing to the user's cache and give the
same report as `vm-dyn`; with `PROM_SELFHOST_LINKED=0` the kept program
and packs are tested as before. `scripts/native-smoke.sh` checks the
linked code first, then the cache's paths with `PROM_SELFHOST_LINKED=0`.
`--selfhost=compare` (`check` and `test --offline`) on `selfhost/`,
`examples/` and each example, `native` and `vm`, linked and with
`PROM_SELFHOST_LINKED=0`, with an empty, filled and no user cache (172
runs, all the same); the whole suite through `scripts/temp-check.sh`;
fmt; clippy by default, without default features, and for the
playground.

**Version.** No format of the cache changed (`prom-cache 21`); the
image has its own (`IMAGE_FORMAT` 1), only ever read by the binary it
is in.

### 6.51. The selfhost programs started with less work and fewer waits, as built (T51, PROM-118)

T50 linked the selfhost programs into prom, but `prom check --selfhost`
still started about 1.5 ms later than the Rust front end on
`examples/shop` (§6.50 "Not reached"). The target of T51: `native` within
0.5 ms of the Rust front end, best and median, on `examples/shop` and
`examples/`, warm and with an empty cache; `vm` not slower; `selfhost/`
not slower.

**Profiled first.** Marks with the time since the process started and
each thread's processor time, at each step of a command (200 commands,
median), and `samply` over 400 commands. On a machine with 10 cores and a
load of 8 to 9 (as every number here), a process takes 3.3 ms to reach
`main` and 0.5 ms to end after it, the same for both front ends; what
differs is the time in `main`: 0.31 ms for the Rust front end, 1.96 for
`--selfhost`. Its path, the steps each waits for in turn:

- the thread that reads the linked program started 0.14 ms after the
  command did, through a thread of its own (`prom-prepare`) that loaded
  the selfhost programs and started it;
- reading the program took 0.74 ms: the layouts 0.60 (made from the
  types, 207 of them), the type table 0.15, the flows' entries 0.14;
- the declarations' trees, on `prom-prepare`, 0.65 ms, in parallel;
- each value one thread waited for from another came 0.1 to 0.17 ms
  after it was ready (a join, then a `OnceLock` another thread fills):
  on a busy machine a thread that sleeps runs again that much later;
- the run 0.65 ms, of which 0.45 decoding the TIR of the 30 flows whose
  machine code runs an instruction through the kernel (`k_slow`):
  `Kernel` (56 instructions run), `TableSet` (51) and the constant
  `EmptyTable` (47) on `examples/shop`; 146 of the 350 flows have such
  instructions;
- after it, 0.17 ms: a thread started to let go of what the check read,
  the folder listed again (`files_under`, the Rust loader had listed
  it), the join.

**Built**, in the order of what each saved, measured against the step
before it (alternated, best of 30 to 80; the first two together):

1. *The instructions machine code runs through the kernel, without the
   TIR.* `Kernel`: a new kernel function `K::Kernel` is given the kernel
   function's number (`keep::kfn_code`), its result's register and its
   arguments' registers packed in a word (at most three, each below
   2^16, else through `k_slow` as before), and runs it as the typed
   engine does (`t_kernel_on`, which `t_kernel` now calls with the
   flow's list). `TableSet`: `K::TableSet`, given its registers and the
   number of the table's name (read in the TIR only when it fails, for
   its message). `EmptyTable`: `K::TableNew` makes the table. The code
   around each call is `k_slow`'s (`Gen::through_kernel`: what the
   instruction reads written to the frame, then read back). On
   `examples/shop` the TIR of 3 flows is read in a check, not 30 (the
   flow the check starts with, whose inputs the TIR's bridge says, and
   two with `ToDyn`, `FromDyn`, `Dyn` or `Len`). The JIT makes the same
   code for any project.
2. *The layouts as data.* `linked::write` writes the program's layouts
   as made (`Layouts::write`: each layout's size, alignment, pointers and
   kind, each body's fields with their offsets, bits and names, the
   order of their names), and `linked::read` reads them back
   (`Layouts::read`) instead of making them from the types; each option
   without fields gets its block made anew, as the builder makes it.
3. *The type table read when it is first needed.* It is written apart,
   with the record types by their declarations and the fingerprints of
   their layouts (what `TypedReads` needs before the run); a flow's TIR
   is read knowing only how many types there are. A run of the checker
   never needs the table; `Program::types` reads it the first time
   something does (`LinkedTypes`).
4. *Reading starts first, and the thread that runs the checker loads
   it.* `prom check --selfhost` starts reading the program and putting
   its code in place before anything else (`selfhost::read_ahead`). The
   thread with the large stack (`prom-selfhost`) is started right after
   and loads the selfhost programs itself, then runs them; on `native` it
   puts their code in place before the check (`Runtime::prepare`). The
   thread `prom-prepare` is gone on `native` (on `vm`, which makes the
   operations of every flow on threads and waits for them, it stays, and
   is no longer waited for at the end). What the threads that read ahead
   make is handed over as soon as it is made (`crate::handoff`), not
   when the thread has ended (a join).
5. *The main thread does what it can for the checker's.* It decodes
   about half the declarations (by their bytes) while the other thread
   decodes the rest, then loads the project, reads the cache's typed
   entries of its files and lists its folder, and hands all of it over:
   `prom-selfhost` reads no file before the run. The folder is still
   listed apart from the Rust loader's listing (it lists every file, the
   loader only `.prom` and documents, past `exclude`).
6. *Less to make for the declarations.* What the fields and options of
   records and choices are for (their descriptions, said only to the AI,
   which the selfhost programs never ask) is left out of their trees;
   the texts of the selfhost sources are the project's as they are in
   the binary, not copied (`SourceFile::text` is a `Cow<'static, str>`);
   their `prom.toml` is read with the declarations.
7. *Smaller steps.* A few small files of the cache (less than 128 KB of
   sources) are read and loaded on the thread that asks when it has a
   large stack, not on threads started for them (on `examples/`, 12
   files, the main thread waited 0.6 ms for those threads). Each flow's registers are written apart from
   its TIR, as a type and an offset each, for the kernel to read
   (`LazySlots`). What the check read is left to the end of the process
   when the process ends with it, rather than let go on a thread started
   for it.

Of §6.50's list: the layouts are read as made, not made (step 2), and
the type table only when needed (step 3), but both are still decoded,
not used in place; the instructions the kernel runs most no longer need
the TIR (step 1), `ToDyn`, `FromDyn`, `Dyn` and `Len` still do; the
declarations are smaller and decoded on two threads, not constant data
(steps 5 and 6); there is one thread fewer on `native` (step 4).

**Tried and dropped.** Waiting by spinning for 2 ms before sleeping (the
waits are shorter than that): the same time, best and median, and 1 ms
more processor time a command, as the spinning threads took cores from
those they waited for. A thread of its own for half the declarations:
it started as late as the others on a busy machine; the main thread,
running already, does them instead (measured with the other parts of
steps 5 and 7, below).

**Measured** against main (81a4861), each built clean from its own
sources (`git archive`), Apple M1 Max (10 cores), load 11 to 12,
alternated in a shuffled order, each binary with its own copy of the
project and its own user cache, ms, best / median (rounds):

| | main | T51 |
|---|---|---|
| `prom check examples/shop` (Rust front end), warm (40) | 3.13 / 3.51 | 3.10 / 3.57 |
| `--selfhost`, `native`, warm (40) | 4.79 / 5.61 | 4.03 / 4.64 |
| over the Rust front end | +1.66 / +2.10 | +0.93 / +1.07 |
| Rust front end, empty caches (30) | 3.74 / 4.35 | 3.94 / 4.17 |
| `--selfhost`, `native`, empty caches (30) | 5.77 / 6.38 | 4.93 / 5.28 |
| `prom check examples/` (Rust), warm (30) | 4.16 / 4.56 | 4.11 / 4.58 |
| `--selfhost`, `native`, warm (30) | 6.52 / 7.35 | 6.08 / 7.01 |
| Rust, empty caches (20) | 7.81 / 8.35 | 7.98 / 8.42 |
| `--selfhost`, `native`, empty caches (20) | 9.92 / 10.44 | 9.70 / 10.25 |
| `examples/shop`, `--selfhost`, `vm`, warm (30) | 8.75 / 9.65 | 7.61 / 9.30 |
| `examples/shop`, `--selfhost`, `vm`, empty caches (20) | 9.79 / 10.31 | 9.32 / 9.86 |
| `prom --version` (40) | 2.76 / 3.28 | 2.71 / 3.26 |

Each step against the one before it, `examples/shop`, warm, `native`
(the load between 8 and 10): steps 1 to 4 with the spinning tried then
4.42 / 4.78 → 3.97 / 4.27 ms (30 rounds; the Rust front end 2.88 /
3.07); the cache's entries read on the main thread, the sources not
copied, `prom.toml` and the fingerprints ahead −0.39 / −0.16; the
folder listed on the main thread, nothing let go on a thread, half the
declarations on the main thread −0.22 / −0.14 (40 rounds); the
registers apart −0.09 / −0.05 (80 rounds); on `examples/`, a few small
files on the thread that asks 5.81 / 6.11 → 5.73 / 5.92. The processor
time of a command fell too: 5.69 → 5.02 ms on `examples/shop`, 19.8 →
10.4 ms on `examples/` with empty caches (the threads started for a few
small files).

`scripts/bench.py` (`native` and `vm`, two rounds each, alternated,
best): the 12 programs within 2.2% on both engines, every checksum the
Rust one; `prom check --selfhost --no-cache selfhost` 25.4 → 24.4 ms on
`native` (−3.9%), 73.0 → 71.3 on `vm`, the Rust front end 20.8.

**Not reached**: within 0.5 ms of the Rust front end. On
`examples/shop`, `--selfhost` is now 0.9 ms (best) to 1.1 ms (median)
over it, on `examples/` 1.7 to 2.4 ms. What is left, on `examples/shop`
(marks, median, from `main`): 0.15 ms before the thread with the large
stack runs; the declarations, 0.25 ms on each of two threads; the wait
for the program (its layouts 0.25, its flows 0.15, on a thread of its
own, and 0.1 to wake the thread that waits); 0.1 ms between the program
and the run; the run 0.37 ms (the Rust front end's whole work is 0.31,
lexing, parsing and checking); 0.1 after it. On `examples/` (12 files)
the cache's typed entries are read and checked (0.6 ms) and loaded (0.4)
before a run of 1.0 ms. What parity would take:

- the program, its machine code's tables and the declarations as data
  the binary uses where it is, not decoded: the layouts, the flows'
  entries, each flow's `Env` and pool, and the declarations' trees read
  from the image in place. Those types own their parts (`Box`, `Vec`,
  `String`, `Arc`, a `HashMap` for each record's fields); borrowing them
  from the binary instead changes them wherever the engines and the
  checker use them. About 0.4 ms of a command;
- a faster prom checker: its run alone takes longer than the Rust front
  end's whole work, and on `examples/` loading what the cache keeps of
  12 files takes as long again;
- on a busy machine, no thread between the command and the run: a
  thread starts, and a thread that sleeps wakes, 0.1 ms or more after it
  is asked to. The checker needs a large stack, which only a thread of
  its own has on every target (the main thread's comes from the system
  on Linux).

**Build.** A clean `cargo build --release` (load 11): 121 → 144 s, the
processor time 275 → 280 s (the build script also writes the layouts,
the record types and their fingerprints, and the registers apart). The
binary: 12,079,552 → 12,189,680 bytes (+110 KB: the registers of each
flow apart, the layouts).

**Tested.** `tvm::keep_tests::a_linked_program_is_the_program_made`
also checks that the linked program's layouts are those made, type for
type, its record types and their fingerprints those of the table and
`image::fingerprint`, and its type table, read when asked for, the one
made. A flow of `tvm::tests` (`kernels_apart`) runs kernel functions
machine code leaves to the kernel, table sets and new tables, on `vm`
and `native` against `vm-dyn`, on generated inputs. `handoff`'s tests:
a value given before or after it is waited for, and a panic. The whole
suite through `scripts/temp-check.sh`; `tvm::tests::miri`, Stacked and
Tree Borrows; `--selfhost=compare` (`check` and `test --offline`) on
`selfhost/`, `examples/` and each example, `native` and `vm`, linked and
with `PROM_SELFHOST_LINKED=0`, with an empty, filled and no cache (264
runs, all the same); `scripts/native-smoke.sh`; fmt; clippy by default,
without default features, and for the playground.

**Version.** The image's format is 2 (`IMAGE_FORMAT`); no format of the
cache changed (`prom-cache 21`). Machine code the native engine compiles
for any project calls the kernel in the three ways above; the cache of
native code is keyed by the build (`PROM_NATIVE_BUILD`), so code an
older build kept is not read.

### 6.52. The selfhost programs' start nearer the Rust front end's, as built (T52, PROM-119)

After T51, `prom check --selfhost` still ended later than the Rust front
end: on `examples/shop` 0.76 ms (median, alternated runs), on `examples/`
1.60 ms. The target of T52: within 0.5 ms on both, best and median; no
output changed; `vm` and `selfhost/` not slower.

**Profiled first.** Marks with the time since `main`, each thread's
processor time, the process's page faults and its resident memory, at
each step (40 to 100 commands, median), and `samply` over 300 to 400
commands, on a machine of 10 cores with a load of 8 to 10. On
`examples/shop`, from `main` to its end: the Rust front end 0.27 ms, the
prom one 1.10. Its path:

- the program read on its own thread, 0.41 ms of processor time, half of
  it the first touch of pages (the same read done again took 0.20): the
  entries of the flows were spread between their TIR, so reading them
  touched every page of the program's 650 KB; each flow was 1,152 bytes
  (its TIR, its operations and what is read apart held in place, not
  boxed);
- the machine code's tables on another thread, 0.34 ms: a vector for each
  flow's callees and passes, and each long constant text looked up in the
  process's table of constants, under a lock;
- the declarations of all 8 files, 0.50 ms on two threads; a check reads
  those of 2 of them (the checker's flows, the parser's records);
- each wait of one thread for another: 0.05 to 0.18 ms (median) between
  the value handed over and the waiting thread running again;
- the run, 0.26 ms, of which 0.11 decoding the TIR of 3 flows: the flow
  the check starts with (its inputs, what it gives, the bytes of its
  frame to zero) and two whose machine code runs `Len`, `ToDyn`,
  `FromDyn`, `Dyn` and `Convert` through the kernel (`K::Slow`), which
  takes the instruction from the TIR. On `examples/` 10 flows' TIR were
  decoded, some for a `switch` their machine code leaves to the kernel
  (`k_switch`);
- on `examples/`, the folder was walked twice (once by the loader, once
  for the files `knowledge` lines name), and the 12 cache entries, read
  one after the other, then loaded on threads (their 290 KB counted
  against a limit meant for 128 KB of sources): the threads started 0.1
  ms or more late;
- after `main`, the end of the process: 0.70 ms against the Rust front
  end's 0.48. Measured with a program that only touches memory, the
  memory a process touches costs about 0.1 ms per MB, when it is first
  touched and when the process ends; the prom front end touched 4.4 MB
  more (8.2 MB against 3.6).

**Built**, in the order of what each saved:

1. *What machine code needs of a flow's TIR, kept apart from it.* For
   each flow linked into prom, `build.rs` writes, apart from its TIR
   (`keep::encode_apart`, read when first needed: `LazyApart`): its
   inputs and the `Own` of each, what it gives, its texts, lists of
   registers, unwinds and `switch` tables, the names and types of its
   inputs (`Bridge`), the bytes of a new frame to zero, and the
   instructions its machine code runs through the kernel with their
   places (`tir::Apart`). The code generator says which those are
   (`Gen::slow`), so the code is compiled before the program is written.
   The kernel's functions and the typed engine read them through the flow
   (`Flow::texts`, `lists`, `unwind`, `switches`, `inputs`, `input_own`,
   `gives`, `bridge_inputs`, `zero`, `kernel_inst`), from what is kept
   apart for a linked flow, else from its TIR; an instruction not kept
   apart (none today) is read from the TIR as before. A check of
   `examples/shop`, `examples/` or `selfhost/` decodes no TIR.
2. *The declarations a check reads, and no others.* A module's tree is a
   `project::Ast`: made, or decoded the first time something reads it.
   The thread that loads the selfhost programs decodes those of
   `checker.prom` and `parser.prom` (`WARM`), 25 KB of 49; the others are
   decoded when first read (`prom lsp --selfhost`, the flows tests run).
   The main thread decodes none: it loads the project. The declarations
   of the selfhost sources have no syntax errors (tested), so none go
   unsaid when they are decoded later.
3. *The cache's entries loaded as they are read.* The main thread hands
   the project over, then reads the typed entries of its files one after
   the other and sends each as it is read; the checker's thread loads
   each as it comes (`SelfhostCache::load_typed_each`), no threads
   started for them.
4. *One walk of the folder.* The loader lists every file under the root
   in the walk that finds the modules (`project::load_apart_listing`), in
   the order the second walk gave (`files_under`), under the folders it
   does not walk too.
5. *Less to read for the program and the machine code.* The flows'
   entries come first and their TIR, registers and what is kept apart
   after all of them, so reading the entries touches their pages only; a
   flow's TIR, operations and what is kept apart are boxed (a flow is 296
   bytes, not 1,152); the callees of all flows are one block
   (`tvm::Piece`), as are the passes of their machine code; a field of a
   record is found by name in an index made when first needed
   (`Body::index`); the long constant texts of the linked code are made
   immortal without the process's table (`Text::immortal`): the program
   is made once per process.

**Tried and dropped.** Waiting by spinning for 150 µs before sleeping:
the waiting thread then spent the time spinning, the time to the run the
same. The thread that loads the selfhost programs decoding half the
declarations and the main thread the other half: the main thread then
handed the project over later on `examples/`, and the selfhost programs
were ready no sooner (they wait for the program's read).

**Measured** against main (c0a845c), each built from its own sources,
Apple M1 Max (10 cores), load 9, alternated in a shuffled order, each
binary with its own copies of the projects and its own user cache, ms,
best / median of 50 rounds (150 for the first three rows, timed alone);
`--selfhost` on `native` but where `vm` is said:

| | main | T52 |
|---|---|---|
| `prom check examples/shop` (Rust front end), warm (150) | 4.34 / 4.94 | 4.39 / 4.88 |
| `--selfhost`, warm (150) | 5.15 / 5.88 | 5.04 / 5.68 |
| over the Rust front end | +0.81 / +0.94 | +0.65 / +0.80 |
| Rust front end, warm | 4.42 / 4.84 | 4.34 / 4.79 |
| `--selfhost`, warm | 5.10 / 5.83 | 5.18 / 5.79 |
| Rust front end, empty caches | 5.09 / 5.82 | 5.14 / 5.86 |
| `--selfhost`, empty caches | 6.18 / 7.01 | 6.00 / 6.81 |
| over the Rust front end | +1.09 / +1.19 | +0.86 / +0.95 |
| `prom check examples/` (Rust), warm | 5.37 / 6.08 | 5.27 / 6.14 |
| `--selfhost`, warm | 7.05 / 8.14 | 6.62 / 7.12 |
| over the Rust front end | +1.68 / +2.06 | +1.35 / +0.98 |
| Rust, empty caches | 9.09 / 9.85 | 9.04 / 9.69 |
| `--selfhost`, empty caches | 10.90 / 11.85 | 10.45 / 11.57 |
| over the Rust front end | +1.81 / +2.00 | +1.41 / +1.88 |
| `examples/shop`, `--selfhost`, `vm`, warm | 9.24 / 9.90 | 8.38 / 9.57 |
| `examples/shop`, `--selfhost`, `vm`, empty caches | 10.33 / 11.53 | 10.26 / 10.86 |
| `prom --version` | 3.91 / 4.34 | 3.83 / 4.30 |

From `main` to its end (marks, median of 30 to 40, sets of each binary
in turn) `--selfhost` on `examples/shop` went from 1.02 to 0.79 ms at a
load of 8 (the Rust front end 0.27), and from 1.23 to 1.03-1.11 at a
higher one; a run, 0.26 → 0.17 ms; on `examples/`, from 3.2-4.2 to
2.3-2.5 ms (the Rust front end 1.1). The process touches 1 MB less
(8.2 → 7.2 MB, 703 → 634 page faults). On a busy machine the gain on
`examples/shop` is hard to see end to end: the load moves the median of
either binary by more than it. With 50 rounds it is the same for both;
with 150, timed alone, 0.2 ms better.

`scripts/bench.py` (`native` and `vm`, two rounds each, alternated,
best): `prom check --selfhost --no-cache selfhost` 26.8 → 23.9 ms on
`native` (−10.8%), 72.2 → 72.2 on `vm`, the Rust front end 20.8; the 12
programs within 2.7%, but `choices` on `native` (+5.2%), timed again
alternated (three rounds of five): 55.2 → 56.0 ms, best; every checksum
the Rust one.

**Not reached**: within 0.5 ms of the Rust front end. On `examples/shop`
`--selfhost` is now 0.65 ms (best) to 0.80 ms (median) over it, with
empty caches 0.86 to 0.95; on `examples/` 1.35 to 0.98 warm, 1.41 to 1.88
with empty caches.

What is left, on `examples/shop` (marks, median, from `main`): the
declarations of the checker and the parser, 0.25 ms on one thread; the
program, 0.27 ms of processor time on its own thread, and the machine
code's tables 0.24 on another; each value handed between threads
arrives 0.05 to 0.18 ms after it is ready (median, 40 commands: the
program 0.09, the machine code 0.18, the result 0.07); the run 0.17 ms;
the end of the process 0.2 ms longer than the Rust front end's, for the
3.3 MB more it touches (7.2 MB, the Rust front end 3.9; of it, 2.2 MB
pages of prom's code and of the selfhost programs' machine code, 1.4 MB
of the heap). On `examples/` the run is 0.65 ms and the 12 cache entries
take 0.35 ms to read and 0.28 to load, while the Rust front end's whole
work is 1.1 ms. What parity would take, beyond §6.51's list (the program,
the machine code's tables and the declarations used where they are in
the binary, not decoded):

- no thread between the command and the run, and none between the
  parts of the start: on a busy machine each hand-over costs about 0.1
  ms; the checker needs a stack larger than the main thread's;
- fewer pages touched: the selfhost programs' machine code laid out in
  the order a check runs it, and less made on the heap;
- a faster prom checker, and a faster load of the cache's entries.

**Build.** The binary: 12,189,680 → 12,328,512 bytes (+139 KB: what is
kept apart from each flow's TIR). The build script compiles the machine
code before it writes the program; it takes as long.

**Tested.** `tvm::keep_tests::a_linked_program_is_the_program_made` now
links its program with the instructions its machine code runs through
the kernel (compiled for the machine that runs the test,
`tnative::linked::kernel_of`), and checks that what is kept apart of each
flow is its TIR's, instruction for instruction; its flows run the same
on `vm` and `native` as the program made, reading what is kept apart.
`tvm::tests` links its program the same way. `project::tests`: the files
listed with the modules are those `files_under` lists, in its order, with
`prom.toml`'s `exclude`, folders always skipped, hidden ones, links, a
subfolder and a single file. `selfhost::tests`: the declarations linked
into prom have no syntax errors. The whole suite through
`scripts/temp-check.sh`; `tvm::tests::miri`, Stacked and Tree Borrows;
`--selfhost=compare` (`check` and `test --offline`) on `selfhost/`,
`examples/` and each example, `native` and `vm`, linked and with
`PROM_SELFHOST_LINKED=0`, with an empty, filled and no cache (264 runs,
all the same as main; `examples/` as a whole has 4 errors, so its tests
do not run, as on main); `scripts/native-smoke.sh`; fmt; clippy by
default, without default features, and for the playground; the build
without the `native` feature and the playground's build.

**Version.** The image's format is 3 (`IMAGE_FORMAT`); no format of the
cache changed (`prom-cache 21`).

### 6.53. The selfhost programs' start, nearer again, as built (T53, PROM-120)

After T52, `prom check --selfhost` still ended later than the Rust front
end: on `examples/shop` 0.57 ms (median, alternated runs), on `examples/`
0.97 ms. The target of T53: within 0.5 ms on both; no output changed.

**Profiled first.** Marks at each step of every thread with the time
since `main`, the thread's processor time and the process's page faults
(median of 30 to 40 commands, a machine of 10 cores at a load of 8 to 10),
and `samply` over 300 commands. On `examples/shop`, from `main` to its
end: the Rust front end 0.29 ms, the prom one 0.82. The three things read
at start took about the same, each on its own thread: the declarations of
the checker and the parser 200 µs of processor time, the program 270 µs
(of which the layouts 185, 50 of them the names of the fields, each
looked up in the process's table of names under a lock), the machine
code's tables 245 µs (380 constants, 286 of them long texts, each two
allocations, and each constant of a pool copied through a vector of its
own: the threads waited on the allocator's lock); the selfhost project
made, 110 µs; the run 200 µs, a third of it reading the registers (24 to
44 flows) and what is kept apart (3 to 10 flows) of the flows it runs
through the kernel. On `examples/` the run (0.69 ms) and the cache:
12 entries read one after the other on the main thread (about 30 µs
each: the hash of the text, opening and reading the file) and loaded on
the checker's thread (about 25 µs each), so the run started 0.5 ms after
the project was read. And outside `main`: the process's end costs about
0.1 ms per MB it touched (the prom front end touched 7.1 MB on
`examples/shop`, the Rust one 3.7).

**Built**, in the order of what each saved:

1. *No declarations decoded.* The image linked into prom (format 4) has,
   for each file, its flows and records by name and place
   (`linking::names`); the flow a check runs and the record it is given
   are found there (`Selfhost::decl_of`), and the run starts from the
   place of the flow (`Runtime::run_here_at`, `typed_run_at`), its
   inputs found by the names the program has for them. Every file's
   declarations are decoded when first read (`prom lsp --selfhost`, a
   run on the dynamic engine); a check reads none.
2. *The machine code's tables in fewer allocations.* The texts among the
   constants are made at once, their strings those of the binary, not
   copied, their counted strings in one block (`Text::in_binary`; a
   counted string is read through `bytes` and `size`, `TextData::str`);
   the pools of all flows are one block, each constant written into it
   (`codegen::pool_into`). 245 → 165 µs of processor time.
3. *The layouts' names those of the binary.* A field's name is the
   string in the image as it is (`value::name_in_binary`), not looked up
   among the process's names. The layouts 185 → 135 µs.
4. *The registers where they are.* Each flow's registers are written as
   `Slot` has them (three `u32`, little-endian), at a multiple of 4 in the
   binary (the image is at a multiple of 8, `IMAGE`, and padded so that
   the program and its blobs are too, `pad_for`); they are checked against
   the layouts and used where they are, or copied when they are not at
   such a place (`linked::read_slots`). The run reads none.
5. *The cache's entries of a project in one, read and loaded on two
   threads.* As the parse cache keeps the trees of a project in one entry
   (`asts`), the typed entries of all its files are kept in one too
   (`selfhost-typeds`, `SelfhostCache::read_typed_whole`), written by a
   check that found it missing and read every file's own entry (a check
   that writes entries of its own leaves it to the next one, so that a
   check with empty caches takes no longer). The main thread tells each
   file's text as it reads it, hands the project over, then reads that
   entry, or leaves each file's entry to read; it and the checker's
   thread then load the entries left, one each at a time
   (`EntriesAhead`).

**Tried and dropped.** Reading the entries of each file as soon as the
file was read, on the checker's thread: it was busy reading them when the
project was handed over, and the run started no sooner. Writing the
project's entry in the check that writes each file's: `examples/` with
empty caches took 0.5 ms longer.

**Measured** against main (179c20d), each built from its own sources,
Apple M1 Max (10 cores), load 8 to 10, alternated in a shuffled order,
each binary with its own copies of the projects and its own user cache,
ms, best / median:

| | main | T53 |
|---|---|---|
| `prom check examples/shop` (Rust front end), warm (150) | 4.25 / 4.86 | 4.27 / 4.92 |
| `--selfhost`, warm (150) | 4.90 / 5.61 | 4.86 / 5.51 |
| over the Rust front end | +0.65 / +0.75 | +0.59 / +0.59 |
| `prom check examples/` (Rust), warm (150) | 5.24 / 5.77 | 5.19 / 5.85 |
| `--selfhost`, warm (150) | 6.18 / 6.93 | 6.06 / 6.80 |
| over the Rust front end | +0.94 / +1.16 | +0.87 / +0.95 |
| `examples/shop` (Rust), empty caches (40) | 5.23 / 5.88 | 5.22 / 5.72 |
| `--selfhost`, empty caches (40) | 6.03 / 6.88 | 5.85 / 6.53 |
| over the Rust front end | +0.80 / +1.00 | +0.63 / +0.81 |
| `examples/` (Rust), empty caches (40) | 9.00 / 9.97 | 9.01 / 10.62 |
| `--selfhost`, empty caches (40) | 10.35 / 11.42 | 10.24 / 11.31 |
| over the Rust front end | +1.35 / +1.45 | +1.23 / +0.69 |
| `prom --version` (100) | 3.69 / 3.99 | 3.70 / 4.00 |

Every output the same as main's. On this machine the gain is smaller end
to end than inside `main`: the load moves either binary's median by more
than it, and the end of the process, which follows the memory touched,
changed less.

`scripts/bench.py` (`native` and `vm`, two rounds each, alternated,
best): `prom check --selfhost --no-cache selfhost` 23.7 → 23.4 ms on
`native` (−1.3%), 71.3 → 70.9 on `vm`; the 12 programs within 2% (the
largest, `tables` and `names` on `native`, +1.9% and +1.8%); every
checksum the Rust one.

From `main` to its end (marks, median of 40): `examples/shop` 0.82 →
0.70 ms (the Rust front end 0.29), `examples/` 2.07 → 1.96 (1.14). The
process touches less: `examples/shop` 7.1 → 6.6 MB (635 → 596 page
faults), `examples/` 8.6 → 8.5 MB.

**Not reached**: within 0.5 ms of the Rust front end. `examples/shop` is
0.59 ms over warm (best and median, 150 rounds), 0.63 to 0.81 with empty
caches; `examples/` 0.87 to 0.95 warm, 0.7 to 1.2 with empty caches.

What is left, measured: on `examples/shop`, from `main`, the program
(the layouts 135 µs of processor time, the flows' entries 75) and the
machine code's tables (165) still decoded on their threads, then a
hand-over of 50 to 70 µs before the run, the run 200 µs (of which 25 to
50 decoding what is kept apart of 3 flows); outside `main`, the process's
start is the Rust front end's, and its end 0.4 to 0.5 ms longer: it
touches 2.9 MB more (6.6 MB, the Rust front end 3.7), pages of the
selfhost programs' machine code and of the image as much as the heap.
On `examples/`, the run (0.69 ms against the Rust checker's 0.26) and the
cache's entries: the one entry of the project read in about 130 µs (the
hash of its 55 KB of text 35, the read and its checksum 90, page faults
included) and its 12 parts loaded in about 25 µs each, now on two
threads; the run starts 0.4 ms after the project is read. What parity
would take:

- the layouts, the flows' entries and the machine code's tables used
  where they are in the binary (made by `build.rs` as Rust data, not
  decoded), and what is kept apart of each flow too;
- the run on the main thread with a stack of its own, so that neither
  the project nor the result is handed between threads;
- fewer pages touched: the machine code laid out in the order a check
  runs it, the cache's images loaded where they are read rather than
  copied;
- a faster prom checker on projects of many files.

**Build.** The binary: 12,328,512 → 12,493,040 bytes (+165 KB: the
registers written fixed-width, the names).

**Tested.** `selfhost::tests` (the names linked are the declarations',
at their places; `decl_of` finds the flows and records a check uses);
`tvm::keep_tests` (the registers read where they are at every offset,
copied when not at a multiple of 4, the same either way, refused for a
type the layouts do not have or another size; the linked program's
registers are the program made's); `value::text::tests` (texts of the
binary are the texts, uncounted, not copied, read by character);
`cache::tests` (the entry of a whole project gives each module's
payload, for the same texts in the same order only; a cut one is a
miss); `tests/cache.rs` (bad entries are misses on every engine, the
entry of the whole project too). The whole suite through
`scripts/temp-check.sh`; `tvm::tests::miri` and `value::text::tests`
under Miri, Stacked and Tree Borrows; `--selfhost=compare` (`check` and
`test --offline`) on `selfhost/`, `examples/` and each example, `native`
and `vm`, linked and with `PROM_SELFHOST_LINKED=0`, with an empty,
filled and no cache (264 runs, the same output as main's);
`scripts/native-smoke.sh`; fmt; clippy by default, without default
features, and for the playground; the build without the `native`
feature and the playground's build.

**Version.** The image's format is 4 (`IMAGE_FORMAT`); a new kind of
entry in the cache (`selfhost-typeds`), no format of the others changed
(`prom-cache 21`).

### 6.54. The prom checker's run, and the project's entry read while the project is, as built (T54, PROM-121)

After T53, `prom check --selfhost` still ended later than the Rust front
end: on `examples/shop` 0.48 ms (median, alternated runs), on `examples/`
0.76 ms. The target of T54: within 0.5 ms on both, the prom checker's run
as fast as the Rust checker's, and less memory touched; no output changed.

**Profiled first.** Marks on every thread (the time since `main`, the
thread's processor time, the process's page faults), `samply` over 6,000
checks of `examples/` in one process (`loop_check` in
`tests/selfhost_bench.rs`, with `PROM_PERF_MAP`), and `samply` over 200
commands weighted by processor time. Then, once step 1 below was built,
the process cut in three, measured from the parent (40 runs of each
command, medians):

| | before `main` | `main` | after `main` (the end) |
|---|---|---|---|
| `examples/shop`, Rust front end | 3.77 ms | 0.30 | 0.47 |
| `examples/shop`, `--selfhost` | 3.69 | 0.77 | 0.53 |
| `examples/`, Rust front end | 3.71 | 1.17 | 0.50 |
| `examples/`, `--selfhost` | 3.68 | 1.65 | 0.55 |

So what is left of the gap is inside `main` (about 0.47 ms on both
projects): the end of the process costs 0.05 ms more, not the 0.4 to 0.5
that §6.53 estimated from the memory touched.

On `examples/`, from `main`: the project read on the main thread until
about 0.8 ms, as for the Rust front end; then the entry of the whole
project read (0.13 ms) and its 12 parts loaded (0.15 to 0.25 ms on two
threads), so the run started 0.35 to 0.5 ms after the project was read;
then the run, 0.63 to 0.69 ms (the Rust checker 0.26), with about 100
page faults, half of them the machine code's (touching all of it first
cut the run from 0.76 to 0.63 ms).

The run itself has no single hot spot: the machine code of the flows 43%
of its time; tables (made, set, looked up, let go of) about 22%, joining
texts 11%, letting go of blocks 10%, `malloc` and `free` 15% (much of it
under the tables and texts). In the prom checker: `values.shown` was
worked out for every value of a `when` on a choice, though only a
problem's message uses it, and it runs the lexer on every label
(`checker.label_text`): 8% of the run; `check_test` found the place of the
test's name and of each `pretend`'s question for every test, though only
problems use them: 3 to 4%; `decomposed` (`checker.slug`, on every name
checked for accents) made `Value`s of an ASCII name and back.

On `examples/shop` the run is 0.18 ms (0.10 of it work, the rest page
faults). The start is what is late: the checker's thread starts 0.12 to
0.52 ms after it is asked for (a machine of 10 cores at a load of 9), and
the program's tables are read until 0.35 to 0.66 ms, while the project is
read by 0.27 to 0.34.

**Built**, in the order of what each saved:

1. *The project's entry read while the project is.* The typed entry of a
   whole project (§6.53) is now found by the target checked, made
   canonical (`selfhost-project`, `SelfhostCache::read_typed_project`),
   not by its modules' texts, and holds the texts it was written for.
   The thread that loads the project tells the root and the target as
   soon as it has found them, before it reads any file
   (`project::Tell::root`); the checker's thread, first thing, reads the
   entry and leaves its modules' parts to load (`EntriesAhead::guess`),
   then loads them once the selfhost program is ready, while the project
   is still being read; the main thread helps once it has handed the
   project over. What was loaded is the project's only when the entry was
   written for the modules' texts, in their order
   (`ProjectPayloads::is_for`); otherwise it is let go of (a task of an
   earlier generation gives nothing) and each module's own entry is read,
   as before. The entry is written, as before, by the check after one that
   read every module's own entry, now for a project of one module too.
   On `examples/` every module is loaded 0.04 to 0.1 ms after the project
   is read, not 0.35 to 0.5.
2. *The prom checker works out what only problems need only for a
   problem.* `statements.when_value` makes `values.shown` of the choice
   only for the message of an E0261; `checker.check_test` finds the place
   of the test's name and of a `pretend`'s question only for the problem
   that names it. The run on `examples/` in one process: 0.73 → 0.68 ms.
3. *`decomposed` of an ASCII text is that text,* in the kernel, as
   `normalize` already was (NFD leaves ASCII as it is), without making
   `Value`s.
4. *Flows found by place with a cheap hash.* The table of each flow's
   number by module and declaration (`Program::by_decl`) hashed its keys
   with SipHash; its keys are made by prom and never read from outside,
   so it now mixes the two numbers (`DeclHasher`). Reading the program
   linked into prom spent about 15 µs of processor time hashing them.

**Tried and dropped.** All the linked flows compiled at Cranelift's
`speed` level (a process compiles the flows without loops at `none`):
the code 1.33 → 1.36 MB, the run no faster (0.74 ms either way, in one
process). Touching every page of the machine code ahead on a thread of
its own: no faster end to end (the page faults of two threads of one
process wait on each other). The main thread making what the checker's
thread makes before the run (`Runtime::prepare`) when that thread starts
late: the same medians.

**Measured** against main (55c7fc9), each built from its own sources,
Apple M1 Max (10 cores), alternated in a shuffled order, each binary with
its own copies of the projects and its own user cache, ms, best / median.
The machine was shared and loaded by other work: at a load of 13 to 15
(the 300 and 200 rounds), and with empty caches at 14:

| | main | T54 |
|---|---|---|
| `prom check examples/shop` (Rust front end), warm (300) | 4.24 / 4.74 | 4.33 / 4.82 |
| `--selfhost`, warm (300) | 4.75 / 5.47 | 4.89 / 5.53 |
| over the Rust front end | +0.50 / +0.73 | +0.56 / +0.71 |
| `prom check examples/` (Rust), warm (300) | 5.14 / 5.68 | 5.18 / 5.75 |
| `--selfhost`, warm (300) | 6.11 / 6.78 | 5.75 / 6.43 |
| over the Rust front end | +0.97 / +1.09 | +0.56 / +0.69 |
| `examples/shop`, over the Rust front end, warm (200) | +0.74 / +0.84 | +0.61 / +0.88 |
| `examples/`, over the Rust front end, warm (200) | +0.83 / +1.23 | +0.69 / +0.91 |
| `examples/shop` (Rust), empty caches (40) | 4.52 / 4.83 | 4.52 / 4.92 |
| `--selfhost`, empty caches (40) | 4.93 / 5.47 | 5.13 / 5.57 |
| over the Rust front end | +0.41 / +0.64 | +0.61 / +0.64 |
| `examples/` (Rust), empty caches (40) | 5.46 / 5.83 | 5.46 / 5.95 |
| `--selfhost`, empty caches (40) | 6.33 / 6.86 | 6.05 / 6.68 |
| over the Rust front end | +0.87 / +1.03 | +0.59 / +0.73 |

Earlier, at a load of 9 (80 rounds, a build of the same changes with
unused marks in it): `examples/` +0.74 / +0.87 → +0.47 / +0.52 over the
Rust front end, `examples/shop` +0.53 / +0.61 → +0.42 / +0.58. Every
output the same as main's. `examples/` gains 0.3 to 0.4 ms whatever the
load; `examples/shop` is the same as main within the noise of the load
(its start, not its run, is what is late).

The run of `examples/` in one process (`loop_check`, best of 300): 0.73
→ 0.68 ms; `examples/shop` 0.10 either way.

`scripts/bench.py` (`native` and `vm`, two rounds each, alternated,
best): `prom check --selfhost --no-cache selfhost` 24.3 → 23.5 ms on
`native` (−3.0%), 71.3 → 71.5 on `vm`; the 12 programs within 1.5% but
`choices` on `vm`, +3% (231 → 237 to 240 ms in four rounds): the typed
VM's code is not changed, and the build of the same changes with marks
left in it gave 232 to 233, as main, so it is where the linker placed
that code; `scan` on `native` −6.6% (noise of the same kind); `startup`
5.2 to 7.0 ms on either binary. Every checksum the Rust one.

**Build.** The binary: 12,493,040 → 12,513,200 bytes (+20 KB).

**Not reached**: within 0.5 ms of the Rust front end. `examples/` is now
0.47 to 0.69 ms over at best and 0.52 to 0.91 at the median (main: 0.74
to 0.97 and 0.87 to 1.23), depending on the load; `examples/shop` 0.42
to 0.61 at best and 0.58 to 0.88 at the median (main: 0.50 to 0.74 and
0.61 to 0.84). The prom checker's run is not as fast as the Rust
checker's: 0.6 ms against 0.26 on `examples/`. The process touches about
as much memory as before: `examples/` 8.5 → 8.4 MB (710 → 703 page
faults), `examples/shop` 6.7 MB (606 → 598); the Rust front end 4.7 MB.

What is left, measured:

- On `examples/`, the run: 0.6 ms against the Rust checker's 0.26. Its
  time is spread over tables, texts and letting go of blocks, each made
  by the kernel through the system's allocator (`malloc` and `free` 15%
  of the run), and over the checker's own work (it builds keys of texts,
  `"<module> <flow>"`, and walks the body of the flow each test tests);
  and about 50 pages of machine code are touched for the first time (the
  checker's code is 0.8 MB: the flows' code is large, `check_statement`
  alone 47 KB).
- On `examples/shop`, the start: the checker's thread starts late on a
  busy machine, and the program's tables (the layouts, the flows'
  entries, the machine code's tables) are still decoded, on threads that
  wait on the allocator's lock; under load the processor time of the
  start counts more than how it is spread over threads.
- Before and after the run, about 0.15 ms: the project and the files made
  `Value`s and then typed, the report made a `Value`, then JSON, then the
  diagnostics, and handed back to the main thread.

**Tested.** `cache::tests` (the entry of a project is found by its target
only, gives each module's payload, is for the same texts in the same
order only, and a cut one is a miss); `tests/cache.rs` (bad entries are
misses on every engine, the project's entry too; the entry read ahead is
used only for its texts: after an edit the check is the one without the
cache, and the entry is written again by the next check; a file of the
project and the whole project each have their own). The whole suite
through `scripts/temp-check.sh`; `tvm::tests::miri` under Miri, Stacked
and Tree Borrows; `--selfhost=compare` (`check` and `test --offline`) on
`selfhost/`, `examples/` and each example, `native` and `vm`, linked and
with `PROM_SELFHOST_LINKED=0`, with an empty, filled and no cache (288
runs, the same output as main's); `scripts/native-smoke.sh`; fmt; clippy
by default, without default features, and for the playground; the build
without the `native` feature and the playground's build.

**Version.** A new kind of entry in the cache (`selfhost-project`, which
replaces `selfhost-typeds`); no format of the others changed (`prom-cache
21`); the image's format is still 4.

### 6.55. The front end written in prom made the default, as built (T55, PROM-122)

Since T50 the lexer, parser and checker written in prom (`selfhost/`) are
compiled when prom is built and linked into it, and since T54 `prom check
--selfhost` ends within about 0.5 ms of the Rust front end on the
examples. T55 makes them the default front end of every command that
reads a program, keeps the Rust one for one release as a fallback and as
the oracle, and says where the Rust one is still used and why.

**Which front end runs.** `Front::standard` (`src/cli/mod.rs`) decides,
when no flag says:

1. a flag wins: `--rust-frontend` (new) the Rust lexer, parser and
   checker; `--selfhost` the one written in prom (the default now; still
   taken, so that scripts keep working, and changes nothing);
   `--selfhost=compare` both, compared, as before;
2. else `PROM_FRONTEND`: `rust` or `prom` (`selfhost` too); any other
   value is said once on stderr (`prom: PROM_FRONTEND=go is not a front
   end (`prom` or `rust`); the default is used`) and the default used;
3. else the one written in prom when the binary has the selfhost
   programs' machine code linked into it (`selfhost::has_linked_code`:
   the `native` feature, a 64-bit little-endian target the code could be
   made for, §6.50), whatever engine runs the program; the Rust one in a
   binary without that code and on WebAssembly (below).

**The front end's engine is its own.** `PROM_ENGINE` and `--native`
choose the engine of the user's program, not of prom's own front end:
the selfhost programs run on their linked machine code whatever that
engine is (`selfhost::engine`, set on every runtime of theirs, and the
code put in place only for it). They follow the program's engine only
with `PROM_SELFHOST_LINKED=0` (the program then made from the trees, as
before, for tests and to compare), when blocks are counted, or in a
binary without the code. Before this, on `PROM_ENGINE=vm` they ran on
the typed VM, 4 ms slower than on their code, and on the dynamic engines
50 to 65 times slower (`prom check --selfhost --no-cache selfhost` 0.99 s
on `vm-dyn`, 1.33 s on `native-dyn`, 1.17 s on `tree`); now 0.02 s on
every engine.

**Switched**, to the front end written in prom: `prom check`, `run`,
`test`, `replay`, `serve`, `build` and `lsp`, on every engine. `prom lsp` takes
`--rust-frontend` and `--selfhost`, `PROM_FRONTEND`, and the client's
setting `"selfhost"` in `initializationOptions` (`false` now selects the
Rust one; a flag wins over the setting, the setting over the variable).
A run's `--estimate` follows the calls the prom checker found, as with
`--selfhost` before.

**Not switched, and why:**

- *Binaries without the selfhost programs' machine code* (built without
  the `native` feature, or for a target the code was not linked for,
  §6.50). There the prom front end would run on the typed VM: `prom check
  examples/shop` 8.5 ms against the Rust front end's 4.2. So that nobody
  gets slower, the Rust front end stays their default for now;
  `PROM_FRONTEND=prom` runs the prom one, with the same output. The
  release binaries all have the code.
- *The browser playground* (WebAssembly). The selfhost programs recurse
  deeply and run on a thread with 512 MB of stack (`STACK_BYTES`); the
  playground has one thread and stops flows at 250 levels (`MAX_DEPTH`),
  and `build.rs` links no selfhost program into it (it would add several
  MB to the download). It calls the Rust checker as a library.
- *Executables made by `prom build`.* The project is read and checked by
  the prom front end when it is built; the executable loads the files it
  carries with the Rust lexer and parser at start, without checking them:
  the runtime it links (`libprom_rt.a`) has no selfhost program, and the
  trees are the same, so each flow finds its compiled code by the same
  fingerprint (`tests/cli.rs` runs both).
- *`prom tokens`, `prom ast` and `prom fmt`.* The first two print the
  Rust lexer's and parser's own formats (spec/tokens.md, spec/ast.md),
  the oracle the tests of the prom lexer and parser compare against;
  `prom fmt` rewrites source text from the Rust lexer's tokens and is not
  a front end. They move to the prom ones, or stay as the oracle, when the
  Rust front end is removed.
- *Types for lowering.* The trees run are the prom parser's, but the
  types lowering needs are still worked out from them by the Rust
  checker, its diagnostics left out (§2.1, as with `--selfhost`
  before). The prom checker gives no types yet: removing the Rust front end
  needs them first. (T56 gives them, §6.56.)

**The run's start.** With `--selfhost`, `prom run` and `prom test` were
1.3 ms slower than with the Rust front end on a small program, where
`prom check` was 0.5 ms slower: the trees the runtime needs were made
each time from what the prom parser read (kept as `Value`s in
`.prom-cache/selfhost/`, made `Value`s again, read back into the Rust
tree), the check gave all of that back, so it could not load what the
cache keeps typed (§6.11), and the project's typed program was read from
its cache only once the check had ended. Built:

1. *The prom parser's trees kept as Rust trees.* After a run that read
   them, the trees of every module, read back into the Rust tree
   (`tree_of`), are kept in one entry of the project's cache for exactly
   those texts in that order (`prom-asts`, `KeptTrees` in
   `src/selfhost.rs`), encoded as the parse cache encodes the Rust
   parser's (`ast_codec`), under a key with the hash of the selfhost
   sources, so a tree there is only ever the prom parser's. The thread
   that loads the project looks for the entry before it hands the project
   over: when it is there, the check is the one of `prom check` (what the
   cache keeps typed, loaded while the project is read, nothing given back
   but the report) and the trees are decoded on the main thread while the
   project is checked. When it is not (a file changed, the first run, or
   no cache), the check gives back what it read, as before, and the entry
   is written. An entry that cannot be decoded (never, but for a damaged
   cache) has the files read again by the prom parser and is written
   again.
2. *The typed program read while the project is checked.* The thread
   that loads the project starts reading the project's typed program from
   its cache once the project is loaded (`load_cached_then`), as the Rust
   front end does (§6.36).

A run of a small program, warm, then ends 0.4 ms after the Rust front end
does, not 1.3 ms (below). `PROM_NATIVE_STATS` on `run`, `test`, `replay`,
`serve` and `build` now leaves out what the front end did
(`NativeStats::since`): it says what it says with the Rust front end, the
selfhost programs' 350 linked flows not counted. `prom check`, which runs
no flow of the program, still counts them.

**Measured** against main (c1c223c), each built from its own sources,
Apple M1 Max (10 cores) at a load of 9 to 11, alternated in a shuffled
order (every command, engine and binary in one shuffle), the projects
copied out of the repository, ms, best / median; `run` is `prom run
bench/programs/fib.prom` with n 10:

| warm, 50 rounds | main | T55 (prom) | over main | T55 `--rust-frontend` |
|---|---|---|---|---|
| `native`: `check examples/shop` | 4.13 / 4.45 | 4.60 / 4.94 | +0.46 / +0.49 | 4.08 / 4.38 |
| `native`: `check examples/` | 4.96 / 5.37 | 5.32 / 5.84 | +0.37 / +0.47 | 4.90 / 5.34 |
| `native`: `run` | 5.13 / 5.49 | 5.25 / 5.83 | +0.12 / +0.34 | 5.17 / 5.43 |
| `native`: `test examples/shop --offline` | 4.75 / 5.10 | 5.11 / 5.62 | +0.36 / +0.52 | 4.69 / 5.06 |
| `vm`: `check examples/shop` | 3.98 / 4.48 | 4.55 / 4.97 | +0.57 / +0.48 | 4.14 / 4.45 |
| `vm`: `check examples/` | 5.02 / 5.34 | 5.48 / 5.81 | +0.46 / +0.47 | 5.05 / 5.37 |
| `vm`: `run` | 4.90 / 5.32 | 5.05 / 5.54 | +0.15 / +0.23 | 4.97 / 5.28 |
| `vm`: `test examples/shop --offline` | 4.68 / 5.08 | 5.07 / 5.56 | +0.39 / +0.48 | 4.68 / 4.97 |

| empty project cache, 40 rounds | main | T55 (prom) | over main |
|---|---|---|---|
| `native`: `check examples/shop` | 4.87 / 5.35 | 5.24 / 5.85 | +0.36 / +0.50 |
| `native`: `check examples/` | 8.72 / 9.27 | 9.73 / 10.21 | +1.01 / +0.94 |
| `native`: `run` | 10.20 / 10.61 | 11.84 / 12.34 | +1.64 / +1.73 |
| `native`: `test examples/shop --offline` | 6.22 / 6.86 | 7.16 / 7.50 | +0.95 / +0.64 |
| `vm`: `check examples/shop` | 5.00 / 5.44 | 5.53 / 5.89 | +0.54 / +0.46 |
| `vm`: `check examples/` | 8.79 / 9.32 | 9.68 / 10.22 | +0.89 / +0.90 |
| `vm`: `run` | 9.17 / 9.71 | 10.80 / 11.45 | +1.63 / +1.74 |
| `vm`: `test examples/shop --offline` | 5.63 / 5.94 | 6.40 / 6.67 | +0.77 / +0.72 |

Earlier builds of this change, measured the same way: before the run's
start was changed, `prom run` was 1.3 ms behind main (5.38 / 5.44 → 6.66
/ 6.86, 8 rounds), and before the front end ran on its own code whatever
the engine, `prom check examples/shop` on `vm` was 4.4 ms behind (4.15 /
4.60 → 8.52 / 9.11, 40 rounds). With `--rust-frontend` every command is
as fast as main.

`scripts/bench.py` (`native` and `vm`, 3 runs, two rounds alternated,
best): every program runs through the prom front end now. On `native`
`startup` 5.0 → 5.3 ms, the 12 programs −2.1% to +2.9% (the front end's
0.3 to 0.6 ms on runs of 20 to 260 ms; `records` +2.9%, `scan` +2.2%,
`choices` −1.8%, `tables` −1.5%); on `vm` `startup` 5.0 → 5.3 ms, the
programs −2.6% to +1.7%. Every checksum the Rust one. The selfhost row
now times the Rust front end with `--rust-frontend` (20.7 ms) against
`prom check --selfhost --no-cache selfhost`, 23.5 ms on `native` and
23.4 on `vm`: on `vm` it now times the linked machine code too
(`PROM_SELFHOST_LINKED=0` times the selfhost programs on the VM).

The editor server (`lsp::tests::recheck_latency_selfhost`, release, per
keystroke, median of 5): a lone file of 2,000 lines 1.9 ms with the Rust
front end, 5.9 ms with the prom one (the first check 8.4 ms);
`selfhost/parser.prom` (3,042 lines) in its project of 8 files 9.6 ms
against 35.7 ms (the first check 43.7 ms). The server checks 80 ms after
the last keystroke, so both are within what a person waits anyway. The
trees of a file being typed, with syntax errors, are the Rust parser's
on every cut tried (996 cuts of `examples/shop/shop.prom` with three
endings; `lsp::tests::half_typed_files_have_the_rust_parsers_trees`
keeps one in five of them), so hover, definitions, symbols and
completion are the same.

**Build.** The binary: 12,513,200 → 12,535,184 bytes (+22 KB).

**Not reached**: within 0.5 ms everywhere. Warm, on `native` and `vm`
alike, the prom front end is 0.12 to 0.57 ms behind at best and 0.23 to
0.52 at the median (§6.54 says what is left of the check). With an empty
project cache it is 0.4 to 1.7 ms behind: the check gives back what it
read, which is kept twice (`Value`s and the trees), and the next run
keeps it typed. In binaries without the linked code the Rust front end
stays the default.

**Tested.** `tests/cli.rs`: every `check`, `run`, `test`, `replay` and
`build` case prints the same bytes on stdout and stderr, with the same
exit code, with the default, `--selfhost`, `--rust-frontend` and
`PROM_FRONTEND=rust`, and with `--selfhost=compare` after its line; which
front end ran is seen in what it keeps in the project's cache, for each
flag, value and engine (`vm`, `vm-dyn` and `tree` included), a flag
winning over the variable, and a value that names no front end said
once; in a binary without the linked code, the Rust one by default. `tests/lsp.rs`: the server publishes
and answers the same for each flag, setting and variable. `tests/serve.rs`:
the flows are listed and answer the same with each. `tests/cache.rs`:
the parse cache and its sweeps with `--rust-frontend`, processes of both
front ends filling one cache at once, the selfhost check the same as the
default and the Rust one, bad entries misses on `vm-dyn` (with
`PROM_SELFHOST_LINKED=0`, so that the entries of `Value`s are tested),
`vm` and `native`, and the trees kept for runs (one entry, used by
the next run, written again when damaged in six ways, a new one after an
edit, every run printing what the Rust front end prints).
`lsp::tests`: half-typed files have the Rust parser's trees. `tests/engines.rs`: `PROM_NATIVE_STATS` counts
the program's flows only. The compare matrix: `check` and `test
--offline` on `selfhost/`, `examples/` and each example, on `native` and
`vm` (linked and with `PROM_SELFHOST_LINKED=0`) and on `vm-dyn`,
`native-dyn` and `tree`, with an empty, a filled and no cache, each the
same bytes and exit code as main's and as `--rust-frontend`, and
`--selfhost=compare` saying `same` (1,848 runs). A build without
`native`: `prom check` keeps the Rust parse cache (the Rust front end),
`PROM_FRONTEND=prom` the prom one's entries. The whole suite through
`scripts/temp-check.sh`; `scripts/native-smoke.sh`; fmt; clippy by
default, without default features, and for the playground; the build
without the `native` feature and the playground's build. No `unsafe`
changed. CI runs the examples with the default front end, and `check
--rust-frontend` and `PROM_FRONTEND=rust test --offline` on each example
and `selfhost/`, next to the `--selfhost=compare` steps it had.

**Version.** A new kind of entry in the project's cache (`prom-asts`);
no format of the others changed (`prom-cache 21`); the image's format is
still 4. The Rust front end and `--rust-frontend` are kept for one
release and removed in the one after it.

### 6.56. The types lowering takes, from the checker written in prom, as built (T56, PROM-136)

Since T55 the front end written in prom reads and checks every program,
but the types lowering needs were still worked out by the Rust checker on
the prom parser's trees (§6.55, *Types for lowering*): the last thing that
kept the Rust front end in use for every run. T56 has the prom checker give
them, and the front end written in prom no longer runs the Rust checker.

**What lowering took from the Rust checker.** Exactly the `Types` of §2.6
that `check::types` records (`src/types.rs`), nothing else; names (record
types, choices, flows, modules) are found by the runtime itself
(`Runtime::type_decl`, `Runtime::module`), not taken from the checker:

1. *The table of types* (`Type`, interned: a `TypeId` is a number). TIR
   names its registers' types by id, the layouts are made per id, and the
   typed program kept in the project's cache (§6.10) writes the table
   whole; so the order the types are met in matters, not only the types.
2. *The type of each expression the checker looked at*, by the address of
   its node: the type it was found to have (`Checker::type_of`); for a
   value written out and checked against a type (a record, a list, an
   answer, a record given for a table), that type (`Checker::note`); for a
   record written without a type and without a contextual one, its
   structural type (§2.3), made of the types of its fields' values.
3. *The answer type of each `ask`* (`Types::ask`).
4. *For each flow*: the declared type of each input, in order, and what it
   gives (`nothing` for a flow without `gives`); and whether the checker
   warned in it of a value that may be missing used unchecked (W0280,
   `Types::is_unsound`), which keeps it on the dynamic side of the typed
   engines and out of inlining (§4.8, §6.6).
5. *The fields of every record type met, and the options (with their
   fields) of every choice with fields met*, for layouts (§3.5, §3.7).
6. From 2 to 4 and the trees, `Types::finish_flow` works out, per flow,
   the join of every variable's values, definite assignment (the reads that
   may find a variable without a value, the variables surely set at each
   `run`, the lists and tables that may have no value where they are
   changed) and fills the holes (§2.6, *Holes*). This is `src/types.rs`
   working on the trees, not the checker: it is kept as it is, and run on
   the prom checker's types the same way.

Lowering reads them as before: the dynamic engines' IR whether both sides
of `+`, `-`, `*` and a comparison are integers, the record type of `x with
...` and quoted text that is an answer (§2.6); TIR the type of every
register, every layout, which records are closed (§6.35), which flows are
put in place, and the bridges.

**What the prom checker gives.** Asked with `project.typing`
(`selfhost/checker.prom`), `check_sources` gives `checked.typing` besides
the report (`typing`): the symbol table's fields of each record type and of
each option of each choice (`symbols.fields`), the options of each choice
and which choices carry fields, and for every flow of every module, in
order, a `typed_flow`: the log the walk of the flow wrote down
(`statements.walk.log`), the types it names, each once (`type_texts`, in
the order the log first names them) and whether W0280 was reported in it.
The log has three integers per entry (`values.logged`): how the value was
typed and the type's place in `type_texts`, then where the value starts and
where it ends in its file, each as `line * 2^24 + column`. "How" is one of
five, and for a value, its kind (`values.kind_code`): a value and the one
inside it may start and end at the same place (`c is not a mark` is a
`not` around a call). The five are the type a value was found to have
(`values.type_of`, now `type_of_here` with the entry written after it, as
`Checker::type_of` wraps `type_of_here`), the type a value written out is
checked against (`values.note`, where `Checker::note` is: a record or a
list checked against its type, quoted text or a name given for an answer,
a record given for a table), the answer of an `ask`, an input of the flow
and what the flow gives. Where the prom checker types a value without going
through `type_of` (a name made in the flow, read directly; `check_expr`
typing a field, an operation or a `run` by its own flow; `check_cond` on an
operation; the base of a field), the entry is written there, so the log
holds what the Rust checker's calls record, in the order it makes them.
Without `typing` nothing is written (`walk.typing` is `no`, one test per
value) and the report is the same, byte for byte.

**Read into `Types`** (`src/prom_types.rs`): the same calls the Rust
checker makes, in the same order: the leaf types typed code always needs
first, then flow by flow the inputs' types, each entry of the log (each
value found among the flow's trees by where it starts and ends and its
kind, in byte offsets, the columns of lines with only ASCII not counted
again; an `ask` by the line of its name), what the flow gives, then
`finish_flow`. A type is interned as `Checker::type_id` interns it: what
it holds first, a record's fields and a choice's options after it, a
record kept before its fields (a field may hold the record again). A type
text is read once per flow (the log names it by number) and once per
project (`by_text`). So the table is the Rust checker's, id for id.

**When the check gives them.** Typing costs the prom checker about 3.4 ms
on the 7,300 lines of `selfhost/` (measured when the log took six integers
a value, before they were packed into three) and reading the log another
4 ms (half of it `finish_flow`, which the Rust path runs too): together
less than the Rust checker's walk, but too much to pay where nothing is
lowered. So the check is asked for them only when the command
may lower the project's flows (`Lowers` in `src/cli/mod.rs`): `run`,
`serve`, `replay` and `build` always, `test` when a file of the project
has a line starting with `test `, `--estimate` never; and on the typed
engines not when the project's typed program is in its cache
(`kept_program_there`; a run that finds it lowers nothing, §6.10). `prom
check` never asks. The log is read only when a flow is first lowered
(`Shapes::give_typing`, read by `Runtime::checked_types`). When the check
gave none and a flow is lowered all the same (a typed program in the cache
found damaged or not the project's, a `test` that runs something the
guess missed), the prom checker is run again on the project, asked for
them (`selfhost::types_again`): slower, never wrong. The Rust checker is
taken only if the prom checker's types cannot be read, which never
happens but for a bug: a debug build (and `PROM_TYPES_STRICT=1`) then
stops and says why.

**Kept as it was.** `--rust-frontend` and `PROM_FRONTEND=rust`: the Rust
checker's types, as before. Binaries without the linked selfhost code and
the playground (whose default is the Rust front end, §6.55), `prom fmt`
(which reads types with the Rust checker to rewrite calls) and the
`--estimate` of an executable made by `prom build` (which has no selfhost
program) still run the Rust checker; so does `build.rs`, which types the
selfhost programs themselves with the Rust front end (`prom-stage0`; no
longer since T57, §6.57).
(T58 moves `prom fmt` and the executables `prom build` makes to the
prom checker, §6.58.)

**Equivalence.** `--selfhost=compare` on `run`, `test`, `replay`, `serve`
and `build` now also compares, for a project without errors, the types of
both checkers (`prom_types::compare`): the type of every value and `ask`,
each flow's inputs, variables, what it gives, the reads that may find no
value and W0280, the two tables id for id with their fields and options,
then the project lowered with each: the dynamic engines' IR (instructions,
constants, what each `with` keeps), the TIR of every flow as the typed
engines make it (`tir_closed_all`, written as `PROM_TIR_DUMP` writes it),
and every field of that TIR as it is (`Debug`, types by id). The line it
prints says so (`..., and lowering the same types and code (N types, F
flows, ... lines of IR and ... of TIR; 0.0xx s)`); a difference names the
first few values, or the first line of IR or TIR, that differ. Run over
every project and program of the repository that has no error
(`selfhost/`, each example, every `.prom` file and project under `tests/`
and `bench/`: 70), with an empty, a filled and no cache, on `native`, `vm`
and the dynamic engines: everything is the same, the tables id for id, the
TIR byte for byte. The prom checker types a value nowhere the Rust checker
does not, and the reverse. Six files of `tests/fixtures/errors/` (no
`prom.toml`, so the whole folder is their project) cannot be lowered with
either checker's types: the TIR verifier stops on a flow `f` there, on main
as here (`prom run tests/fixtures/errors/answer_name.prom --flow shout hi`
crashes on main too); left as it is, not part of T56.

**Measured** against main (42f4171), each built from its own sources,
Apple M1 Max (10 cores) at a load of 9 to 13, alternated in a shuffled
order (every command, engine and binary in one shuffle), the projects
copied out of the repository, ms, best / median; `run` is `prom run
fib.prom --flow main` with n 10. Where nothing is lowered, or the typed
program is read from the cache, neither binary needs types, and the two
are the same within the noise:

| warm, 50 rounds | main | T56 |
|---|---|---|
| `native`: `check examples/shop` | 4.57 / 4.93 | 4.64 / 4.97 |
| `native`: `check examples/` | 5.41 / 5.84 | 5.45 / 5.87 |
| `native`: `run` | 4.72 / 5.26 | 4.79 / 5.28 |
| `native`: `test examples/shop --offline` | 5.07 / 5.54 | 5.03 / 5.61 |
| `vm`: `check examples/shop` | 4.54 / 4.94 | 4.54 / 5.02 |
| `vm`: `check examples/` | 5.44 / 5.79 | 5.43 / 5.84 |
| `vm`: `run` | 4.62 / 5.07 | 4.63 / 5.07 |
| `vm`: `test examples/shop --offline` | 5.03 / 5.45 | 5.13 / 5.47 |

| empty project cache, 40 rounds | main | T56 |
|---|---|---|
| `native`: `check examples/shop` | 5.44 / 5.79 | 5.43 / 5.75 |
| `native`: `check examples/` | 9.61 / 10.09 | 9.74 / 10.19 |
| `native`: `run` | 6.93 / 7.26 | 6.82 / 7.31 |
| `native`: `test examples/shop --offline` | 7.08 / 7.53 | 7.06 / 7.64 |
| `vm`: `check examples/shop` | 5.39 / 5.70 | 5.32 / 5.81 |
| `vm`: `check examples/` | 9.71 / 10.10 | 9.73 / 10.29 |
| `vm`: `run` | 6.15 / 6.66 | 6.23 / 6.62 |
| `vm`: `test examples/shop --offline` | 6.31 / 6.72 | 6.33 / 6.67 |

On these small programs the types cost a fraction of a millisecond either
way, so the run with an empty cache (which lowers, with types from the
Rust checker on main and from the prom checker here) does not move
either. On a large project the difference shows: `prom run
selfhost/lexer.prom --flow tokens_of x` (the 7,300 lines of `selfhost/`
as the user's project), 40 rounds:

| `selfhost/` as a project | main | T56 | over main |
|---|---|---|---|
| `native`, warm | 22.32 / 22.82 | 22.63 / 23.04 | +0.31 / +0.22 |
| `native`, empty cache | 97.22 / 104.65 | 92.90 / 103.02 | −4.32 / −1.63 |
| `vm`, warm | 21.11 / 21.61 | 21.33 / 21.80 | +0.22 / +0.19 |
| `vm`, empty cache | 92.94 / 94.21 | 91.30 / 92.77 | −1.64 / −1.44 |
| `vm-dyn`, warm (types needed every run) | 30.41 / 30.84 | 27.92 / 28.42 | −2.49 / −2.42 |
| `vm-dyn`, empty cache | 69.00 / 69.86 | 67.27 / 67.87 | −1.73 / −1.99 |

Where types are needed, not running the Rust checker is faster: 1.4 to
2.5 ms on this project (the Rust checker's whole walk of the project, less
the prom checker's typing and the reading of its log). Warm on the typed
engines neither needs them; the 0.2 to 0.3 ms there is within the noise of
these rounds. An earlier build that had the check give types for every
`run` and `test` was 8 ms slower on `prom test selfhost --offline` (no
test: main lowers nothing), which is why the check now gives them only
when they may be needed; the same command now takes 30.17 ms at best with
both.

`scripts/bench.py` (`native` and `vm`, 3 runs, two rounds alternated,
best): the same within the noise, every checksum the Rust one; the
programs read their typed program from the cache after the uncounted run,
so need no types; `startup` 5.6 → 5.5 ms on `native`, 5.7 → 5.7 on `vm`;
the programs −0.7% to +0.8%; the selfhost row (`prom check --selfhost
--no-cache selfhost`, which types nothing) 23.9 → 24.0 ms on `native` and
on `vm`.

**Build.** The binary: 12,535,184 → 12,719,856 bytes (+180 KB: the typing
code of the selfhost programs, linked as machine code, and the reading of
it).

**Tested.** `tests/cli.rs`
(`lowering_takes_the_prom_checkers_types`): with `PROM_NO_RUST_CHECKER`,
which makes the Rust checker stop the process when it is asked for a
project's types, `run` and `test` on every engine (`native`, `vm`,
`vm-dyn`, `native-dyn`, `tree`), with an empty, a filled and no project
cache and with the kept typed program damaged (the prom checker run again),
print what `--rust-frontend` prints without it, and `--selfhost=compare`
says the types and code are the same; `--rust-frontend` with it stops. The
whole suite through `scripts/temp-check.sh`, the existing comparisons of
the prom checker's reports with the Rust checker's (byte for byte) included.
The compare matrix: `check` and `test --offline` on `selfhost/`,
`examples/` and each example, on `native`, `vm` and `vm-dyn`, linked and
with `PROM_SELFHOST_LINKED=0`, with an empty, a filled and no cache: the
same bytes and exit code as main's and as `--rust-frontend`, and
`--selfhost=compare` saying `same` (1,122 runs; the 60 `test --selfhost=compare` of a project without errors also comparing the types and code made with them). `scripts/native-smoke.sh`;
fmt; clippy by default and without default features; the build without the
`native` feature and the playground's build. No `unsafe` changed.

**Version.** No format of the cache changed (`prom-cache 21`), the image's
format is still 4; the selfhost programs' sources changed, so their entries
in the caches are made again once. `--rust-frontend` stays for this release
and goes with the Rust front end (PROM-123).

### 6.57. The selfhost programs compiled by themselves, from a seed, as built (T57, PROM-138)

Since T50 `build.rs` compiles the selfhost programs and links them into
prom (§6.50), but it read and typed them with the Rust lexer, parser and
checker (`prom-stage0` built `src/` for the building machine and ran the
Rust front end on `selfhost/*.prom`). Since T56 nothing at run time needs
the Rust checker's types (§6.56); building prom was the last thing that
could not do without the Rust front end, and so the thing that kept it from
being deleted (PROM-123). T57 builds prom without it: the selfhost programs
are compiled by themselves, starting from a seed kept in the repository.

**The seed.** `stage0/seed/selfhost.seed` is the selfhost project as some
earlier build read it: for each file of `selfhost/` the build links (those
of `SOURCES` in `src/selfhost.rs`, `prom.toml` first), its path, its text and
its tree as the prom parser gave it, then what the prom checker gave of the
types lowering takes for that project (`checked.typing`, §6.56). It is the
front end's output, not compiled code: the trees in the encoding of the
parse cache (`ast_codec`, spans without their file), the typing in the
encoding of the selfhost cache (`value_codec`), the whole after a magic text
and a format number (`SEED_FORMAT` 1) and before a checksum (`bytes::sum`,
eight bytes, least significant first). Every number is LEB128 and every text
UTF-8, so the seed is the same bytes on every machine, whatever its byte
order or pointer width. 1,542,806 bytes (465 KB of it the sources' texts;
543 KB compressed as git stores it); `.gitattributes` keeps it from line-end
conversion.

Why the front end's output and not the typed program (TIR) or machine code:
lowering, TIR, the typed VM, the layouts and the image change with almost
every ticket (82 commits touched `src/runtime/tir` and `tvm` since
September), and a seed of TIR would have to be made again, by a build that
could still read the old one, each time; the trees and the typing log change
only with the language or the checker's log (`ast.rs` and `ast_codec` 14
times, the last on December 4). A seed of trees and types is lowered by the
lowering of the build that reads it, so any change to the engines, the
lowering or the image needs nothing of the seed.

**How prom is built** (`build.rs`, `selfhost::linking::build`):

1. the seed is read and checked (magic, format, checksum); its files become
   a project in memory with the trees the seed holds (no file is parsed),
   and its typing is read into `Types` (`prom_types::types`, §6.56) and kept
   as the types it lowers with;
2. these are made the selfhost programs that run in the build script
   (`selfhost()` in `prom-stage0` gives them, `linking::seeded`), on the
   typed VM (the dynamic one on a building machine that is not 64-bit
   little-endian, until it went: the typed VM there too since §6.74),
   each flow lowered when first run;
3. stage 1: they read the selfhost sources as they are now
   (`linking::read_sources`): the project of `SOURCES` is loaded without
   reading its files (`ParseCache::unread`), and one run of
   `checker.check_sources`, asked for the typing, gives the report, the prom
   parser's read of every file and the typing, as `prom run` does (§6.55,
   §6.56); a report with an error stops the build, the problems listed;
4. the trees read back into Rust trees (`ast_read`, as for every project
   since §6.55) and the typing read into `Types` make the project that is
   lowered, verified and compiled as before (`build_linked`, §6.50); the
   trees of the whole project (`selfhost.ast`), the declarations and names
   of the image are made from these trees, not by parsing;
5. what stage 1 read is written as a seed (`selfhost.seed` in `OUT_DIR`):
   the seed of the sources as they are now.

Nothing of the Rust lexer, parser or checker runs. `prom-stage0` is built
with `cfg(prom_stage0)` (its own `build.rs` sets it), and there the entry
points of the Rust lexer (`lexer::lex`), the parser (`parser::parse` and
`parse_lenient`) and the checker (`check::check` and `check::types`) panic
(`not_while_building`): a build that passes did not use them. (A build
script made to call `cache::parse` stops with "the Rust lexer ran while
prom was being built".) The Rust sources are still compiled into
`prom-stage0`, as all of `src/` is, and a few helpers of theirs are used
(`lexer::unicode_escape` by `ast_read`); PROM-123 moves those when it
deletes the rest.

**The output is main's, byte for byte.** Built from the seed, the trees
(`selfhost.ast`), the image (`selfhost.image`, the program and the
declarations) and the machine code (`selfhost.code`) are the same bytes as
those main's `build.rs` makes with the Rust front end, on aarch64 macOS in
release builds: the prom parser's trees are the Rust parser's, span for
span, and the prom checker's types the Rust checker's, id for id (§6.55,
§6.56). So prom's behaviour cannot have changed, and the compare matrix
says so (below).

**The fixed point.** The seed's programs may be older than the sources
(the seed is not refreshed with every change to `selfhost/`); what they read
of the sources is lowered into prom. With `PROM_SEED_CHECK=1`, `build.rs`
goes on: what stage 1 read is made a seed and run (stage 2) on the same
sources, and the build stops unless stage 2 reads them the same as stage 1,
byte for byte. A compiler compiled by an older one, then by itself, must
compile itself the same. Checked:

- in CI (`test` job): `scripts/refresh-seed.sh --check`, which builds with
  `PROM_SEED_CHECK=1` and says whether the seed in the repository is up to
  date (an old seed is not an error);
- in every `cargo test`, on every CI target (`native` jobs: macOS arm64,
  Linux glibc arm64, musl x86-64 and arm64, Windows):
  `selfhost::tests::the_seed_is_a_fixed_point` has the selfhost programs
  linked into the test binary, compiled from what stage 1 read and run as
  machine code for the target, read their sources again: the same bytes as
  the seed `build.rs` wrote (stage 2 on the target's own code), which the
  next build reads; a seed with a byte changed, or cut, is refused.

**Refreshing the seed.** `scripts/refresh-seed.sh` builds prom with the
fixed point checked and copies what was read to `stage0/seed/selfhost.seed`
(`PROM_SEED_OUT`); `--check` only says whether it would change. `PROM_SEED`
names another seed to build from. The seed need not follow every change to
`selfhost/`: any seed that can read and check the current sources builds
the same prom (tested: a flow added to `lexer.prom`, the old seed built
it, the fixed point reached; refreshed, the seed was up to date). It must be
refreshed in the same change as anything the seed can no longer compile.
What it cannot compile:

- *syntax or checks the seed's front end does not have*, used in
  `selfhost/`: land the change to the front end first without using it in
  `selfhost/`, refresh the seed, then use it (two changes, or two commits
  of one pull request);
- *a change to the seed's encodings* (`ast.rs` with `ast_codec`, the
  typing log with `prom_types`, `value_codec`, `SEED_FORMAT`): keep reading
  the old form while the seed is refreshed with the new one, then drop it;
- *a built-in or library flow removed or changed in meaning* that the
  seed's selfhost programs call: the same two steps.

The first seed was made by a build script changed for the purpose and not
kept: given no seed, it ran the selfhost programs as the Rust front end
compiled them, and wrote what they read. Its output, a build from it and
main's are the same bytes (above).

**Measured** against main (586469a), Apple M1 Max (10 cores), a machine
loaded by other builds (load 15 to 30), each build in a target folder of
its own, main and T57 alternated, two rounds, s:

| `cargo build --release -p prom` | main | T57 |
|---|---|---|
| clean, round 1 | 124.3 | 127.2 |
| clean, round 2 | 137.1 | 128.0 |
| after touching `src/lib.rs`, round 1 | 90.1 | 89.6 |
| after touching `src/lib.rs`, round 2 | 112.5 | 89.4 |

The same within the noise of a loaded machine (round 2 of main ran at a
load of 30).

The build script reads the selfhost sources twice where it read them once
(the seed's project decoded and lowered, then the prom front end run on the
typed VM, built at the build script's `opt-level` 0): stage 1 takes 0.71 to
0.77 s in a release build and 1.0 s in a debug one, the fixed point as much
again when asked for. The binary: 12,721,152 → 12,718,688 bytes (−2.4 KB: the build's own
code, which prom does not run, changed; what is linked of the selfhost
programs is the same bytes).

Startup, the two release binaries alternated, 40 rounds after two not
counted, ms, best / median:

| | main | T57 |
|---|---|---|
| `prom --version` | 3.83 / 4.06 | 3.77 / 4.06 |
| `check examples/shop`, `native`, warm | 4.44 / 4.93 | 4.58 / 4.88 |
| `check examples/shop`, `vm`, warm | 4.68 / 4.97 | 4.63 / 4.97 |
| `test examples/shop --offline`, `native`, warm | 5.10 / 5.60 | 5.18 / 5.55 |

**Compared.** `check` and `test --offline` on `selfhost/`, `examples/` and
each example, `native` and `vm`, linked and with `PROM_SELFHOST_LINKED=0`,
with an empty, a filled and no project and user cache, each binary on its
own copy of the programs: the same bytes on stdout and stderr and the same
exit code as main's (264 runs each).

**Tested.** `selfhost::tests::the_seed_is_a_fixed_point`; the build with
the guard (every build of this change); the guard shown to stop a build
script that calls the Rust lexer; a stale seed building changed sources and
refreshed; the whole suite through `scripts/temp-check.sh`;
`scripts/native-smoke.sh`; fmt; clippy by default, without default
features and for the playground; the build without `native` and the
playground's build. No `unsafe` changed.

**Targets.** The build script runs on the building machine, so a cross
build (`x86_64-apple-darwin` on arm64, the musl builds) runs the seed there
and gives every target the same trees and types; what is target-specific
(the program's layouts and the machine code) is made as before. A target
that is not 64-bit little-endian still gets the trees (nothing linked, as
before); a building machine that is not would run the seed on the dynamic
VM (no such machine builds prom; not tried; since §6.74 on the typed VM,
which lays values out for the machine it runs on). The playground
(`wasm32-unknown-unknown`) runs no seed and links nothing, as before; what a
seed holds (the prom checker's typing of the selfhost programs beside their
trees) is what it would need to lower them without the Rust checker.

**Version.** No format of the cache changed (`prom-cache 21`), the image's
format is still 4. The seed's format is 1.

### 6.58. `prom fmt` and the executables `prom build` makes, off the Rust checker, as built (T58, PROM-139)

Since T56 (§6.56) the front end written in prom reads, checks and types
every program a command runs, but four paths still ran the Rust front end,
and so kept it from being removed (PROM-123): `prom fmt`, the executables
`prom build` makes, binaries without the selfhost programs' machine code,
and the browser playground. `prom tokens` and `prom ast` print the Rust
lexer's and parser's formats. T58 moves the first two to the checker
written in prom, measures the third and leaves it, and says what the last
ones need and when.

**`prom fmt`.** Pass 2 (§ the top of `src/fmt.rs`) needs the type of a
value in two places only: `part` (`items a to b of l` on a list,
`characters a to b of t` on text) and `l[i]` (`item i of l` on a list; a
table's key keeps its symbols). It took them from the Rust checker
(`check::types`) on the whole project. It now takes them from the checker
written in prom (`selfhost::types_of`): the project, as pass 1 left it,
checked with `project.typing` (§6.56), the log read into `Types` on the
project's trees by `prom_types::types`. The trees are the Rust parser's,
which are the prom parser's span for span (`tests/selfhost_tree.rs`); a
file with syntax errors may have other trees, and when the log cannot be
read on them the pass has no types, as `prom fmt -` had before. What the
prom parser reads of each file is kept in the project's cache, as for
`prom check`. The types are worked out the first time a value's type is
asked for: most projects have no `part` and no brackets left, and pay
nothing. `prom fmt -` (stdin, for editors) had no types at all, so it
wrote `characters` for `part` on a list and left `l[i]` as it was; it now
checks the text as a project of its own and has them, so it writes what
`prom fmt` writes for the same file in a project (on the four files of
`selfhost/` that have `part` or brackets on lists, the same bytes, even
though their other modules are missing). `--rust-frontend` and
`PROM_FRONTEND=rust` take the Rust checker's types, for one release.

**Executables made by `prom build`.** An executable carried the files of
its project and, at every start, read them with the Rust lexer and
parser, and the first flow lowered (every run: the compiled code is found
by the fingerprint of the flow's IR or TIR, §6.2.1) ran the whole Rust
checker for the types; `--estimate` ran it again for the calls. `prom
build` now carries what the front end written in prom made of the project
when it read it (`Checked` in `src/cli/built.rs`, the program's format
`prom-program 2`):

1. the tree of each module, encoded as the parse cache encodes trees
   (`ast_codec`), decoded at start (`project::from_memory_with_entry_trees`)
   instead of parsed;
2. the flows each flow runs, by module and name, as the prom checker found
   them (`calls_of`): what `--estimate` follows;
3. what the prom checker gave of the types lowering takes
   (`checked.typing`, encoded as the cache encodes values): read into
   `Types` when a flow is first lowered (`prom_types::carried`), as `prom
   run` reads it. The build asks the check for it always (`Lowers::Carried`),
   even when the project's typed program is in its cache.

So an executable neither parses nor checks: the Rust checker is not
reached (`PROM_NO_RUST_CHECKER` now stops the process when the Rust checker
is asked for anything, not only for types). The log cannot fail to be read
but for a bug: a debug build (and `PROM_TYPES_STRICT=1`) then stops, a
release build takes the Rust checker's types. An executable built with
`--rust-frontend` carries none of this and starts as before.
`--selfhost=compare` now leaves the prom checker's log with the project
after comparing, so `prom build --selfhost=compare` carries it too.

**Measured** against main (586469a), each built from its own sources
(release, `libprom_rt.a` of each), Apple M1 Max (10 cores) at a load of 15
to 20 (other work on the machine), every case of both binaries in one
shuffled order per round, 40 rounds, ms, best / median. `fmt --check` on
copies of `examples/` and `selfhost/`; `fib` is `bench/programs/fib.prom`
built with `--flow main`, run with n 10; `shop --estimate` is
`examples/shop` built and asked `--estimate`; `lexer` is
`selfhost/lexer.prom` built with `--flow tokens_of` (the 7,300 lines of
`selfhost/` as the executable's project), run on one line. Every output
the same bytes as main's:

| 40 rounds | main | T58 | over main |
|---|---|---|---|
| `fmt --check examples/` | 8.53 / 9.81 | 8.45 / 10.02 | −0.08 / +0.21 |
| `fmt --check selfhost/` | 101.63 / 105.45 | 113.61 / 127.57 | +11.98 / +22.11 |
| executable `fib`, run | 4.47 / 5.34 | 4.29 / 5.36 | −0.18 / +0.02 |
| executable `shop`, `--estimate` | 4.27 / 5.15 | 4.15 / 5.63 | −0.11 / +0.48 |
| executable `lexer` (`selfhost/` as its project), run | 45.75 / 53.21 | 40.30 / 47.96 | −5.45 / −5.24 |

`prom fmt` on `examples/` needs no types (no `part`, no brackets left):
the same as main. On `selfhost/`, which has both, the prom checker's check
and typing, from the cache, and the reading of its log cost about 13 ms
more than the Rust checker's walk did (on a 100 ms command run once, by
hand). An earlier build that worked the types out for every project, and
without the cache, was 2.1 to 2.6 ms slower on `examples/` and 18.6 on
`selfhost/`. The executables start as fast or faster: decoding the trees
costs less than parsing them, and reading the log less than the Rust
checker's walk (5 ms on `selfhost/`). An executable is larger by what it
carries: `fib` +18 KB (11,855,448 → 11,873,736 bytes), `lexer` +1.1 MB
(13,768,168 → 14,909,240; the log of 7,300 lines is most of it).

**Binaries without the selfhost programs' machine code: not switched.**
Their typed program (TIR) is linked already (`build.rs` links it for
every 64-bit little-endian target, `native` or not, §6.50), so the front
end written in prom runs there on the typed VM, with `PROM_FRONTEND=prom`.
Measured with main built without the `native` feature, the same machine
and order, 40 rounds:

| 40 rounds, no `native` | Rust front end (the default) | prom front end on the typed VM | over |
|---|---|---|---|
| `check examples/shop` | 4.38 / 4.78 | 9.33 / 9.85 | +4.96 / +5.06 |
| `check examples/` | 5.22 / 5.76 | 9.57 / 10.72 | +4.34 / +4.96 |
| `check selfhost/` | 15.63 / 15.98 | 32.10 / 33.26 | +16.48 / +17.28 |
| `check selfhost/ --no-cache` | 20.29 / 20.94 | 71.79 / 73.30 | +51.50 / +52.36 |
| `test examples/shop --offline` | 5.11 / 5.41 | 9.68 / 10.42 | +4.57 / +5.01 |

(the same machine at a load of 15 to 20; each output the same bytes with
either front end).

The selfhost programs' flows are read from the image in microseconds
(`PROM_TYPED_STATS`: 358 flows in 4 µs); the time is the checker's run on
the VM, which is several times slower than on its machine code. That is
too much to make the default: the Rust front end stays the default of such
a binary until PROM-123, with `PROM_FRONTEND=prom` choosing the other, the
same output. When the Rust front end is removed these binaries must take
the cost, or have machine code: the release binaries all have it, and a
build from source without `native` is the only case left (Cranelift builds
for every 64-bit target prom is released for).

**The browser playground: not switched, planned after PROM-138.** It
cannot run the front end written in prom yet:

- the typed program linked into prom lays values out as a 64-bit machine
  does (`typed::mem::image` writes the size of a pointer into every
  fingerprint), so `build.rs` links none for `wasm32`;
- without it, the selfhost programs are made from their trees when they
  first run, and lowering them takes types, from the Rust checker: in a
  binary without `native`, with `PROM_NO_RUST_CHECKER`, every engine stops
  there (`vm` with `PROM_SELFHOST_LINKED=0`, `vm-dyn`, `tree`); natively
  that lowering alone takes about 40 ms of a `prom check examples/shop`,
  and the whole of `selfhost/` checked on `tree` 1.2 s;
- `src/selfhost.rs` is not built for WebAssembly: it runs the selfhost
  programs on a thread with 512 MB of stack, and the playground has one
  thread and stops flows at 250 levels (§6.55).

The plan, once `build.rs` no longer needs the Rust front end (PROM-138):
`build.rs` writes, besides the trees, what the prom checker gives of the
selfhost programs' own types (`checked.typing` of `selfhost/`), and the
playground lowers them from their trees with those (`prom_types`), once,
when it loads (natively about 40 ms; to be measured in a browser, with
the download it adds); `selfhost.rs` gets a path without threads; and the
depth is dealt with by running the selfhost programs in a Web Worker
built with a larger stack (`-zstack-size`, as `playground/build.rs` does
for the main module) or by making their deepest recursion (nested values
in the parser, the checker's walk of them) a loop, then
`playground/test-depth.sh` measuring how deep a browser goes. Until then
the playground calls the Rust checker as a library. (Done in T59, otherwise
than planned in places: §6.59.)

**`prom tokens` and `prom ast`: kept.** They print the formats of
`spec/tokens.md` and `spec/ast.md` from the Rust lexer and parser, the
reference the prom lexer and parser are compared with (`tests/selfhost.rs`,
`tests/selfhost_parser.rs`, `tests/selfhost_tree.rs`, through the library
as well as the commands). Printing them from the prom lexer and parser now
would make the commands and their oracle one program. They stay as they
are until PROM-123, which first writes the reference output of every
`.prom` file of the repository as fixtures (as `tests/fixtures/ast/` does
for one), then prints from the prom ones and compares with the fixtures.

**Tested.** `tests/cli.rs`: `fmt_takes_the_prom_checkers_types` (`part`
and `l[i]` on a list and on text, on stdin, a file and a folder, with
`PROM_NO_RUST_CHECKER`, the same as with `--rust-frontend`, which stops
with it); `build_with_the_front_end_written_in_prom` (the executable built
by each front end prints the same, `--estimate` as `prom run --estimate`
says, the ones built by the prom front end run with
`PROM_NO_RUST_CHECKER`); `tests/engines.rs`
`built_executables_agree_with_prom_run` runs every executable (each test
of each example and fixture, from the dynamic and the typed IR) with
`PROM_NO_RUST_CHECKER` and `PROM_TYPES_STRICT`. `prom fmt` against main's
on every folder of `examples/`, `tests/fixtures/` and `selfhost/` and
every `.prom` file under `examples/`, `tests/fixtures/` and `bench/`, with
and without `--check` (318 runs; the errors fixtures included): the same
output, messages and rewritten files, by default and with
`--rust-frontend`; `prom fmt -` on the 158 `.prom` files of the
repository: the same but for the four files above. The whole suite
through `scripts/temp-check.sh`; `scripts/native-smoke.sh`; fmt; clippy by
default, without default features and for the playground; the build
without `native` and the playground's build. No `unsafe` changed.

**Version.** The format of the program an executable carries is `prom-program
2` (only the runtime of the same build reads it, which `prom_rt_abi_*`
and the build checks ensure); no format of the cache changed (`prom-cache
21`), the image's is still 4. `prom fmt` now writes `.prom-cache/` in the
project it rewrites when it needs types, as `prom check` does.

### 6.59. The browser playground on the front end written in prom, as built (T59, PROM-141)

Since T58 the browser playground (`playground/`, `wasm32-unknown-unknown`)
was the last place where programs were read and checked by the Rust lexer,
parser and checker only (§6.58). T59 moves it: Check, Test, Run, the list
of flows and the editor's colors all go through the lexer, parser and
checker written in prom, as `prom` does, and the Rust lexer, parser and
checker stop the module if they are ever reached.

**What the module carries.** `build.rs` runs the seed for WebAssembly as
for any other target (stage 1, §6.57: the seed's selfhost programs read the
selfhost sources as they are now) and writes what was read as a seed,
`selfhost.seed` in `OUT_DIR`: the trees of the selfhost sources and the
prom checker's typing for them (1,542,806 bytes; the same bytes as
`stage0/seed/selfhost.seed` while that is up to date). `src/selfhost.rs`
includes it in a WebAssembly build only (`SEED`); a native build includes
nothing of it. No typed program and no machine code are carried: both lay
values out as a 64-bit machine does (§6.58). The texts of the selfhost
sources stay in the seed: lowering reads them (the line of a `repeat while`
is worked out when the loop is lowered), so a seed without them would stop
there.

Why trees and types rather than the lowered program (TIR) in a form for
any target: the typed program's layouts, the TIR and the image change with
almost every ticket (§6.57) and would need a 32-bit form of their own,
while the trees and the typing log are what `build.rs` already makes, the
same bytes on every machine; and the engine the selfhost programs run on
in the browser (below) makes its own IR from the trees, in milliseconds.

**How they run.** The first call that needs them reads the seed
(`linking::Seed::read`, magic, format and checksum checked) and makes the
selfhost project from it (`Seed::selfhost`, which the build script's
`run_seed` now uses too): the files with their decoded trees, the typing
read into `Types` (`prom_types::types`) and kept as the types lowering
takes. Each flow is lowered when it first runs. They run on the typed VM
whatever engine runs the program they read (`selfhost::engine`).

Until PROM-143 they ran on the dynamic VM (`vm-dyn`): the typed VM gave
wrong results for the prom checker in WebAssembly (on
`examples/email-triage` every option of `answer is one of ...` got E0207,
"`urgent` and `` both become `urgent` without accents", because `seen[s]`
on a table of text without `s` gave an empty text instead of `missing`;
18 of 161 files differed). The cause was the typed VM's words on 32-bit
targets, which also gave users' programs wrong answers (§3.1); with it
fixed, the playground on the typed VM gives the same document and the
same colors as on the dynamic VM for all 161 `.prom` files of the
repository, and the dynamic VM is no longer needed there. The typed VM
starts later (its TIR, ownership and checks are made for each flow the
first time it runs: the first Check about 250 to 680 ms in Node on a busy
machine, against 65 to 105 for the dynamic VM) but is faster after: each
Check of the picker's examples 0.4 to 1.3 ms (0.8 to 3.3), colors 0.2 to
1.2 ms (0.3 to 1.3), and the prom lexer no longer takes more than linear
time on long files (colors of `selfhost/checker.prom` 13 to 44 ms against
129 to 603, of `selfhost/values.prom` 18 to 50 against 308 to 1,066).

**A file and its documents, checked** (`selfhost::load_memory`, used by
every function of the playground): the project is made in memory with
`ParseCache::unread` (no file is parsed), the problems found loading it
(file names, `prom.toml`) are given to the prom checker as `earlier`, and
one run of `checker.check_sources` gives the document of `prom check
--json`, what the prom parser read of each module and the typing, as
`Session::check_reading` does with its reads given back, without a cache,
a session or a thread. The trees are read back into Rust trees
(`ast_read`) and the types lowering takes are the prom checker's
(`Shapes::type_with`, `give_typing`), as for `load_typed_then`. The files
the checker looks for `knowledge` documents in are the project's own, those
in memory, not the folder the playground runs in. The playground shows the
document's diagnostics (`selfhost::diagnostics`) as before; the summary of
flows comes from the document's modules. Where there are threads (the
playground's own tests), the run starts one with a large stack, as every
run does (`Runtime::run`).

**Colors** (`selfhost::tokens`): the prom lexer's `tokens_of`, each token
placed in the text by `ast_read::spanned`, the ends measured as `ast_read`
measures them to read trees (span for span the Rust lexer's, §6.55).
`playground/src/highlight.rs` works on those (a keyword or name by its
text, a symbol by its characters) with the same rules as before.

**Depth.** In WebAssembly a program's flows stop at 250 levels (§6.55). The
prom checker takes about five levels for each block or bracket nested in
the program it reads, so at 250 it stopped at about 50 nested `if` blocks.
A run now has its own limit (`Runtime::max_depth`, WebAssembly only, read
by every engine but native code, which is not built there), and the
selfhost programs' runs get 1000 levels
(`SELFHOST_MAX_DEPTH`), the limit of every run outside the browser: a
program is too deeply nested for the prom checker in the browser where it
is for `prom check` (197 nested `if` blocks are checked, 198 give "the
checker written in prom failed: flows ran each other more than 1000 levels
deep"; 246 nested brackets and 196 nested lists are checked, one more is
too deep; for `1 + 1 + ...` the playground stops one term earlier than
`prom check`, at 332 terms). Measured in Chrome 159 with a build without
limits, the prom checker reads 2,284 nested `if` blocks before the stack
runs out on the dynamic VM, more than ten times what it is let go to, and
961 on the typed VM (PROM-143), more than four times. `playground/test-depth.sh`
checks the 197 and 198 blocks in the build as deployed and that a build
without limits reads at least twice 197. Before T59 the Rust parser read
programs nested 400 deep in the playground; such programs now get the
error `prom check` gives.

**The guard.** In a WebAssembly build the Rust lexer (`lexer::lex`), parser
(`parser::parse`, `parse_lenient`) and checker (`check::check`,
`check::types`) panic (`not_in_the_browser`, as `not_while_building` does
in `prom-stage0`, §6.57); the playground shows a panic as "the playground
crashed" with its message. A project whose check gave no typing (one with
errors, never run) gets no types in the browser rather than the Rust
checker's. Nothing the comparisons below ran stopped there.

**Compared**, the playground built by `playground/build.sh` before and after
T59, in Node:

- the nine examples of the page's picker: Check, Test and the list of flows
  the same bytes as before;
- the 150 `.prom` files of `tests/fixtures/`, `examples/`, `bench/` and
  `selfhost/samples/`, each alone as the playground takes one: Check and
  Test the same bytes as before except for five files with errors where two
  diagnostics at the same place now come in another order, the order of
  `prom check` (`check_json::sort`: by code, then end, then message, where
  the playground kept the Rust checker's); against `prom check --json` on
  each file alone, the diagnostics (severity, code, range, message, order)
  are the same on all 150 (before T59: on 145);
- colors: the ranges `tokens()` gives the same on the 161 `.prom` files of
  the repository and the 40 code blocks of the website.

**Measured**, the module as `playground/build.sh` makes it (`wasm-opt -Oz`),
before and after:

| | before | T59 |
|---|---|---|
| `prom_playground_bg.wasm` | 1,585,649 bytes | 3,045,579 bytes |
| gzip -9 | 660,436 | 1,167,427 |
| brotli -q 11 | 525,027 | 915,025 |

The seed is most of what was added (542,014 bytes of it with gzip); the
Rust lexer, parser and checker are still in the module, behind the guard,
until PROM-123 removes them.

Times on an Apple M1 Max, ms. In Node 22 (`initSync`, the module from
disk): instantiating 2.9 (3.2 before); the first Check, which loads the
selfhost programs, 63 to 66 (7.3 before, the first call of any kind); then,
the median of 20 Checks of each example, 0.8 to 2.7 (0.07 to 0.37 before);
Test 1.0 to 4.0 after the first (0.3 to 3.5). In Chrome 159 (headless, the
module from a local server, three rounds): fetching, compiling and
instantiating 12 to 14 (9 to 24 before); the first call (colors, which loads
the selfhost programs) 18 to 43, the first Check after it 11 to 21; the
median of 15 calls on each example: Check 0.7 to 2.2 (0.0 to 0.2 before),
colors 0.3 to 0.9 (0.0 to 0.1), Test 0.7 to 2.6 (0.1 to 0.5).

The page colors the file at each change: under a millisecond for the
picker's examples, but the prom lexer on the dynamic VM took more than
linear time on long files (`selfhost/checker.prom`, 72 KB, 126 ms;
`selfhost/values.prom`, 92 KB, 280 ms in Node; 2.7 and 3.8 before), so a
very long file pasted into the editor made typing slow. On the typed VM
(PROM-143) they take 13 to 50 ms.

**Shared code changed.** `src/runtime.rs`: the methods of `Shapes` that keep
and take the prom checker's typing (`set_checked`, `clear_types`,
`give_typing`, `take_typing`, `type_with`) are built for WebAssembly too;
`Runtime::max_depth` (WebAssembly only) and the dynamic engines' depth
checks in `src/runtime/vm.rs` read it (the typed VM's too since PROM-143,
`Code::start` and `Code::entry` taking the limit). `tir::walk_stmts` and
`cache::value_codec` are built for WebAssembly (`prom_types` and the seed
need them); `prom_types::compare` is not. `src/ast_read.rs`: `spanned`.
`src/lexer.rs`, `src/parser.rs`, `src/check.rs`: the guard. `src/lib.rs`:
`selfhost` and `prom_types` built for WebAssembly, `not_in_the_browser`.
`src/selfhost.rs`: what needs threads, files, caches or the linked image is
left out of a WebAssembly build; `Seed` is built for it.

**Tested.** The playground's tests (natively, through `load_memory` and
`tokens`, on the selfhost programs' linked machine code; with
`PROM_SELFHOST_LINKED=0 PROM_ENGINE=vm` on the typed VM);
`playground/test-depth.sh` in Chrome; the comparisons above; clippy for the
playground's WebAssembly build; the whole suite through
`scripts/temp-check.sh`; `scripts/refresh-seed.sh --check`;
`scripts/native-smoke.sh`; fmt; clippy by default and without default
features. No `unsafe` changed.

**Version.** No format changed: the seed is format 1, the cache
`prom-cache 21`, the image 4.
### 6.60. Ready to delete the Rust front end, as built (T60, PROM-142)

Since T57 building prom does not use the Rust lexer, parser and checker
(`src/lexer.rs`, `src/parser.rs`, `src/check.rs`), and since T56 and T58
the default path of every command that runs or builds a program does not
either. T60 makes their deletion (PROM-123) mechanical: whatever else used
them uses the front end written in prom, the helpers others took from them
are moved out, the tests no longer take them as the reference, and what is
left is listed below, each use with why it is there.

**`prom tokens` and `prom ast` print from the lexer and parser written in
prom.** First, what the Rust lexer and parser printed for every `.prom`
file of the repository (161 files under `bench/`, `editors/`, `examples/`,
`selfhost/` and `tests/fixtures/`; 23 of them with errors) was kept in
`tests/fixtures/golden/`: `index.txt` has, for each file and each command,
the exit code and an FNV-1a hash (128 bits) of stdout and of stderr, and
every output of 32 KB or less is kept whole next to it (`<path>.tokens`,
`<path>.ast`, `<path>.<command>.stderr`; 117 trees, 126 token lists and
37 outputs on stderr: 2.0 MB, 236 KB compressed). The outputs of the 41 longest files
(`selfhost/`, the large fixtures of `tests/fixtures/offline/`) are kept as
hashes only: whole, they are 22 MB, six times the repository. Then:

- `prom tokens` prints the tokens `lexer.lexed_of` gives, each record of
  `kind`, `text`, `line` and `col` written as `tokens.rs` writes a Rust
  token (`tokens::json_lines_of`), and its problems as diagnostics
  (`selfhost::problems`: a code that starts with `W` is a warning, as the
  checker says);
- `prom ast` reads the file with `parser.read_of`, reads its tree back into
  the Rust tree (`ast_read`, as every run does since §6.55) and its tokens
  into Rust tokens (`ast_read::tokens`: each ends where the Rust lexer ends
  it), and prints them with `ast_dump`, the printer of the format, so the
  output is the same bytes by construction wherever the tree read back is
  the Rust parser's.

`tests/golden.rs` runs both commands on every `.prom` file of the
repository and compares exit code, stdout and stderr with the index (and
shows the first line that differs, when the output is kept whole); it
fails when a `.prom` file is added, changed or removed without the index
being written again (`PROM_BLESS=1 cargo test --test golden` writes it from
what the commands print). All 322 runs give the same bytes. One file did
not at first: `editors/vscode/tests/structure.prom` (the grammar's sample,
which no test of the prom parser read) has a text that runs past the end of
its line after a `\` (an error, E0007, then E0006 on the next line); the
prom parser ended that text on its first line, and `ast_read` found no
token ending there. `token_end` in `selfhost/parser.prom` now goes on to
the next line after a `\` that ends a line, as the lexer does. Only trees of
files with that error change; the seed still builds the sources (it need
not be refreshed, §6.57). `--rust-frontend` and `PROM_FRONTEND=rust` print
the Rust lexer's and parser's output, for one release.

**The helpers others took from the Rust front end, moved.**

- `src/token.rs` (new): `Tok`, `Token`, `Kw` (`Kw::from_str` now
  `pub(crate)`), `is_keyword`, `punct`, `symbol` (new: the token a symbol is
  written as), `unicode_escape` (used by `ast_read`) and `is_plain_name`
  (new). `lexer.rs` re-exports them (`pub use`), so `prom::lexer::Tok`
  still names them; `tokens.rs`, `ast_dump.rs`, `ast_read.rs` and `fmt.rs`
  take them from `token`.
- `src/words.rs` (new): `BUILTIN_PHRASES`, `builtin_phrase` and
  `continues_a_value`, from `parser.rs` (which re-exports them), used by
  `fmt.rs`.
- `ast::label_text` (how a choice's answer is written in messages and by
  the editor server's hover and completion) lexed the label with the Rust
  lexer to tell `spam` from `"needs reply"`; it now asks
  `token::is_plain_name` (a letter or `_`, then letters, digits, `_` and
  combining marks, in NFC, not a keyword), which says what the lexer says
  (`lexer::tests::plain_names_are_what_the_lexer_reads_as_one_name`, on
  names, keywords, spaces, digits first, NFD, byte order marks and others).
- `check_json` keeps what every checker's document needs (`sort`,
  `diagnostic_json`, `write_document`); `Report`, `run`, `run_cached`,
  `run_cached_then`, `json` and `in_focus` are the Rust checker's report
  and go with it (below).

**Every runtime fallback to the Rust parser or checker, removed.**

1. *Reading a file* (`cache::parse`, what `project::load`, `from_memory`
   and every `ParseCache` that reads a file use): the lexer and parser
   written in prom (`selfhost::parse`: `read_of`, its tree read back, its
   problems as diagnostics; a tree that cannot be read back is empty, its
   errors still given). The Rust lexer and parser read a file only when
   asked: `cache::parse_rust`, and `ParseCache::rust()` (the parse cache
   of `--rust-frontend`, of `prom fmt` and of the editor server's
   `--rust-frontend`; its entries on disk are kept apart, by a key that
   says so). `prom cache size` and `clear` found the project's folder by
   reading every file of it; they now load it without reading any
   (`ParseCache::unread`).
2. *The types of a project nothing else typed* (`Runtime::checked_types`
   when no `type_with` was set: a project a library's caller or a test
   loaded): the prom checker's (`selfhost::types_of_project`, run on the
   project, asked for its typing, keeping nothing), no longer the Rust
   checker's. `--rust-frontend` sets the Rust checker's (`type_with`), as
   before.
3. *The prom checker's types that cannot be read* (never, but for a bug):
   `types_again` and `prom_types::carried` took the Rust checker's in a
   release build; the process now stops and says why, as a debug build did.
   A release build whose log of the check cannot be read still runs the
   prom checker again first (`no_types`, then `types_again`).
4. *The selfhost programs made from their trees* (`selfhost::whole`: with
   `PROM_SELFHOST_LINKED=0`, when blocks are counted, on a target without
   their typed program, or for a flow that leaves the typed engines). Their
   trees are the ones built into prom (`selfhost.ast`), read when prom was
   built by the prom parser; a text that was not among them was read again
   with the Rust parser (never, in a build by cargo): now it stops the
   process (`ParseCache::prebuilt`), and so does a declaration linked into
   prom that cannot be decoded (it was read again). They were lowered with
   the Rust checker's types; `selfhost.ast` now holds, after the trees, what
   the prom checker gave of their types when prom was built (`checked.typing`
   of the selfhost project, the one `build.rs` lowers the linked program
   with, `value_codec`), and `whole` is lowered with those
   (`prom_types::carried`). To make room, each tree is found by a hash of
   its text (`cache::hash128`, 16 bytes) rather than by the text itself,
   which is in the binary already (`SOURCES`): the file is 1,073,554 →
   1,078,144 bytes.
   `selfhost::tests::the_prebuilt_types_are_the_checkers`: those types are
   the ones the prom checker gives for the project now, table and values;
   `another_text_has_no_tree` stops.
5. *Binaries without the selfhost programs' machine code* (no `native`
   feature): the front end written in prom is their default too, on the
   typed VM (`Front::standard`). Their
   selfhost programs run on the typed program linked into them whatever the
   program's engine (`selfhost::engine`: their machine code where it is
   linked, else the typed VM where the typed program is, else the program's
   engine), so `PROM_ENGINE=vm-dyn` or `tree` no longer makes the front end
   run on a dynamic engine there (it ran 50 to 65 times slower, §6.55).
6. *Executables made by `prom build` with `--rust-frontend`* read their
   files with the Rust parser at every start and typed them with the Rust
   checker. `prom build` now reads the project with the front end written
   in prom whatever front end it is asked for (`--rust-frontend` and
   `PROM_FRONTEND=rust` are still taken, and change nothing there), so
   every executable carries what §6.58 says; `Program.checked` is no longer
   optional (`prom-program 3`), and an executable that carries no types is
   not built. The executable's `--estimate` no longer falls back to the Rust
   checker's calls (it always has the prom checker's).

**Documents in the order of their paths.** The documents of a project
(`Project::knowledge`, the `.md` and `.txt` files) were kept in the order
the file system lists their folders, and so was the list of `prom check`'s
note on two documents of one name (E0206, `found a/faq.md, b/faq.md`), with
either front end. The goldens of `tests/selfhost_checker.rs`, written on
APFS, failed in CI on Linux, macOS and Windows for the three targets that
have such a pair (`tests/fixtures/errors/ambiguous_names` and the folders
around it): there the folders were listed in another order. The loader now
sorts the documents by path, as it sorts the modules, so the note is the
same on every machine; the kept documents were already in that order and
are not written again. `tests/check.rs`
(`documents_of_one_name_are_named_in_order`: six folders that APFS lists
as `zz`, `main`, `c`, `q`, `x`, `b`). The one output this changes in the
compare matrix: `check` and `test` on `examples/` (the whole folder, where
`faq-bot/faq.md` and `support/faq.md` meet) now say `found faq-bot/faq.md,
support/faq.md` where main, on the machine measured, said `found
support/faq.md, faq-bot/faq.md` (18 runs of 198, that note only).

**What uses the Rust lexer, parser or checker still.** In `src/`, besides
`lexer.rs`, `parser.rs` and `check.rs` themselves (and their unit tests):

- *`--rust-frontend` and `PROM_FRONTEND=rust`, kept for one release*:
  `cli/mod.rs` (`parse_cache` with `ParseCache::rust`; the `Front::Rust`
  arm of `cmd_check`, the report and `summary_rows` with
  `check::FlowSummary`; the `Front::Rust` arm of `load_checked_with`, which
  sets `check::types` for lowering; `cmd_tokens` and `cmd_ast` with
  `--rust-frontend`); `--selfhost=compare` (`compare_checkers`,
  `compare_fronts`, and `prom_types::compare`, which lowers with
  `check::types`); `check_json.rs` (`Report`, `run`, `run_cached`,
  `run_cached_then`, `json`, `in_focus`); `lsp/mod.rs` (`analyze`, `analyze_cached`,
  `ParseCache::memory().rust()`: `prom lsp --rust-frontend` and the setting
  `"selfhost": false`); `fmt::rust_types` (`prom fmt --rust-frontend`);
  `cache::parse_rust` and `ParseCache::rust`. Deleting them is deleting
  `Front::Rust` and what only it reaches.
- *`prom fmt`* (moved to the front end written in prom by T61, §6.61),
  every way it runs: it rewrites text from the Rust lexer's
  tokens (`hoist_runs`, `rewrite_calls`) and reads old programs with
  `parser::parse_lenient`, which reads a `run` inside a larger value
  without E0117 (the parser written in prom gives up the line there, as the
  Rust parser does without `lenient`), and its project with
  `ParseCache::rust()` so that its trees are those its tokens are of.
  Moving it needs a lenient reading in `selfhost/parser.prom` (a flag of
  `read_of`) and the tokens from `ast_read::tokens`; or `prom fmt`, whose
  only work is rewriting what prom 0.16 retired, goes with them.
- *The browser playground*: nothing. Since T59 (§6.59) it reads, checks
  and colors with the front end written in prom, and the Rust lexer, parser
  and checker stop it if reached (`not_in_the_browser`). T60 makes the two
  library paths it could still reach go there too: `cache::parse` reads with
  the prom parser on `wasm32` as well (`selfhost::parse`, its runs made by
  `run_once` there, without a thread), and the default types of
  `Runtime::checked_types` are none there (`selfhost::types_again`, as for a
  project whose check gave none, §6.59), not the Rust checker's. `prom
  tokens` and `prom ast`'s readers (`selfhost::lexed`, `read_once`) run
  there the same way. The module: 3,045,579 → 3,054,391 bytes after
  `wasm-opt` (gzip 1,167,427 → 1,170,813).
- *`prom-stage0`* (the build script's copy of `src/`): `cache::parse`
  takes `parse_rust` there, which stops the build if it is ever reached
  (`not_while_building`, §6.57).

In `tests/`: `tests/selfhost_bench.rs` times the Rust lexer, parser and
checker as the baseline the prom ones are measured against
(`rust_phase_times`, `selfhost_phases`, `phases`); and the tests that say
`--rust-frontend` (or `PROM_FRONTEND=rust`, or the editor server's setting)
gives what the default gives, which go with the flag:
`tests/cli.rs` (`the_checker_written_in_prom_prints_the_same`,
`the_front_end_written_in_prom_is_the_default`,
`estimates_with_the_front_end_written_in_prom`,
`lowering_takes_the_prom_checkers_types`,
`build_with_the_front_end_written_in_prom`,
`fmt_takes_the_prom_checkers_types`, and every case of
`same_with_each_front_end`), `tests/cache.rs`
(`the_language_server_reads_again_only_the_file_edited`,
`the_prom_parsers_trees_are_kept_for_runs`,
`check_json_is_the_same_with_and_without_the_cache`,
`check_selfhost_json_is_the_same_with_and_without_the_cache`,
`processes_filling_one_cache_at_once_leave_it_whole`,
`a_sweep_removes_other_builds_and_the_layout_before`,
`a_warm_run_does_not_sweep`,
`over_the_limit_the_least_recently_used_entries_are_removed`,
`cache_size_and_clear`: the cases with `--rust-frontend`), `tests/lsp.rs`
(`the_front_end_written_in_prom_answers_the_same`), `tests/serve.rs`
(`bad_input_is_400_with_the_messages_of_prom_run`,
`the_front_end_written_in_prom_serves_the_same`) and `src/lsp/tests.rs`
(`the_front_end_written_in_prom_sees_the_same`,
`a_server_with_the_front_end_written_in_prom_publishes_the_same`,
`half_typed_files_have_the_rust_parsers_trees`, `recheck_latency`,
`recheck_latency_selfhost`: the analysis of `prom lsp --rust-frontend`).
In each, the default's output is what is checked; the Rust one is checked
against it.

**The tests no longer take the Rust front end as the reference.**

- The four tests that compared the front end written in prom with the Rust
  one input by input compare it with what the Rust one gave, kept as one
  hash per input in `tests/fixtures/golden/` (`tests/common`:
  `golden_hashes`; `PROM_BLESS=1` writes the file again from what the prom
  one gives, to be read before it is committed): `tests/selfhost.rs` (the
  tokens and errors of 193 inputs, `lexer.txt`), `tests/selfhost_parser.rs`
  (the tree as JSON and the syntax errors of 205 inputs, `parser.txt`),
  `tests/selfhost_tree.rs` (the tree read back, spans and all, written with
  `{:#?}`, 157 inputs, `trees.txt`) and `tests/selfhost_checker.rs` (the
  document of `prom check --json` of 254 targets, `checker.txt`, with the
  folders of the repository and of the scratch copies, which a note may
  name (E0201's `looked for ...`), written as `<0>` and `<1>` and their
  paths with `/`: each folder as prom names it, through
  `project::canonicalize`, and as it was given, since the two differ where
  the temporary folder is reached through a link, as `/var` is
  `/private/var` on macOS, or by a short name on Windows; a case that
  differs shows what it gives now); their
  ignored tests on broken inputs keep 300 cases of seed 7 each
  (`*-broken.txt`; other settings only run). Before they were written, the
  tests as they were (the Rust front end as the oracle) were run on the
  same inputs, the ignored ones included, and all passed; the files were
  then written from the prom front end, so they are the Rust front end's
  output.
- `tests/check.rs` checks its fixtures and the counts of tests with the
  checker written in prom, as `prom check` runs it (`selfhost::check`), not
  the Rust checker: the same codes, flows and counts.
- `tests/run.rs`, `tests/tir.rs`, `tests/types.rs`, `tests/typed_layouts.rs`,
  `runtime::tvm::tests`, `runtime::tir::own_tests` and `lsp::tests` asked
  the Rust checker whether a program had errors (or for its types); they
  ask the prom checker (`selfhost::problems_of`, `types_of_project`).
- `tests/engines.rs` no longer compares the prom checker's documents with
  the Rust checker's (`tests/selfhost_checker.rs` compares them with the
  ones kept); the engines are compared with each other, as before.
- `cache::ast_codec`'s tests encode the prom parser's trees.

**Measured** against main (aaf8c2d), each built from its own sources,
release, Apple M1 Max (10 cores) at a load of 14 to 30 (other agents'
builds and tests), every case of all binaries in one shuffled order per
round, 40 rounds after two not counted, the programs copied out of the
repository, ms, best / median; `run fib` is `prom run fib.prom --flow main`
with n 10:

| warm, 40 rounds | main | T60 |
|---|---|---|
| `native`: `check examples/shop` | 4.76 / 5.26 | 4.78 / 5.36 |
| `native`: `check examples/` | 5.93 / 6.31 | 5.73 / 6.34 |
| `native`: `run fib` | 5.25 / 5.88 | 5.32 / 5.87 |
| `native`: `test examples/shop --offline` | 5.47 / 5.89 | 5.60 / 5.96 |
| `vm`: `check examples/shop` | 4.91 / 5.33 | 4.95 / 5.35 |
| `vm`: `check examples/` | 5.77 / 6.29 | 5.80 / 6.39 |
| `vm`: `run fib` | 5.11 / 5.67 | 5.27 / 5.68 |
| `vm`: `test examples/shop --offline` | 5.26 / 6.03 | 5.44 / 5.91 |

The same within the noise: the default path of these commands is not
changed. Built without the `native` feature (the default engine is `vm`):

| warm, 40 rounds, no `native` | main (the Rust front end, its default) | main, `PROM_FRONTEND=prom` | T60 (the prom front end, the default) | T60, `PROM_FRONTEND=rust` |
|---|---|---|---|---|
| `check examples/shop` | 4.01 / 4.55 | 8.52 / 9.08 | 8.20 / 9.21 | 4.17 / 4.52 |
| `check examples/` | 5.02 / 5.53 | 8.89 / 9.93 | 8.85 / 9.87 | 5.03 / 5.59 |
| `run fib` | 4.33 / 4.89 | 8.08 / 9.42 | 7.47 / 9.10 | 4.30 / 4.87 |
| `test examples/shop --offline` | 4.73 / 5.27 | 9.09 / 9.68 | 9.07 / 9.61 | 4.59 / 5.28 |

**Not reached: the front end on the typed VM is still about 4 ms slower
than the Rust one** (8.2 against 4.0 ms on `check examples/shop`, best of
40). Profiled (Instruments' time profiler, a build with symbols, 25 runs of
`check examples/shop` warm and 6 of `check selfhost --no-cache`): on the
warm check, 57% of the samples (all threads) are in `Flow::code`, making
the operations the typed VM runs (`tvm::ops::decode`) from each flow's TIR,
and 18% in reading that TIR from the program linked into prom
(`LazyTir::read`); the checker's own run is about 17%; a fifth of the
samples are in `malloc` and `free`. The machine code of a `native` binary
needs none of this: its flows are ready when it starts. Without it, every
process makes the operations of every flow it runs again
(`Runtime::ops_ahead` makes those of all 358 flows on up to 8 threads while
the run starts; not making them ahead gave 9.11 against 9.15 ms at best, the
same). What would cut it: the operations made when prom is built and linked
as the TIR is (they hold addresses today, so they would need a form that
does not), or decoding that allocates less. Left for later; such a binary
is built only from source (every release binary has the machine code, and
Cranelift builds for every 64-bit target prom is released for). Before, the
same binary checked with the Rust front end by default, and with
`PROM_ENGINE=vm-dyn` its prom front end ran on the dynamic VM; now it runs
on the typed VM whatever the program's engine.

**Build.** The binary: 12,761,648 → 12,822,736 bytes (+61 KB: the prom
front end's path for `prom tokens`, `prom ast` and the library, the moved
helpers). Without `native`: 8,140,944 → 8,180,608. An executable made by
`prom build` (`fib`): 11,875,648 → 11,920,640 bytes (+45 KB; it links no
selfhost program, as before).

**Tested.** The compare matrix: `check` and `test --offline` on
`selfhost/`, `examples/` and each example, on `native`, `vm` and `vm-dyn`,
with an empty, a filled and no project cache, each binary on its own copy
of the programs and its own user cache: the same bytes on stdout and
stderr and the same exit code as main's (198 runs each; but for the
order of the note above, in the 18 runs on `examples/`); with
`PROM_FRONTEND=rust`, the same as main's (198); built without `native`, on
`vm` and `vm-dyn`, T60 (the prom front end) the same as main (the Rust
front end, its default there) (132). `tests/golden.rs` (322 runs);
`tests/selfhost.rs`, `tests/selfhost_parser.rs`, `tests/selfhost_tree.rs`
and `tests/selfhost_checker.rs` with their ignored tests on broken inputs
(the old versions, the Rust front end as the oracle, first: all the same);
`selfhost::tests::the_prebuilt_types_are_the_checkers`,
`another_text_has_no_tree`;
`lexer::tests::plain_names_are_what_the_lexer_reads_as_one_name`;
`tests/cli.rs`: `prom build --rust-frontend` runs its executable with
`PROM_NO_RUST_CHECKER` too, and a binary without the linked code checks
with the prom front end by default. The whole suite through
`scripts/temp-check.sh` (`tests/engines.rs`, whose projects are now read
by the prom parser and typed by the prom checker, 16.1 minutes in a debug
build, main's 15.6, both at a load of 15 to 30); `scripts/refresh-seed.sh --check` (the fixed point reached; the
seed is older than the sources, since `selfhost/parser.prom` changed, and
still compiles them); `scripts/native-smoke.sh`; fmt; clippy by default,
without default features and for the playground; the build without
`native`; the playground built by `playground/build.sh` and
`playground/test-depth.sh` (in Chrome: every case passes). No `unsafe`
changed.

**Version.** The program an executable carries is `prom-program 3` (no
flag before `checked`: it is always there). `selfhost.ast`, built into
prom, has its trees found by a hash of their text and the selfhost
programs' typing after them (only the build that wrote it reads it). No
format of the cache changed (`prom-cache 21`), the image's is still 4, the
seed's still 1; the entries of the Rust parse cache (`--rust-frontend`)
have a key of their own, so those an earlier build wrote are not read.

### 6.61. `prom fmt` on the front end written in prom, as built (T61, PROM-144)

`prom fmt` was the last command whose default path used the Rust lexer and
parser (§6.60): it rewrote text from the Rust lexer's tokens, read old
programs with `parser::parse_lenient`, and loaded the project whose types
pass 2 asks for with `ParseCache::rust()`. T61 moves all of it to the front
end written in prom. Its output is the same, byte for byte.

**What fmt takes of a file.** Pass 1 (`hoist_runs`) and pass 2
(`rewrite_calls`) need, of each text, its tokens with their spans (to find
the parentheses around a value, which the tree does not keep: `(`, `)`,
`]`, and the names a call can follow; layout tokens are skipped), its tree,
and whether it has errors. Comments are never tokens, in either lexer, and
fmt never needed them: every edit is a range of bytes, and the bytes
outside the edits, comments included, are copied. The prom lexer gives all
of it: `selfhost::fmt_read` runs `parser.read_of` (or
`parser.lenient_read_of`) once and reads its tokens and its tree back
together (`ast_read::read_with_tokens`, one pass over the tokens for both:
the tokens as the Rust lexer's `Token`s, each ending where the Rust lexer
ends it, as `ast_read::tokens` gives them since T60), with its problems as
diagnostics (`selfhost::problems`).

**A lenient read in the prom parser.** `parse_lenient` read a `run` inside
a larger value without E0117, as before prom 0.16, so that pass 1 could
move it to a line of its own. The prom parser has it now: `cursor` has a
field `lenient`, set by `read_with` (which `read_of` runs with `lenient:
no` and the new `lenient_read_of` with `lenient: yes`), and the three
places that report E0117 (`run_expression` for a `run` that is not at the
start of a whole value; `expression` and `list_or_expression` for a `run`
at the start of one that is not all of it) report nothing when it is set,
and keep the value read, as `run_expr` and `whole_value` in
`src/parser.rs` do with `lenient`. Nothing else changes: without such a
`run` the two readings are the same. That is also how fmt reads a file:
strictly first (the reading a project takes), and leniently only when
that reading found E0117; a file pass 1 changes is read strictly again.

**One reading per file.** Before, each file was lexed by the Rust lexer
four times and parsed three (the project loaded to list its files, pass 1,
the project loaded again for pass 2, and the tokens for pass 2). Now: the
files are listed with `ParseCache::unread()` (no file is read; the
modules come from the folders, not the trees); each file is read once,
strictly, on up to 8 threads, the longest first (`fmt::on_threads`, as
`project::parse_all` reads a project); pass 2 takes those tokens; and the
project pass 2 loads takes those trees from a cache in memory filled
before it is loaded (`ParseCache::keep`, which keeps a tree for a text and
a file id; a project's file ids are the same in both loads, and a miss only
reads the file). Only the other files of that project are read when it is
loaded: the folder of a file given alone without `prom.toml`, whose types
pass 2 may need. `prom fmt -` reads its text once and loads it as a project
of its own from the same cache.

**Faster (PROM-140, in part).** Two costs of pass 1 and pass 2 had nothing
to do with the front end. `Hoister::stmt` counted the line of every
statement from the start of the file (`line_of`), though the line is only
said when something is left for a person: quadratic in the length of the
file, 33 ms of `selfhost/parser.prom`'s pass 1 on its own. It is counted
now only where it is said. And pass 2 found each file's module by
comparing canonical paths with every module's, a `canonicalize` call for
each pair; the modules are now found by path in a map made once. Both
apply to `--rust-frontend` as well.

| `prom fmt --check` (median of 40 rounds, alternated and shuffled) | main | T61 |
|---|---|---|
| `selfhost/` | 114.4 ms | 53.5 ms |
| `examples/` | 9.1 ms | 8.7 ms |

On `selfhost/` (8 files, 458 KB), what is left: about 21 ms reading the
files (`parser.prom`, 158 KB, is 10 ms in the prom parser and 8 ms more
read back into the Rust tree and tokens, the longest of the 8 threads),
about 25 ms for the types of the project (`selfhost/` has brackets on
lists; the prom checker's reads come from the project's cache), and 3 ms
for pass 2. On `examples/`, where no file needs types, the selfhost
programs' start and their reads (11 files) replace the Rust parser's.

**Never the Rust front end.** `PROM_NO_RUST_FRONTEND` stops the process
when the Rust lexer or parser is reached (`not_without_rust_front_end` in
`lexer::lex` and `parser::parse_with`), and the Rust checker too (with
`PROM_NO_RUST_CHECKER`, §6.58). `tests/cli.rs`
(`fmt_never_reaches_the_rust_front_end`) runs `prom fmt` on a file, a
folder, with `--check` and on stdin with it set, and gives the same as
`--rust-frontend` without it; `--rust-frontend` with it stops.

**Tested.** `tests/fmt.rs`: on every `.prom` file of the repository and on
six programs in the retired forms (`run` inside a value after `and` and
`or`, in `repeat while`, nested, in a one-line body, in `else if`, on the
right of `otherwise`, in `together`; calls of built-ins; symbols; `part`
and `l[i]` on lists and texts; a file with syntax errors), the tokens, tree
and errors `selfhost::fmt_read` gives, strictly and leniently, are the Rust
lexer's and parser's span for span
(`the_prom_front_end_reads_what_fmt_takes_as_the_rust_one_did`);
`format_text_typed` and `format_text` give the same text and the same
notes with each front end (`every_text_is_formatted_the_same_with_each_front_end`);
and `format_target` on a copy of each folder, and on each file of all but
`tests/fixtures` alone, gives the same changes and notes
(`every_folder_and_file_is_formatted_the_same_with_each_front_end`). The
unit tests of `src/fmt.rs` check each case with both. Against main's
binary, on copies of the repository's five folders and of the `.prom`
files of v0.9.0, v0.12.0 and v0.15.0 (590 files, most in the old forms):
`prom fmt -` on every file, `prom fmt --check` on every file and every
folder, `prom fmt` writing every file in turn and then every top folder,
and `--check` again after: 1,924 runs, the same exit code, stdout, stderr
and files written, for T61's default (with `PROM_NO_RUST_FRONTEND` and
`PROM_NO_RUST_CHECKER` set) and for T61's `--rust-frontend` (428 files
rewritten, 653 notes, 432 files with syntax errors left as they were).

**What uses the Rust lexer, parser or checker now.** In `src/`, besides
`lexer.rs`, `parser.rs` and `check.rs` themselves and their unit tests,
only `--rust-frontend` (and `PROM_FRONTEND=rust`, and the editor server's
`"selfhost": false`) and what only it reaches, as §6.60 lists them:
`cli/mod.rs` (`parse_cache`, the `Front::Rust` arms of `cmd_check` and
`load_checked_with`, `cmd_tokens` and `cmd_ast` with `--rust-frontend`,
`--selfhost=compare`), `prom_types::compare`, `check_json.rs`, `lsp/mod.rs`
(`analyze`, `analyze_cached`), `cache::parse_rust` and `ParseCache::rust`,
and now `fmt::Front::Rust` (`prom fmt --rust-frontend`); plus
`prom-stage0`'s guard (`cache::parse` takes `parse_rust` there, which
stops the build if reached, §6.57). In `tests/`: the tests of
`--rust-frontend` §6.60 lists, `tests/fmt.rs` (the Rust front end as what
the prom one is compared with), and `tests/selfhost_bench.rs` (the Rust
front end as the baseline of the timings). No command reaches them by
default any more: deleting them (PROM-123) is deleting `--rust-frontend`
and these tests with it.

**Version.** The selfhost sources changed (`selfhost/parser.prom`: the
field `lenient` of `cursor`, the flows `read_with` and `lenient_read_of`),
so the key of what `--selfhost` keeps in `.prom-cache/selfhost/` changed
with their hash; no format changed. The seed is older than the sources and
still compiles them (`scripts/refresh-seed.sh --check` reaches the fixed
point), so it is left as it is (§6.57).

**Goldens.** `selfhost/parser.prom` is an input of the goldens of
`tests/fixtures/golden/`, and it changed, so their entries for it changed,
and only those: in `index.txt` (`prom tokens` and `prom ast` on it),
`lexer.txt`, `parser.txt` and `trees.txt` (its tokens, tree, tree read
back), and `checker.txt` (the 16 targets whose project is `selfhost/`: each
of its files, `samples/` included, and the two folders). Each new output
was compared with the Rust front end's first: `prom tokens` and `prom ast`
on the file and `prom check --json --no-cache` on the 16 targets print the
same bytes with and without `--rust-frontend`. The broken inputs of the
ignored tests are made from the repository's files, so three cases of
`lexer-broken.txt` (made from `selfhost/parser.prom`) and 17 of
`checker-broken.txt` (a broken file in a copy of `selfhost/`) changed with
it; their inputs were kept and given to both front ends (`prom tokens` and
`prom ast`; `prom check --json` on each case's folder and each of its
files, 132 runs), the same, and only those entries were written again.
The four ignored tests on broken inputs already differed from their
goldens on main (`lexer-broken` in 5 cases, `parser-broken` in 2 and
`trees-broken` in 1, all made from `tests/fixtures/offline/values.prom`;
`checker-broken` in 9); T61 leaves those as they were, and they differ in
exactly those cases still.

**Build.** The binary: 12,842,176 → 12,817,776 bytes.

### 6.62. The Rust front end deleted, as built (T62, PROM-123)

Since T61 nothing but `--rust-frontend` reached the Rust lexer, parser
and checker (§6.61 lists what did). T62 deletes them, with everything only
they used: M9 is done, and prom reads, checks, formats, colors and prints
every program with the front end written in prom alone.

**Deleted.** `src/lexer.rs` (634 lines), `src/parser.rs` (2,563) and
`src/check.rs` (4,658), their unit tests with them; in `src/cli/`, the
`Front` choice (`Front::Rust`, `Front::Compare`, `Front::standard` and
`PROM_FRONTEND`), `parse_cache`, `compare_checkers`, `compare_fronts`,
`summary_rows` and `calls_lines`, the Rust arms of `cmd_tokens` and
`cmd_ast`; `fmt::Front` (`format_target`, `format_text` and
`format_text_typed` take no front end); `check_json::Report`, `run`,
`run_cached`, `run_cached_then`, `json` and `in_focus` (`check_json.rs`
keeps writing the document the prom checker gives, `write_document`,
sorting diagnostics, `sort`, and a diagnostic found in Rust as the
document shows it, `diagnostic_json`); `lsp::analyze` and
`analyze_cached` (the editor server keeps one `Session`, as it did with
`"selfhost": true`); `cache::parse_rust` and `ParseCache::rust`;
`prom_types::compare`, `Runtime::ir_dump`, `Runtime::tir_compare_dump`,
`Shapes::take_checked`, `selfhost::differences` and
`selfhost::tree_differences`, which only `--selfhost=compare` used;
`tokens::json_line`, `json_lines`, `kind` and `text` (the Rust lexer's
tokens printed), `Tok::describe` and `Kw::is_reserved` (the Rust parser's
messages); and the guards: `not_while_building`, `not_in_the_browser`,
`not_without_rust_front_end`, `PROM_NO_RUST_FRONTEND` and
`PROM_NO_RUST_CHECKER`. `cfg(prom_stage0)` stays: the copy of these
sources `build.rs` runs still takes the selfhost programs from the seed
(`linking::seeded`), and `cache::parse` there, as everywhere, is the prom
parser's (§6.57: nothing reads a file that way while prom is built).
What other code needs of the Rust front end's data had moved already:
`Token`, `Tok`, `Kw` and their words to `token.rs`, the phrases of the
built-ins to `words.rs` (§6.60), the tree to `ast.rs`, the types to
`types.rs`. In all, 8,825 lines of `src/` fewer (7,855 of them the three files).

**The flags.** `--rust-frontend` and `--selfhost=compare` are refused by
every command that took them (`check`, `run`, `test`, `replay`, `serve`,
`build`, `fmt`, `tokens`, `ast`, `lsp`): exit code 2, and one line on
stderr, `prom <command>: <flag> is no longer taken: the Rust lexer, parser
and checker were removed after prom 0.16, and the front end written in
prom reads every program`; nothing else is done (`cli::front_flag`).
`--selfhost` is still taken and does nothing: scripts in the repository
(`scripts/native-smoke.sh`, `scripts/bench-selfhost.py`) and in users'
hands pass it, and refusing it would break them for nothing.
`PROM_FRONTEND` is ignored, without a word: a `PROM_FRONTEND=prom` left
in an environment is right, and `PROM_FRONTEND=rust` asks for what no
longer exists, which the flag, not the variable, is told. The editor
server ignores `"selfhost"` in `initializationOptions`.

**Tests.** What compared the front end written in prom with the Rust one
now compares it with what the Rust one gave, kept in
`tests/fixtures/golden/`, written by main's binary (the Rust front end,
`--rust-frontend`) or main's library (`lexer::lex`, `parser::parse`,
`check::types`, `lsp::analyze`) on the same inputs, and checked to be what
the prom front end gives before the Rust one was deleted; no golden kept
before T62 changed. New:

- `cli/*.txt` (23 files): the exit code, stdout and stderr of `prom
  check` (and `--json`) on a project, a file and a broken file, of `prom
  run` and `prom test` (flows that run others, records, a broken file,
  online and offline), `--estimate` through `hand over to`, the typed
  lowering's runs on every engine (`PROM_TYPES_STRICT`, with an empty,
  filled and damaged cache), `prom replay` (and `--to-test`, and after an
  edit) and `prom build` on a broken program (`tests/cli.rs`, `kept`).
  Each runs a link to `prom` in a folder of its own with no `PATH`, so no
  AI provider is found (`prom test` says whether one can be called and
  `--estimate` gives prices from one), in the project's folder written as
  the project writes its root (`project::canonicalize`: on Windows a
  temporary folder is named `RUNNER~1` otherwise, and `prom` shows whole
  paths from there); each is also run with `--selfhost`, the same. The
  goldens of `tests/fmt.rs` write the paths under the copies as
  `<dir>/...`, with `/`, on every system.
- `fmt-texts.txt`, `fmt-targets.txt`, `fmt-reads.txt` (`tests/fmt.rs`):
  what `prom fmt` gives for every `.prom` file of the repository and six
  programs in the retired forms, typed and untyped, by folder and by file,
  and the tokens, tree and errors fmt reads of each, strictly and
  leniently (hashes, as the other goldens).
- `lsp.txt` (`tests/lsp.rs`), `lsp-analyses.txt`, `lsp-published.txt`,
  `lsp-trees.txt` (`src/lsp/tests.rs`, which now takes
  `tests/common/mod.rs` as `test_common`): what the editor server
  publishes and answers edit after edit, the problems, focus and trees it
  sees on every example and on a file cut at every seventh byte, and the
  trees of a half-typed file (as the encoding `cache::same_tree`
  compares).
- `serve.txt` (`tests/serve.rs`): `GET /` on `examples/support`.

`tests/cli.rs` tests the refusals
(`the_flags_of_the_rust_front_end_are_refused`, every command and both
flags). The tests of the cache that counted the Rust parse cache's entries
count those of the prom front end (`selfhost-typed`, and the project's
entry the second run writes, `selfhost-project`); the editor server's
re-reading is seen in its session (`Session::kept`). `tests/selfhost_bench.rs`
checks the token counts against the prom lexer linked into prom
(`selfhost::lexed`) and has no Rust row; `scripts/bench.py` no longer
times `--rust-frontend` (its selfhost cells have no ratio). CI no longer
runs `--rust-frontend` and `--selfhost=compare`; the native jobs run
`prom check` and `prom test --offline` on every example and `selfhost/`.

**Measured.** Release binaries of main and of T62, alternated in shuffled
order, 25 rounds, warm, each with a cache of its own (`PROM_CACHE_DIR`), on
copies of `examples/` and `selfhost/`; the outputs (stdout, stderr, exit
code) are the same, byte for byte:

| warm, 25 rounds (min / median, ms) | main | T62 |
|---|---|---|
| `check examples/shop` | 5.2 / 6.0 | 5.0 / 5.7 |
| `test examples/shop` | 5.6 / 6.5 | 5.4 / 6.3 |
| `fmt --check examples` | 8.1 / 8.9 | 8.4 / 8.9 |
| `fmt --check selfhost` | 52.9 / 56.0 | 53.0 / 56.2 |
| `check selfhost` | 20.3 / 21.4 | 20.1 / 21.1 |

The same within the noise, as it should be: no default path reached the
Rust front end any more.

**Build.** The binary: 12,817,776 → 12,219,360 bytes (−598,416, 4.7%).
`build.rs` and `prom-stage0` compile three files fewer.

### 6.63. The playground's first check without lowering, as built (PROM-145)

Since PROM-143 the browser playground runs the selfhost programs on the
typed VM (§6.59): each check after the first is about twice as fast as on
the dynamic VM, but the first call made the whole typed program of the
selfhost programs in the browser, one thread, before anything ran.

**Where the time went.** A CPU profile of the first Check of
`examples/reply/reply.prom` in Node 24 (the module from `playground/build.sh`
without `wasm-opt`, so that its functions have names; 238 ms under the
profiler): making the typed program, 170 ms (lowering the 360 flows 42,
ownership about 70, the verifier 22, the rest the checker's types and
closing records); loading the seed, 40 ms (the typing read into `Types`
20, decoding every tree 9, reading and summing the seed 7); the typed VM's
operations of the flows the check runs, 14 ms; the check itself, a few
ms. Everything but the operations is what `prom` does not do either: it
reads the typed program `build.rs` made (§6.50).

**The typed program linked in.** Since PROM-143 the typed VM lays values
out in 8-byte words on every target (§3.1): a pointer is a whole word, a
text 24 bytes, and a `dyn` value `size_of::<Value>()`, which is 32 on every
64-bit target and in 32-bit WebAssembly (a `const` assertion in
`src/value.rs` holds a build to it). So the layouts, frames, TIR and
registers `build.rs` makes on a 64-bit little-endian machine are those the
playground would make, and `linking::build` now makes the image (§6.50) for
`wasm32` targets as for 64-bit little-endian ones, without machine code;
another 32-bit target still gets none. `build.rs` writes it for a
WebAssembly build when every flow of it runs typed, with
`selfhost.files`, the path and text of each selfhost source
(`linking::write_files`: a magic text, then LEB128 lengths and UTF-8, the
same bytes on every machine). The seed's trees and types are then not in
the module (`selfhost.seed` is empty); a build whose image could not be
made, or not with every flow typed (never), carries the seed as before and
lowers it when each flow first runs (§6.59).

In the module, `selfhost::load_selfhost` makes the project as where there
are threads (§6.52): its files from `selfhost.files` (borrowed where they
are, not copied), the tree of each `.prom` file the declarations of the
image, decoded when first read, and the program linked
(`Shapes::link`, `Linked::new` without a thread to read it ahead). The
first flow to run reads it (`tvm::linked::read`, from `make_program` as
`prom` does without the thread): the type table and layouts at once, each
flow's TIR and registers when the engine first needs them, what is kept
apart from its TIR (§6.52) likewise. No flow is lowered, owned or
verified in the browser; nothing reads the types (`never_lowered` would
panic), and nothing needs the trees with the flows' bodies (`no_whole`
would). `tvm::linked`, `tir::keep` and `Layouts::read` are built for
WebAssembly for that; what only writes them is left unused there.

**The operations made for less.** What the first check still does is make
the typed VM's operations of each flow it runs (`ops::decode`), on one
thread. Three things there did more than they needed: the inputs of each
flow a flow calls were taken from that flow's TIR, which read the TIR of
every flow called, run or not, and now come from what is kept apart from
it (`Flow::inputs`); the bytes of a frame to zero were worked out again
for the operations where the image has them (`decode` takes
`Flow::zero`); and the register at each offset of the frame was found in
a `HashMap` (SipHash, slow in WebAssembly), now in a vector by the
offset's word (`ops::RegAt`; a register not at a multiple of 8, never,
is left out, which only makes `decode` do less). The operations
themselves are not kept in the image: they hold addresses of the process
(constants, flows), as in `prom` (§6.10).

**Compared.** The playground built by `playground/build.sh` (with
`wasm-opt -Oz`) from main and from PROM-145, in Node 24: Check, Test, the
list of flows and the colors of all 158 `.prom` files of the repository
(each alone, one module for all), the same bytes. `scripts/wasm-vm.sh`
(the typed VM in `wasm32-wasip1`, reading programs through the same path)
gives what the native build gives. `playground/test-depth.sh` passes in
Chrome with its count of nested `if` blocks brought to what `prom check`
now gives, on main as here: 196 checked, 197 too deep (197 and 198 at
PROM-143, §6.59; the front end written in prom has since taken one level
more); the probe checks 961, as before.

**Measured** on an Apple M1 Max, ms. The first Check is a new module's
first call ("cold"), or its first Check after the colors of the file, the
page's first call ("page"); later Checks are the median of 15 to 20.

| Node 24.14 | main | PROM-145 |
|---|---|---|
| `reply.prom` cold, first Check | 214 to 216 | 36 to 42 |
| `reply.prom`, later Checks | 0.8 to 0.9 | 0.8 to 1.0 |
| `reply.prom` page: colors, then first Check | 197 to 198, 15 to 17 | 15 to 20, 19 to 24 |
| `selfhost/parser.prom` cold, first Check | 321 to 353 | 148 to 166 |
| `selfhost/parser.prom`, later Checks | 74.8 to 75.6 | 75.4 to 77.6 |

| headless Chrome, three rounds | main | PROM-145 |
|---|---|---|
| `reply.prom` cold, first Check | 129 to 202 | 9 to 30 |
| `reply.prom` page: colors, then first Check | 122 to 131, 6.3 to 7.2 | 1.3 to 1.9, 7.8 to 9.1 |
| `reply.prom`, later Checks | 0.5 to 0.8 | 0.5 to 0.8 |
| `selfhost/parser.prom` cold, first Check | 201 to 217 | 83 to 95 |
| `selfhost/parser.prom` page: colors, then first Check | 149 to 155, 79 to 80 | 30 to 32, 82 to 83 |
| `selfhost/parser.prom`, later Checks | 71.1 to 73.5 | 72.4 to 73.5 |

The page's first call (the colors of the example it opens with) no longer
makes the whole program: it reads the image and runs the lexer, 1 to 2 ms
in Chrome instead of about 125. The first Check after it then makes the
operations of the checker's flows, which main had made with the program:
1 to 2 ms more than main's first Check after colors in Chrome (4 to 7 in
Node), and from the page's first call to the end of its first Check about
120 ms less in Chrome (175 in Node). A long file's
first Check is mostly V8 compiling the hot code of the module, as on
main. Later Checks of the long file are 1 to 2% slower in Node right after
the first (75.0 against 76.5, medians of five runs); after a few other
large files have been checked first, 75.1 against 75.6, the same within
the noise: the heap of a module that made the whole program is laid out
otherwise.

| `prom_playground_bg.wasm` | main | PROM-145 |
|---|---|---|
| bytes | 3,068,008 | 2,897,908 |
| gzip -9 | 1,174,259 | 1,041,247 |
| brotli -q 11 | 921,383 | 811,035 |

The image (878,599 bytes, 226 KB with brotli) and the sources (467,052
bytes, 68 KB) replace the seed (1,546,205 bytes, about 400 KB: its trees
228 KB and its typing 101 KB with brotli), so the module is 12% smaller.

**Version.** The image's format is still 4 (unchanged), the seed's 1;
the cache is unchanged. A native build links what it linked before.

### 6.64. A run lowers only what it can reach when other files have errors (PROM-137)

Without `prom.toml`, a file given alone is checked with the folder it is
in, but only it and the modules it uses (through `use`, `run` or `hand
over to`, at any depth) are reported on, and problems in the other files
do not block `prom run` (core.md §2.1, diagnostics.md §3). The typed
engines lowered every flow of the project all the same
(`Runtime::tir_lowered_all`): a flow of such a file was lowered with the
types the prom checker gave for a program with errors, and the verifier
found it not sound and panicked ("the TIR of flow `f` is not sound").
Six files of `tests/fixtures/errors/` showed it, each clean but in a
folder of files with errors: `prom run` of `answer_name`,
`narrow_early_exit`, `old_calls`, `optional_unchecked` and `unreachable`
(with each of their flows, on `native` and `vm`), and `prom build` of
`old_calls`, `unreachable` and `unreached_copies` (whatever the engine).
A clean file with a test there crashed `prom test`, `prom replay` and
`prom serve` the same way. The dynamic engines lower a flow when it first
runs, and never ran those.

**The rule.** A program with errors is never lowered: every command that
runs flows (`run`, `test` when the project has a test, `build`, `replay`,
`serve`) stops before, with the report of `prom check` and `cannot run: N
error(s)`. That holds for the modules reported on. When they have no
error but the other modules of the folder have some, a run lowers only
the modules reported on: they are closed under `use`, `run` and `hand
over to`, so no flow they run is left out, and the others are never run.
When no module has an error, every flow is lowered, as before: the
program is the same whichever file of the folder is run, and the one kept
in the project's cache (§6.25) serves them all.

**As built.** The prom checker's report (`checker.report`) has
`errors_elsewhere`, the number of errors in the modules it does not report
on (`checker.errors_elsewhere`, with the problems found while loading and
the syntax errors); `prom check --json` does not print it
(`check_json::write_document` leaves it out), so its output is unchanged.
`Project::lower_reported`, called where the trees are read
(`selfhost::load_typed_then`, and `load_memory` for the playground), sets
`Project::lowers` to the modules the report lists when it has no error
and `errors_elsewhere` is not 0; `Project::lowers(m)` says whether module
`m` is lowered. `tir_lowered_all` (and so the typed program), the
dynamic engines' IR of every flow for `prom build` (`Vm::all_irs`) and
the check of the flows kept with the program (`keep::flows_of_project`)
take only those. The key of the typed program in the project's cache has
the modules lowered when they are not all (`project_program_key`), so
running another file of the folder lowers its own; the program read ahead
under the key of the files alone is then not used. An executable carries
them (`Checked::lowers`, the modules by name), so it lowers what `prom
run` lowered: the program it carries is `prom-program 4`. A module that
is not lowered is not run either: `Runtime::run` of one of its flows
stops with an error that says so (the typed program has no such flow), and
`testing::run_tests` leaves out its tests, as `prom test <file>` does;
the browser playground and `tools/wasm-vm` (`scripts/wasm-vm.sh`), which
run the tests of every module they load, then run the same ones as
`prom` does.

**Tested.** `tests/cli.rs`: a file beside a file whose flow is not sound
(E0302, two branches of `together` make one name) runs on every engine,
with `--flow` and from the cache
(`a_lone_file_runs_beside_files_with_errors_on_every_engine`, which also
checks that `prom check --json` does not print `errors_elsewhere`), is
tested (`a_lone_file_is_tested_beside_files_with_errors_on_every_engine`),
replayed (`a_lone_file_is_replayed_beside_files_with_errors_on_every_engine`)
and built, typed and not, and the executable runs
(`a_lone_file_is_built_beside_files_with_errors`); a file with errors
stops with the report and `cannot run` for `run`, `run --flow`, `test`,
`build` and `replay`, on every engine, without a panic
(`a_file_with_errors_stops_before_it_is_lowered_on_every_engine`).
`tests/serve.rs`: such a file is served
(`a_lone_file_is_served_beside_files_with_errors`). `tests/run.rs`: loaded
from disk and in memory (`load_memory`, as the playground loads it), the
other file's tests are not run and its flow stops with that error
(`a_module_a_run_does_not_lower_neither_runs_nor_is_tested`). By hand: `prom run`
of every file of `tests/fixtures/errors/` (and its subfolders), with no
`--flow` and with each of its flows, and `prom test`, on all five
engines, twice (the second time from the cache): 38 crashes before, none
after; `prom build` of each, on all five engines, and its executable: 15
crashes before, none after. `tests/fixtures/typed/tir.dump` no longer has
the `tally` of `own.prom`: `prom test tir.prom` does not use that file,
which has errors on purpose, so it is not lowered (the `tally` of
`tir.prom` is still there; `own.dump` has the other).

### 6.65. `prom fmt` written in prom, as built (M10 T1, PROM-147)

M10 moves the tools from Rust to prom. `prom fmt` goes first: its
rewriting, 2,100 lines of Rust in `src/fmt.rs` (and `src/words.rs`), is now
`selfhost/fmt.prom`, a module of the selfhost project, compiled into `prom`
with the front end (§6.50, §6.57) and run on its machine code. Its output
is the same, byte for byte.

**What moved.** Both passes. Pass 1 (`hoisted`): a `run` inside a larger
value moved to a line of its own, named with the noun of the flow's name
(`noun_of`), the nested `if` for a `run` after `and`, the yes/no name
elsewhere, the lines repeated at the end of a `repeat while`, a one-line
body made a block, and the notes for what is left to a person. Pass 2
(`phrased`): old calls written as phrases, symbols as words, lists of a
line in words, with the levels of spec/core.md §5.8 deciding the
parentheses. Each works, as the Rust passes did, on edits (a range of the
text and its new text, made at the end by `applied`, so comments and
layout stay), and finds the parentheses around a value, which no node of
the tree keeps, in the tokens (`page_of`: where each token that holds text
starts and ends, as `src/ast_read.rs` measured it, and whether it is `(`,
`)`, `]` or a name a call can follow). It reads the prom parser's tree and
tokens directly: `parser.read_of`, and `parser.lenient_read_of` when the
strict reading finds E0117 (§6.61); nothing is read back into Rust.
Offsets are counted in characters, where Rust counted bytes: every edit
starts and ends at a token or a line, so the two are the same text.

**What stays in Rust, and why.** `src/fmt.rs` keeps what prom has no words
for yet: finding the files of a target (`project::load_cached` with
`ParseCache::unread()`), reading them and, in `src/cli/fmt_cli.rs`,
writing them and printing; running the files on up to 8 threads (prom has
`together` for AI questions, not threads over files); and the types of the
project. Pass 2 asks whether a value is a list for `part(...)`,
`item(...)` and `l[i]`; the answer is lowering's types (`prom_types::types`,
§6.56), which are the prom checker's (`checked.typing`) with, where it
said `unknown`, what `Types::finish_flow` works out on the Rust trees
(`Refine`: a field of a structural record, a variable's join, ...). Moving
that would move lowering's types; it is not fmt's.

**How a file goes.** `fmt.format_of` runs both passes on a file. With a
project behind it, a file whose pass 2 will ask about a list
(`asks_types`, a walk over the values pass 2 looks at, the same ones) stops
after pass 1, `waiting`. When some file waits, `src/fmt.rs` loads the
project as pass 1 left its files (no file read by Rust), checks it once
with the prom checker (`selfhost::typing_of`, the same session and cache as
before), and runs `fmt.phrased_of` on each waiting file, on threads, with
the typed flows of its own module (the flows of every module, in order,
cut by how many each declares: `format_of` and `flows_in` count them).
`phrased_of` reads the checker's log (`types_of`: each value's type by
where it starts and ends and its kind). Only where pass 2 would ask about a
value the checker typed `unknown`, or a name of an optional type that holds
`unknown` (the two cases `Refine` may change: a list or a table stays
one), does the file wait once more (`doubtful`): then, and only then,
`src/fmt.rs` loads the project with its trees, as it did for every typed
file before, computes lowering's types, and gives `fmt.phrased_with` the
places of the values that are lists, as `tests/fixtures/offline/held.prom`
of v0.12.0 and v0.15.0 needs (`p.next.errors[n]`, where `p` is a record
written without a type: the checker says `unknown`, lowering's types a
list of text).

**What the Rust trees did, kept.** Rust read the prom tree back into its
own (`ast_read`) before pass 1 and pass 2. A tree with syntax errors can
fail to read back, an unclosed text at the end of a flow, say, where the
parser and the reader disagree on where the last token ends; the file then
had an empty tree, so pass 2 changed nothing in it, and its project had no
types (the checker typed more flows than the trees had). `fmt.prom` does
what the reader checks, and nothing else (`unreadable`: a node starts where
a token starts and ends where one ends, the tokens counted past are there,
in the order `ast_read` reads them), for a file with syntax errors only,
and gives it no pass 2 and no flows.

**Deep values.** Flows run each other at most 1,000 levels deep (core.md
§5.10), and a walk with one flow per level of a value stops there; Rust
recursed on its stack. The walks of a whole value (`has_run`, `changes`,
`value_asks`, the reader's) are loops over a list of values; a chain of
operators (`a + b + c ...`, `x and y and ...`) is walked down its left side
in a loop, in `inside` and `collect`, each value patched in the order the
recursion took, and a dotted chain (`a.b.c`) is written in words in a loop.
A chain of 3,000 old calls joined by `+` and `and`, a `run` at its bottom,
and dotted chains of 2,000 fields give what the Rust version gave.

**Tested.** `tests/fmt.rs` and the goldens of `tests/fixtures/golden/`
unchanged: every existing case gives the same output; the cases of the new
file (its tokens, tree, check and formatting, in `fmt-*.txt`, `index.txt`,
`lexer.txt`, `parser.txt`, `trees.txt`, `checker.txt`) and the 16 checks
of a target in `selfhost/` (whose report lists the project's modules) were
written by v0.17.0's code with `selfhost/fmt.prom` added to its
`selfhost/`, so they are the Rust version's. The unit tests of
`src/fmt.rs` run the prom flows. Against v0.17.0's binary, on copies of the
repository and of the `.prom` files of v0.9.0, v0.12.0 and v0.15.0 (591
files): `prom fmt -` on every file, `prom fmt --check` on every file and
every folder, `prom fmt` writing every file in turn, then every top folder,
then `--check` again: 2,559 runs, the same exit codes, stdout, stderr and
files written. Then 60,000 copies of those files changed at random (lines
deleted, repeated, re-indented, old calls, symbols, `run`s, brackets,
quotes, tabs, `\r\n` and byte order marks put in), each on stdin, and
4,800 projects of one to four such files, each folder checked, each file
checked alone, and the folder written: no difference.

**Faster.** On `examples/`, files that need no types are read and rewritten
in one run each, with nothing read back into Rust; on `selfhost/`, every
file waits for types and is read once more by `phrased_of`, which costs
less than the reading back it replaces.

**Measured** on an Apple M1 Max, shared and heavily loaded (load average
16 to 40), release binaries of main (with PROM-137) and of this change
alternated in shuffled order, ms, best / median: 25 rounds for `prom fmt
--check` (copies of `examples/` and of main's `selfhost/`), 40 for `prom
fmt -`, 60 for the others.

| | main | PROM-147 |
|---|---|---|
| `prom fmt --check examples` | 8.5 / 10.9 | 7.4 / 8.7 |
| `prom fmt --check selfhost` | 58.0 / 62.3 | 43.6 / 50.8 |
| `prom fmt - < selfhost/parser.prom` | 37.0 / 40.2 | 32.7 / 36.5 |
| `prom check examples/shop` | 4.9 / 6.7 | 5.2 / 6.7 |
| `prom check selfhost` | 25.9 / 30.3 | 26.6 / 30.2 |

`prom test examples/shop` and `prom run examples/reply --offline` are
the same within the noise (best 5.9 / 6.2 and 5.2 / 5.2 ms). On `selfhost/` (every file waits for types),
the first pass of all files takes about 11 ms, the check about 20 ms, and
the second pass about 13 ms, most of it `parser.prom` read again.

**Size.** The binary: 12,224,320 → 13,267,648 bytes (+8.5%): the
machine code and typed program of `fmt.prom`'s 126 flows, more than the
Rust they replace. The seed (`stage0/seed/selfhost.seed`, which holds each
selfhost source with its tree): 1,549,446 → 1,998,587 bytes (+29%);
`scripts/refresh-seed.sh --check` reaches the fixed point. The playground
never formats, and since §6.66 it links only the selfhost flows it runs:
`prom_playground_bg.wasm` after `wasm-opt -Oz` 2,415,447 → 2,428,820 bytes,
732,041 → 737,526 with brotli (+0.7%; none of `fmt.prom`'s flows are in
it). `tools/wasm-vm` builds, and `scripts/wasm-vm.sh` gives what the
native build gives.

**Version.** The selfhost sources changed (a new module), so the key of
what `.prom-cache/selfhost/` keeps changed with their hash; no format
changed.

### 6.66. The playground links only what it runs (PROM-148)

The browser playground runs two flows of the selfhost programs:
`lexer.tokens_of`, which colors a file, and `checker.check_sources`,
which reads and checks one (§6.59). Its image (§6.63) still had every
flow of the selfhost programs and `selfhost.files` the text of every
selfhost source. So a selfhost program the playground never runs, such
as `prom fmt`'s rewriting (`selfhost/fmt.prom`, PROM-147: 3,087 lines),
made the module larger all the same: by 13%.

**Roots.** `linking::Target` has `roots`: flows by module and name. With
roots, `linking::build` finds each root's module and declaration
(`linking::roots_in`; a root that is not a flow is an error and stops
the build), and `tvm::linked::build` keeps only the flows the roots run,
at any depth (`linked::reachable`): it follows the flow each call runs
(`Flow::callees`), the only way one flow runs another in TIR. The kept
flows are made ready again as a program of their own, in their order
(`linked::pruned_program`, through `Runtime::program_of`), so their
calls are numbered among them, and that program is written (and, for a
target with machine code, compiled; no build asks for it yet). The type
table, the layouts and each file's declarations are still the whole
program's: the records the kept flows use are declared there, and the
types name them by module and declaration. `build.rs` gives roots only
for WebAssembly: `linking::PLAYGROUND_ROOTS`, `/lexer` `tokens_of` and
`/checker` `check_sources`. A native build links every flow, as before:
`prom` runs them all (in parts read when first needed since §6.70).

**No source text.** The playground never reads the text of a selfhost
source: the image has the declarations of each file, the program the
bodies of the flows, and the project they run in is never lowered or
shown in a message. `linking::write_files` now writes the path of each
`.prom` file with an empty text (`prom.toml` keeps its own, which the
project reads). `SourceFile::line_col` gives a place past the end of the
text as the end of the text, as `offset` already did, so a message that
would name a place in such a file cannot panic.

**Another flow.** In the playground, `selfhost::run_once` refuses a flow
that is not a root, with an error that says it is not built into the
playground, before it would look for its program and panic.
`selfhost::lexed`, `read_once` and `lenient_read_once`, which the
playground does not call, give that error there.

**What it saves.** A new selfhost file or flow the roots do not reach
adds only its declarations to the module. On main (361 flows), the
roots reach 356: `checker.check`, `calls.calls_of`, `parser.tree_of`,
`parser.lenient_read_of` and `parser.inner_of` are left out, 1,652 bytes
of the image; the text of the sources is 467,749 bytes. With PROM-147's
`fmt.prom` (486 flows), the roots reach 355 and the text is 602,616
bytes. `playground/build.sh`'s module (`wasm-opt -Oz`):

| `prom_playground_bg.wasm` | before | PROM-148 |
|---|---|---|
| main: bytes | 2,884,532 | 2,415,447 (-16.3%) |
| main: gzip -9 | 1,037,807 | 953,026 (-8.2%) |
| main: brotli -q 11 | 808,839 | 732,185 (-9.5%) |
| with PROM-147: bytes | 3,260,629 | 2,425,673 (-25.6%) |
| with PROM-147: gzip -9 | 1,146,730 | 958,754 (-16.4%) |
| with PROM-147: brotli -q 11 | 888,777 | 736,564 (-17.1%) |

With PROM-147 the module is then 10 KB larger than main's with
PROM-148, where it was 376 KB larger without it.

**Compared.** The module of main and of PROM-148, and the same two with
PROM-147, in Node 24: the colors, Check (with the documents of the
file's folder and without), Test, the list of flows and a run of the
first flow of all 158 `.prom` files of the repository (159 with
`fmt.prom`), each alone in one module, and Check of `if` blocks nested
196 and 197 deep (checked, and too deep for the prom checker): the same
bytes. `scripts/wasm-vm.sh` and `playground/test-depth.sh` pass.
`tvm::linked`'s test `a_program_linked_with_roots_has_what_they_run`
builds the program with the playground's roots, reads it back as the
playground does and checks that each call of each flow finds its flow
there, that the roots are there, and that fewer flows are.

**Version.** The image's format is still 4, `selfhost.files`' layout and
the seed's are unchanged; a native build links the same bytes as before.


### 6.67. A smaller native `prom`, as built (PROM-149)

"Rust is the floor" holds for size too. On main (with PROM-147's
`fmt.prom`), the selfhost programs (§6.50) were 4.9 MB of the 12.0 MB of
a stripped `prom` for aarch64-apple-darwin: their machine code (1.76 MB),
their image (1.15 MB, of which the TIR of their flows 0.61 MB and its
registers 0.28 MB), their trees (1.39 MB) and the text of their sources
(0.60 MB). Most of the data is never read by a native `prom` on its usual
paths, and the machine code repeated the rare paths of every drop of a
block inline, for every type.

**Who reads what.** Traced over every command of the test fixtures and
examples (`check`, `test`, `run` on every engine, `fmt`, `tokens`, `ast`,
the projects with errors): the trees (`selfhost.ast`) only through
`selfhost::whole`, the project with every tree, which only a run that
leaves the typed engines needs (`PROM_SELFHOST_LINKED=0`, blocks counted
in a debug build) and tests; the text of the sources only to show a place
in them (never) and through `whole`; the TIR of a flow whose machine code
is linked only when it fails or runs an instruction through the kernel
(never); its registers, by contrast, whenever Rust enters a flow
(`t_enter`) or a kernel function reads its frame (`t_kernel_on`): a dozen or so
flows a command. What is kept apart from the TIR (`Apart`, §6.52), the
type table, the layouts, the flows' entries, the declarations and their
names are read on every run, as before.

**Packed.** `cache::pack` packs bytes with raw deflate (`miniz_oxide`,
already in the lock file through `ureq`, decompression only in `prom`):
a magic word, the length unpacked, then the deflate stream at the highest
level, the same bytes on every machine. `unpacked` gives them back in
memory aligned to 8 that is kept for the process (registers are used in
place there), and bytes that are not packed as they are (the empty files
of `prom-stage0`, the playground's). For a native build `build.rs` packs:

- the trees, `selfhost.ast` (`selfhost::prebuilt` unpacks them the first
  time `whole` is made);
- the texts, a new `selfhost.text` (`linking::write_texts`, every path
  and text in order): `selfhost::sources()` unpacks them the first time a
  text is asked for. `SOURCES` with `include_str!` is left only in
  `prom-stage0`, which reads the sources; `prom` has `PATHS` and the text
  of `prom.toml`, which loading the project reads. The project the linked
  program runs in is made with empty texts for its `.prom` files, each
  then given its text later (`SourceMap::set_later`): `SourceFile::text()`
  (the field is private now) calls `selfhost::text_of`, which unpacks the
  texts once. A message that names a place in a selfhost file shows it as
  before;
- the TIR of every flow, in the image, when every flow has machine code
  (`linked::write` with `pack`; `tvm::linked::build` asks for it when the
  code was made): what is kept apart from each flow's TIR comes first,
  with its registers written short (`compact_slot_bytes`: the count, then
  each register's offset and type, its size being its type's), then the
  TIR of every flow, packed (`linked::Packed`, unpacked the first time a
  flow needs its TIR, `Part::Packed`). A program without code (the
  playground, a build without `native`), whose typed VM reads every
  flow's TIR, is written as before, each flow's TIR, registers and what is
  kept apart one after the other, and read where it is; the playground's
  reader refuses a packed program. The image's format is now 5.

**Drops.** A drop of a block (`Gen::release`) had, inline, the decrement,
the free of a block held once (for a small boxed record, its fields
dropped and the block put on the arena's list, §6.20), the atomic
decrement of a block shared between threads with its fence, and the free
after the last of those: about 25 instructions with the moves of its
eight blocks' edges, at each of about 2,100 places. Now only the usual
case is inline: a null address, an immortal count first for the types
whose blocks often are (§6.33), and a count above 1 taken down by one;
anything else calls the kernel's `k_release` (`K::Release`, the slot of
`K::Free`, which nothing else called): one function for every type, which
takes the count down as `value::count::release` does and frees the block
with its last (`k_free`, then `Layouts::free_released`). Copies
(`Gen::retain_at_as`) stay inline: their rare paths are only an atomic
add, and calling the kernel there instead made the code 13 KB larger (the
registers the call does not keep, saved and loaded around it). The inline
free of small records (`Gen::free`, `INLINE_PTRS`) is gone: measured, it
was 24 KB of the code, and the bench programs that free records most
(`records`, `descend`, `lists`) run as fast without it.

**What it saves.** aarch64-apple-darwin, release, stripped as released:

| Part | main | PROM-149 |
|---|---|---|
| `prom`, stripped | 12,028,208 | 10,046,832 (-16.5%) |
| machine code (`selfhost.code`) | 1,757,156 | 1,604,532 (-8.7%) |
| image (`selfhost.image`) | 1,152,263 | 604,291 (-47.6%) |
| of which the TIR | 606,598 | 268,581 packed |
| of which the registers | 278,084 | about 68,000, short |
| trees (`selfhost.ast`) | 1,394,992 | 594,918 packed (-57.4%) |
| source text | 603,616 | 109,496 packed (-81.9%) |

The decompressor and the new code add about 18 KB of Rust. The machine
code has 397,468 instructions instead of 435,604: 1,509 atomic adds
instead of 3,600 and no fence (the drops' rare paths), 13,829 calls
instead of 14,029. The browser playground's module (`playground/build.sh`,
`wasm-opt -Oz`) is unchanged: 2,428,820 bytes and 737,526 with brotli -q
11 on main, 2,428,892 and 737,162 here (gzip -9: 959,719 and 959,794).

**Compared.** Release builds of main and PROM-149, alternating, 20 runs
each (min / median, ms; `same` compares what each prints):

| | main | PROM-149 | same |
|---|---|---|---|
| `check examples/shop` | 4.5 / 5.1 | 4.4 / 5.0 | yes |
| `test examples/shop` | 5.0 / 5.7 | 4.9 / 5.7 | yes |
| `run examples/reply --offline` | 4.4 / 5.1 | 4.7 / 5.2 | yes |
| `fmt --check examples` | 6.1 / 6.4 | 5.9 / 6.7 | yes |
| `fmt --check selfhost` | 44.6 / 46.4 | 44.7 / 45.7 | yes |
| `check selfhost` | 24.2 / 25.1 | 24.0 / 25.0 | yes |

`run` again, 100 runs each, with main, the data alone packed, the drops
alone and both: 4.17 / 4.55, 4.23 / 4.57, 4.23 / 4.58 and 4.25 / 4.57 ms
(10th percentile 4.31, 4.33, 4.37 and 4.31): the same. `check --no-cache
selfhost`, 30 runs: 28.7 / 29.1 against 28.2 / 29.0 ms. The bench
programs on `native` (`records`, `lists`, `tables`, `text`, `choices`,
`scan`, `descend`, `names`, `fib`) print the same and take the same time
within 1%. Off the usual paths, unpacking costs about 5 ms the first time:
`PROM_SELFHOST_LINKED=0 prom check --no-cache examples/shop` 48.2 → 52.0 ms
(median).

**Checked.** The goldens are unchanged; `scripts/refresh-seed.sh --check`
holds (the seed is the trees and types, which this does not change);
`scripts/native-smoke.sh`, `scripts/wasm-vm.sh` and the whole test suite
pass. `cache::pack`'s test packs and unpacks, refuses bytes cut short and
passes bytes that are not packed through; `tvm::tests`' linked project is
now written packed, so every flow there is read from a packed TIR and
short registers on the typed VM, while `keep_tests`' is written as the
playground's.

**Left for later.** What the code still repeats, as estimated before this
change (the counts of instructions are of the 1.60 MB now): 13,829 calls
with their arguments and the registers saved around them (the largest
part, about 300 KB); the failure paths (unwinds, about 110 KB); TIR
inlining (about 120 KB); frames' loads and stores; switches (about
56 KB); the copies' inline counts, 1,509 places of about 10
instructions (about 60 KB), and what is left of the drops inline, 2,091
places of about 8 (about 65 KB), which a helper that keeps every register
(a "preserve all" convention) could shorten without the spills that made
the kernel call larger for copies.


### 6.68. `prom lsp`'s answers written in prom, as built (M10 T2, PROM-150)

The second tool M10 moves: what the language server answers, go to
definition, hover, the symbols of a file and completion, 1,715 lines of
Rust in `src/lsp/analysis.rs`, is now `selfhost/lsp.prom`, a module of the
selfhost project compiled into `prom` with the front end (§6.50, §6.57)
and run on its machine code. Every answer is the same, place for place.

**What moved.** All of the analysis. Where a name is declared (spec/core.md
§2.3: `use ... as`, a module's short name, a type or flow of the file then
of the only module that has it, a document of the file or of the project,
the question a test names through its flow, a flow or a module), the type
of a value as far as the tree tells (`infer`, with its depth of 24, the
built-ins' types by name, `optional` and the element of a list), the names
with a meaning in a declaration (`walk_declaration`, in the order the Rust
walker took them), the one at a place (the shortest, counted in bytes of
UTF-8 as the Rust spans were, `span_size`; the first written of those),
the texts of hover (records, choices with their answers' fields, flows
with their inputs, `gives` and questions, questions with their model and
documents, fields, inputs, variables, answers, modules, documents and
models), the symbols of a file with their ranges, and completion (fields
after `x.`, the flows and types of a module, the answers after `when x
is` and `pretend q is`, flows after `run` and `hand over to`, types,
models and documents on an `ask` line, else the names in scope, the
phrase words, flows, modules, types and keywords, each label once).
Labels are written as `prom` writes them (`label_text`: a plain name as
it is, else quoted, `\u{X}` for a control character), descriptions as
JSON writes them (`json_quote`).

**On the parser's trees and tokens.** The Rust analysis worked on the Rust
tree that `src/ast_read.rs` read back from the prom parser's (§6.60),
which has the place of every name. `lsp.prom` works on the prom parser's
tree as the parser made it (`parser.file_read`). A node has where it starts
and ends; the name inside it is a token the reader of the tree counted
from the node's first token (`token_at`, `real_after`: only the tokens that
hold text, an empty prompt left out), and it ends where `token_end`
measures it in the line (a name over letters, digits, `_` and marks, a
number, a text to its closing quote or to the end of its line, a prompt
to the next token), as `ast_read` measured it. A place is a line and a
column in characters, kept as one number (`line * 2^32 + col`), so places
compare as the byte offsets did. A tree with syntax errors that `ast_read`
could not read back was an empty tree for the server: `lsp.prepared_of`
tells such a tree with `fmt.unreadable` (§6.65), and its module has no
names. Only the declarations whose range holds the place, and in a flow
only the statements whose range does, are walked: the Rust walker went
over the whole file and kept what held the place, and every name of a
declaration or statement is inside its range.

**What stays in Rust, and why.** `src/lsp/mod.rs` keeps the protocol, for
which prom has no words: JSON-RPC over stdin and stdout (`lsp_server` and
its threads), the messages (`lsp_types`, `serde_json`), the open files and
their unsaved text, the pause after an edit, the check of each project
with an open file and the diagnostics it publishes (the prom checker's,
as before), URIs and paths. `src/lsp/pos.rs` keeps positions: an editor
counts columns in UTF-16 code units, and prom has no code of a character
to count them with. A position becomes a byte offset there, then a place
(`SourceFile::line_col`), and a place becomes a byte offset again
(`SourceFile::offset`). `src/lsp/answers.rs` (334 lines) makes the project
the flows take, runs them (`selfhost::lsp_run`) and turns what they give
into the protocol's values; it decides nothing. What the flows give is
flat where it is large: the symbols of a file (`lsp.outline`) and what
completion offers (`lsp.offered`) as a list of texts and a list of
numbers, which crosses into Rust faster than records. A flow that fails
(never but for a bug, or a `use` with no module, where the Rust analysis
panicked) is answered with nothing, as a panic was.

**The project, made typed once a check.** Each request is given the
project as it was last checked (`lsp.workspace`: each module's path,
short name, text, lines and what `parser.read_of` gave for it, whether
its tree reads, the signatures of its flows, the documents and the
models). Made typed again for every request, that would be the selfhost
project's trees on every hover. So the runs of `lsp.prom` keep what they
are given among the crossings of the selfhost programs' runs
(`Runtime::keep_given`, `Session::keeping_given`; as for what a run gives
back, only lists and tables at the top or right inside are kept, §6.40):
`prepared_of`, run once per check, makes the modules typed and works out
what does not change until the next check (which trees read, and the
signature of every flow, which symbols, hover and completion show), and
every request after it finds all of it, given the same values. A request
then converts only the record around them and its place. The server's
loop runs on a thread with 512 MB of stack (`selfhost::on_large_stack`),
as the check already did, so the selfhost programs run on it as they are,
without a thread of their own for each check and request.

**And the protocol, faster.** Two things every request paid for in Rust:
the path of the file (`canonical`, calls to the file system) is now kept
for each open file, and where the lines of each module start is worked out
once per check (`Analysis::line_index`) rather than for each request.

**The playground leaves the tools out.** The browser playground runs two
flows (§6.66); `fmt.prom` and `lsp.prom` it never runs, yet their
declarations and types were in its module (with `lsp.prom`, 15 KB more).
`linking::PLAYGROUND_LEFT_OUT` names them: for WebAssembly, `linking::build`
checks the selfhost project again without them (none of the playground's
flows uses them; the build stops if that check has a problem), and makes
the playground's program, declarations and list of files from that
project. `Selfhost::fmt` and `Selfhost::lsp` are `None` there. A native
build is unchanged.

**Tested.** The goldens of `tests/fixtures/golden/` unchanged: `lsp.txt`,
`lsp-analyses.txt`, `lsp-published.txt` and `lsp-trees.txt` give the same
(the trees the last two hash are read back by the test, as the server
did), and the unit tests of `src/lsp/` ask the prom flows what they asked
the Rust analysis, and that none fails. The cases of the new file (its
tokens, tree, check and formatting, in `index.txt`, `lexer.txt`,
`parser.txt`, `trees.txt`, `fmt-*.txt`) and the checks of the 17 targets
in `selfhost/` (whose report lists the project's modules), in
`checker.txt`, were written by main's code with `selfhost/lsp.prom` added
to its `selfhost/`. The browser playground's module
(`playground/build.sh`'s, in Node 24) gives the same colors, Check, Test,
list of flows and run of the first flow as main's on all 163 `.prom` files
of the branch, each alone; `scripts/wasm-vm.sh`,
`scripts/native-smoke.sh`, `scripts/refresh-seed.sh --check` and the whole
test suite pass. Against main's binary, driving `prom lsp` over stdio,
every `.prom` file of the repository and of v0.9.0, v0.12.0 and v0.15.0
(591 files) opened alone: its symbols, and hover, definition and
completion at every boundary of a word, inside each word, at the end of
each line and past it, and past the end of the file: 4,505,814 answers,
every one the same. Then 1,200 copies of the files of the repository
changed at random (cut, fragments of prom and garbage put in, parts
deleted), opened as unsaved text, with their symbols and 150 places each:
399,306 answers, every one the same (with, in the same sessions, the files
themselves again, `selfhost/lsp.prom` among them: 3,445,752 more).

**Measured** on an Apple M1 Max shared with other work (load average 20
to 180), release binaries of main and of this change, alternated.
`prom lsp`'s own processor time for a request (over 3,000 requests on
`examples/shop/shop.prom`, 1,000 on `selfhost/parser.prom`, less a
session of one; the median of three alternations), µs:

| | `shop.prom` main | PROM-150 | `parser.prom` main | PROM-150 |
|---|---|---|---|---|
| hover | 34.5 | 17.1 | 186.7 | 19.2 |
| definition | 32.3 | 18.5 | 179.4 | 26.5 |
| completion | 61.4 | 55.1 | 425.4 | 301.3 |
| symbols | 52.5 | 39.4 | 775.4 | 653.9 |

Hover and definition walk only the declaration at the place, where the
Rust analysis walked the whole file. Opening each file of `examples/` and
asking 40 hovers (4 rounds): the first answer, which waits for the check,
0.61 / 0.56 ms against 0.46 / 0.45, the others 41 to 44 µs at the median
against 27 (99th percentile 97 to 114 against 81 to 84). A scripted
session over `selfhost/` and `examples/` (22 files, 6 rounds: open,
symbols, hover, definition and completion at 60 places, then 5 keystrokes
each followed by completion), wall time, median and total, ms:

| | main | PROM-150 |
|---|---|---|
| hover, `selfhost/` | 0.134, 562 | 0.058, 255 |
| definition, `selfhost/` | 0.133, 568 | 0.049, 217 |
| completion, `selfhost/` | 0.310, 1,264 | 0.280, 1,083 |
| completion, `examples/` | 0.086, 385 | 0.090, 414 |
| symbols, `selfhost/` | 0.649, 48 | 0.674, 48 |
| open and symbols, `selfhost/` | 58.7, 3,622 | 45.1, 2,795 |
| keystroke and completion, `selfhost/` | 58.6, 17,668 | 45.1, 13,692 |

A check after an edit no longer reads every tree back into Rust (it gives
the reads to `prepared_of` instead): 23% less on the selfhost project.
Other commands are unchanged (`ab5`, 20 rounds, best / median, ms):
`check examples/shop` 5.1 / 5.9 and 5.1 / 5.9, `test examples/shop` 5.6 /
6.5 and 5.8 / 6.5, `run examples/reply` 5.2 / 5.8 and 4.9 / 5.7, `fmt
--check examples` 6.4 / 7.0 and 6.6 / 7.0, `fmt --check selfhost` 45.8 /
47.3 and 45.8 / 47.6, `check selfhost` 24.9 / 25.9 and 24.7 / 26.4, with
the same output.

**Size.** `prom` for aarch64-apple-darwin, stripped: 10,046,824 →
10,674,168 bytes (+6.2%), the machine code and typed program of
`lsp.prom`'s 146 flows, more than the Rust they replace. The seed: 1,998,587
→ 2,454,786 bytes, and `scripts/refresh-seed.sh --check` reaches the fixed
point. The playground's module (`wasm-opt -Oz`) is smaller, `fmt.prom`'s
declarations gone with `lsp.prom`'s: 2,428,892 → 2,415,602 bytes, gzip -9
959,794 → 953,207, brotli -q 11 737,162 → 731,522 (-0.8%).

**Version.** The selfhost sources changed (a new module), so the key of
what `.prom-cache/selfhost/` keeps changed with their hash; no format
changed.


### 6.69. `--estimate` written in prom, as built (M10 T3, PROM-151)

The third tool M10 moves: what `prom run --estimate` and `prom test
--estimate` work out (spec/core.md, "Estimating a run"), 386 lines of
Rust in `src/estimate.rs`, is now `selfhost/estimate.prom`, a module of
the selfhost project compiled into `prom` with the front end (§6.50,
§6.57) and run on its machine code. The output is the same, byte for byte.

**What moved.** The estimate itself. On the trees of the prom parser and
the flows each flow runs as the prom checker finds them (`checker.calls_of`,
which `estimate.asks_of` runs itself; `asks_with` takes them as an
executable made by `prom build` carries them, §6.58): the questions
reachable from the flow, each flow once, in the order they are met, with
the values passed on by name; for each question, whether it is in a loop,
whether a test pretends it, its model (`using`, else `default`; none when
`prom.toml` has no such model), its prompt, the documents `with` names (of
the file, else the only one of the project with that key, or
`module.name`, as the runtime finds them), the values it is about (a name
and its fields, or every input of the flow) and whether each is known
before the run, the schema of its answer, the smallest answer of that
shape, and their tokens (characters ÷ 4, rounded up); then
(`estimate_of`) the input tokens of each question, and the totals per
model priced with each provider's table: the questions, the input tokens,
the output from the smallest answers to the provider's limit times the
questions, the low and high cost, and the total of the models with a
price.

**The schema, as a run sends it.** The input of a question counts its
schema, so `estimate.prom` writes it as the runtime writes the one it
sends: the shape of the written type (`shape_of`, as `Runtime::schema_in`
builds it: text, numbers, yes/no, lists, tables, `one of`, choices with
their descriptions, records and choices with fields resolved in their
declaring module, a record or a choice met again inside itself pointing
back to the one around it), the records met again named for `$defs` in
the order they are met (`named_in`, as `find_again`), and the JSON as
`serde_json` writes it (`json_of`, `schema_text`: keys sorted, no spaces,
a key set twice set in its place, texts escaped as JSON escapes them,
each key quoted once). The smallest answer (`smallest_of`) is the Rust
one: the shortest answer of a choice, or option of a variant, in bytes,
the first of those. `estimate::tests::schemas_are_the_ones_a_run_sends`
compares the schema written here with the one `provider::request` sends
for every question of every flow of the examples and the test fixtures
(each folder with a `prom.toml` as a project, every other file alone) and
of a project made for the shapes those have few of (choices with fields
and descriptions, optional fields, types of other modules by `use ... as`
and by name, lists of lists, quotes, backslashes, tabs and letters beyond
ASCII): 96 questions, every schema the same, character for character.

**What stays in Rust, and why.** `src/estimate.rs` (440 lines, and the
test) gives the flows the project (`Session::project_value_listing`, as
`calls_of` had it but for the files under the folder, which only its
problems read: the documents stand for them, and the folder is not
listed), the models and where each estimate starts, and does what prom
cannot: it reads the documents a question is given (files; one that
cannot be read is left out, as before), writes the values known before
the run as a run sends them (JSON, from `--input` or a test, which prom
has no type for: the value at a path is looked up in the JSON, and the
text is `provider::request_texts`, which `request` now uses too) and
counts the characters of those texts, and reads the price tables of the
providers (programs that answer in JSON; asked once each, in the order
their models are met, now before the totals rather than after the
questions are printed: the output is the same). Which tests reach a
question without `pretend`, and their inputs and pretended questions,
are still `testing::run_tests_in` and `testing::plan`: the test runner,
on the Rust tree the runtime runs. `src/cli/mod.rs` prints, the amounts
of money as before (four decimals, or two significant digits below 0.01:
a number written with a given count of decimals, which prom has no words
for). What `estimate_of` is given is small (two counts of characters and
two of tokens a question), so the texts cross into prom once, as the
project.

**And faster where no test asks.** `prom test --estimate` on a project
where no test reaches a question without `pretend` no longer asks the
checker for the calls of every flow, which it never used: on `selfhost/`
80.3 / 95.4 ms became 30.7 / 36.4 (best / median; the processor time 144.6 ms, now 48.7).

**The playground leaves it out.** `estimate.prom` joins `fmt.prom` and
`lsp.prom` in `linking::PLAYGROUND_LEFT_OUT`: the playground never
estimates, and none of its flows uses it. `Selfhost::estimate` is `None`
there.

**Tested.** The goldens of `tests/fixtures/golden/cli/` for `--estimate`
unchanged (`estimate-support`, `estimate-billing`, `estimate-tests`,
`estimate-tests-support`), and `tests/answers.rs` and `tests/cli.rs`
(prices from a stand-in provider, an executable made by `prom build`
saying what `prom run --estimate` says). The cases of the new file (its
tokens, tree, check and formatting, in `index.txt`, `lexer.txt`,
`parser.txt`, `trees.txt`, `fmt-*.txt`) and the checks of the targets in
`selfhost/` (whose report lists the project's modules), in `checker.txt`,
were written by main's code with `selfhost/estimate.prom` added to its
`selfhost/`. Against main's binary: `run --estimate` on every `.prom` file
of the repository and of the examples, tests and `selfhost/` of v0.9.0,
v0.12.0 and v0.15.0 (alone, or in its project), without `--flow` and with
each of its flows, with no input, a text, `--input` objects made of the
file's words (with fields nested, with a key no input has) and a plain
text, with and without `--no-cache`, and `test --estimate` on each file
and folder, each under five setups of providers (none; the real
`anthropic` and `claude-code`; three stand-ins whose price tables have no
limit, no date, `per_tokens` 0, other currencies, a model missing, a price
that is not a number, or are not JSON): 56,855 runs, every one the same
bytes and exit code. Then 2,144 copies of the files of the
examples and fixtures broken at random (cut, fragments of prom put in,
parts deleted), each in its folder, under two setups: 78,012 runs,
the same. `scripts/refresh-seed.sh --check`, `scripts/wasm-vm.sh`,
`scripts/native-smoke.sh` and the whole suite pass.

**Measured** on an Apple M1 Max shared with other work, release binaries
of main and of this change, alternated, 80 rounds, each command with
`--estimate` and the real `anthropic` provider's prices, best / median in
ms (and the median processor time of the process):

| | main | PROM-151 |
|---|---|---|
| `run shop.prom` | 7.3 / 10.1 (8.38) | 7.6 / 9.9 (8.43) |
| `run support.prom --input ...` | 7.8 / 10.9 (9.32) | 8.0 / 11.1 (9.02) |
| `run support.prom --no-cache` | 8.2 / 11.4 (9.32) | 8.4 / 11.3 (9.78) |
| `run invoice.prom` | 8.1 / 10.7 (8.85) | 7.7 / 11.1 (8.79) |
| `run moderation.prom` | 7.7 / 10.7 (8.65) | 7.7 / 10.4 (8.59) |
| `run faq-bot.prom hi` | 7.4 / 10.5 (8.56) | 7.2 / 10.2 (8.22) |
| `test examples/support` | 8.9 / 11.7 (10.32) | 9.1 / 12.1 (11.10) |
| `test examples/shop` | 5.4 / 7.2 (6.41) | 5.1 / 7.3 (6.31) |
| `run selfhost/lexer.prom --flow tokens_of` | 79.7 / 95.0 (141.4) | 78.6 / 92.6 (142.5) |
| `test selfhost` | 80.3 / 95.4 (144.6) | 30.7 / 36.4 (48.7) |

Other commands are unchanged within the noise (`ab5`, 20 rounds, best /
median, ms, main then this change): `check examples/shop` 4.6 / 5.2 and
4.6 / 5.3, `test examples/shop` 5.1 / 5.6 and 5.3 / 5.8,
`run examples/reply` 4.7 / 5.4 and 4.6 / 5.4, `fmt --check examples` 5.9 /
6.6 and 6.3 / 6.7, `fmt --check selfhost` 50.4 / 52.4 and 50.8 / 53.0,
`check selfhost` 28.9 / 30.7 and 29.0 / 30.9, with the same output. Every command
links 37 more flows of the selfhost programs when it starts (670 instead
of 633), as it did for `lsp.prom`'s; what `PROM_TYPED_STATS` shows of it
(the linking and the reading of the typed program, 0.3 ms) differs by less
than its noise.

**Size.** `prom` for aarch64-apple-darwin, stripped: 10,674,168 →
10,938,384 bytes (+2.5%), the machine code and typed program of
`estimate.prom`'s 37 flows, more than the Rust they replace. The seed:
2,454,786 → 2,604,760 bytes, and `scripts/refresh-seed.sh --check` reaches
the fixed point. The playground's module (`wasm-opt -Oz`), which leaves
the new module out: 2,415,602 → 2,415,886 bytes (+284: `request_texts`
and the new field), gzip -9 953,208 → 953,244, brotli -q 11 736,071 →
731,049 (−0.7%).

**Version.** The selfhost sources changed (a new module), so the key of
what `.prom-cache/selfhost/` keeps changed with their hash; no format
changed.


### 6.70. A command links only what it runs (PROM-152)

"Rust is the floor" holds for start-up too: what every `prom` command
pays before it runs must not grow with each tool moved to prom. Until
now, every command put in place every flow of the selfhost programs
(§6.50) when the front end first ran: 670 flows with PROM-151's
`estimate.prom`, where 361 were enough before PROM-147's `fmt.prom`,
though `check`, `test` and `run` never run a flow of `prom fmt`, of `prom
lsp`'s answers or of `--estimate`. PROM-151 measured every command's
median 0.1 to 0.2 ms behind.

**What start-up did.** Each step of putting the program linked into prom
in place, repeated 300 times in one process (best, µs; Apple M1 Max shared
with other work), and `samply` over 300 runs of `prom check
examples/shop`:

| | 36b50dd (361 flows, 214 types) | main (670 flows, 307 types) |
|---|---|---|
| reading the typed program (`tvm::linked::read`) | 54 | 88 |
| of which the layouts of the types | 28 | 40 |
| of which the flows' entries and their `Flow`s | 23 | 42 |
| putting the machine code in place (`tnative::linked::read`) | 38 | 63 |
| of which each flow's entry, constants and texts | 35 | 57 |
| the project of the declarations (`load_selfhost`, threads started) | 30 | 30 |

Two steps grew with the number of flows, by about 70 ns a flow each:
making each flow's `Flow` (its entry decoded, its TIR and registers left
to be read, its place in `Program::by_decl`), on a thread of its own while
the project is made, which the first run waits for; and making each
flow's `Env` (the pool of its constants, its texts, its callees), on
another. With the pages of the binary their bytes are in, the 309 flows
of the tools cost every command about 0.16 ms of work, half of it on the
way of the first run. Nothing else does: a file's declarations are decoded
when first asked for (§6.53), a flow's TIR when it fails (§6.67), its
registers when it is first entered, and the machine code is where it was
linked. The layouts are those of the whole type table, which the tools'
records made larger too (what is left; see below).

**Parts.** `tvm::linked::build` now links the program in parts
(`Linking::Tools`). The selfhost files that are tools, `linking::TOOLS`
(`estimate.prom`, `fmt.prom`, `lsp.prom`; `PLAYGROUND_LEFT_OUT` is the same
list), are found among the modules. The first part has every flow of the
other modules and every flow they run, at any depth (`linked::closure`):
all a check runs, 361 flows. Every other flow goes in the part of the set
of tools that run it, the parts in the order of those sets read as
numbers (`linked::parts`): 37 flows only `--estimate` runs, 93 only
`prom fmt`, 141 only `prom lsp`, 5 that `prom lsp` and `--estimate` run, 33
that `prom lsp` and `prom fmt` run. The program is made again with its
flows in that order (`ordered_program`, as the playground's pruned one is)
and written with, for each part, how many flows, where their bytes start
among what is kept apart and among the TIR, and their entries
(`linked::write`); the tables of the machine code likewise
(`tnative::linked::compile`), the code itself one block as before. A flow
runs only flows of its own part, of the first, or of a part of more tools
(whatever runs a flow runs the flows it runs): of a later part, never of
an earlier one but the first, which the tests check.

**Read when needed.** `Program::flows` is a `Flows`: the first part's
flows, read with the program, then a `linked::Tail` whose parts are each
a `OnceLock`, read the first time one of their flows is asked for
(`Flows[k]`: the first part's flows indexed, else a call). The machine
code is the same: `Native` has a `NativePart` for the first part, made
with the program as before, and a `NativeTail` of `OnceLock<NativePart>`,
each made the first time an `Env` of its flows is needed (`Native::env`,
`call`, `insts`). A part's callees outside it are found through
`Native::env`, which makes their part first; since a part only runs
later parts (or the first), no part waits for one that waits for it, and
each `OnceLock` makes its part once, on whichever thread needs it first
(`prom lsp` and the test suite run flows on several threads).
`Flows::index_of` finds a flow's number from its address in its part. A
flow is found by its declaration without reading its part: with more than
one part, the image has every flow by module and declaration, sorted, in
words of a fixed size, searched where they are (`linked::flow_at`), and
nothing is made of it at start; a program of one part (the playground's)
has none and puts its flows in a `DeclMap` as before. The typed VM makes
ahead the operations of the first part's flows only (`ops_ahead`; a build
without `native`), the others' when they first run. A part read later that
is not whole stops the process, as a damaged binary would; the first is
checked as before. `PROM_TYPED_STATS` says when a part is read (`typed: 93
more flows linked into prom, read in 18 us`, `typed-native: 93 of 93 flows
compiled (93 linked into prom)`); its first lines count the first part.
The image's format is 6.

So `check`, `test` and `run` read the 361 flows they run, as before
PROM-147; `prom fmt` 126 more (its part and the one it shares with `prom
lsp`), `--estimate` 42, `prom lsp` 179, when it first needs them. A tool
moved to prom from now on adds to the start-up of the commands that run
it only. What a tool's run pays for its flows being in later parts is a
lookup of their part when Rust reaches one of them (from the kernel, or
to enter one): `fmt --check selfhost` runs about 0.3% more instructions,
in the same time.

**Registers.** Reading a flow's registers when it is first entered
(§6.67) took the generic reader of numbers; `read_compact_slots` now
reads them in a loop of its own, one byte for the usual number: a check
of `examples/shop` reads 2,728 registers of 24 flows, in 20 µs instead of
32.

**What it saves.** In the process, as above:

| best of 300, µs | 36b50dd | main | PROM-152 |
|---|---|---|---|
| reading the typed program | 54 | 88 | 64 |
| of which the layouts | 28 | 40 | 33 |
| putting the machine code in place | 38 | 63 | 41 |
| in all | 92 | 151 | 105 |

Release builds of 36b50dd (before PROM-147), main and this change,
alternated at random, 100 runs each (`ab.py`, outputs compared with the
paths made the same: the same everywhere): the time of the process, its
10th percentile and median in ms; its processor time (user and system,
median, ms); and the instructions it retired, the fewest of 30 runs
(millions, `/usr/bin/time -l`), which the machine's other work disturbs
least:

| | 36b50dd | main | PROM-152 |
|---|---|---|---|
| `--version` | 3.90 / 4.37, 2.70, 20.26 | 3.87 / 4.38, 2.67, 20.26 | 3.94 / 4.37, 2.68, 20.22 |
| `check` of a one-line file | 4.28 / 4.98, 3.77, 25.41 | 4.47 / 5.10, 3.98, 26.44 | 4.43 / 5.03, 3.81, 25.72 |
| `check examples/shop` | 4.54 / 5.00, 3.85, 26.47 | 4.61 / 5.23, 4.00, 27.31 | 4.52 / 5.14, 3.94, 26.49 |
| `test examples/shop --offline` | 5.00 / 5.58, 4.70, 30.19 | 5.11 / 5.74, 4.84, 31.13 | 5.06 / 5.56, 4.65, 30.32 |
| `run examples/reply --offline` | 4.55 / 5.08, 4.02, 27.03 | 4.65 / 5.25, 4.27, 27.89 | 4.55 / 5.01, 4.02, 27.17 |
| `check examples/support` | 28.06 M | 29.00 M | 28.31 M |
| `fmt --check examples` | 7.78 / 8.54, 13.97, 65.42 | 6.09 / 6.69, 9.92, 47.34 | 6.00 / 6.64, 9.55, 46.54 |
| `check selfhost` | 29.81 / 30.88, 35.96 | 29.75 / 31.07, 36.15 | 29.69 / 31.39, 36.29 |

`check`, `test` and `run` are back where they were before PROM-147 within
the noise of the time, and within 0.1 to 0.3 million instructions (1%):
the layouts of the larger type table (below). The layouts are read
faster too: the names of fields and options, which were checked as UTF-8
one by one, are written in one text, checked once (`Layouts::write`,
`Names`): 37 → 33 µs.

**What is left.** The type table is still the whole program's: the tools'
records are in it, and the layouts of its 307 types are read at start
(33 µs, against 28 for 214). Reading them a part at a time would mean
numbering the types anew, per part, in the TIR, the layouts and the
machine code; left for when more tools make it worth it.

**Size.** `prom` for aarch64-apple-darwin, stripped: 10,938,392 →
11,004,664 bytes (+0.6%): the table of flows by declaration (8,040 bytes
of the image, 788,962 → 795,904), and the Rust of the parts, with what it
moves in LLVM's inlining (the text 5,708,384 → 5,749,068 bytes); the
machine code is the same size (2,110,452 → 2,110,408 bytes, its flows in
another order). The browser playground's module (`wasm-opt -Oz`), whose
program has one part and no table (its reader leaves the parts out):
2,415,886 → 2,416,695 bytes, gzip -9 953,242 → 953,745, brotli -q 11
732,730 → 732,417.

**Checked.** The goldens are unchanged. Against main's binary, with outputs
compared byte for byte (paths made the same): `check`, `fmt --check`,
`tokens` and `ast` of every `.prom` file of the examples, the test
fixtures and `selfhost/`, `test`, `test --estimate` and `fmt --check` of
every example and `run` (offline, and with `--estimate`) of each example
file, then `check`, `test` and `run` of the examples on every engine
(`native`, `vm`, `vm-dyn`, `native-dyn`, `tree`) and with
`PROM_SELFHOST_LINKED=0`: 1,042 commands, the same. `prom lsp` driven over
the 151 `.prom` files of the examples, fixtures and `selfhost/` (symbols,
and hover, definition and completion at every token boundary): 1,810,042
answers, the same. The playground's module of main and of this change in
Node 24 (the colors, Check, Test, the flows and a run of the first flow
of 151 files): 755 answers, the same. Tests: the program linked in parts
read back, a part read only when one of its flows is asked for, every
call finding its flow, every flow found by its declaration, no flow of
the first part a tool's, and calls only into the first part, their own
or a later one (`a_program_linked_in_parts_reads_a_part_when_it_is_needed`);
eight threads asking for every flow in different orders, four times,
finding the same flows, each part read once
(`the_parts_of_a_program_are_read_once_from_many_threads`); the program
linked into prom the one made of the sources, flow for flow, in its new
order (`keep_tests`). The whole suite passed three times as this was
made (the last on it as it is), and its `selfhost`, `lsp`, `fmt` and
linking tests three times more; `scripts/refresh-seed.sh --check` (the
seed is unchanged),
`scripts/native-smoke.sh`, `scripts/wasm-vm.sh` (Node 24),
`scripts/temp-check.sh --workspace` and clippy in the four settings of the
CI pass.


### 6.71. What `prom check` prints, written in prom, as built (M10 T4, PROM-153)

The fourth tool M10 moves: what `prom check` prints. The layout of a
problem (`src/diag.rs`, `render`: the code and message, the file and place,
the line, `^` under the range, the label, the notes, in terminal colors),
the summary of the modules and their flows and the counts
(`src/cli/mod.rs`, `print_check` and `print_summary`), the document of
`prom check --json` (`src/check_json.rs`, `write_document`: the keys in the
documented order, two spaces a level, texts escaped as `serde_json` escapes
them) and the browser playground's own copy of the first two are now
`selfhost/output.prom`, a module of the selfhost project compiled into
`prom` with the front end (§6.50, §6.57). The output is the same, byte for
byte, with colors and without, for people and as JSON.

**What moved.** All of the printing. `check_text` takes the checker's
report and the project's files (as the report names each, as a problem
shows it, and its text when a problem is in it) and gives the problems
for standard error, each followed by an empty line, the summary and
counts for standard output, and the counts of errors and warnings.
`in_order` puts the problems in the order `prom check` always printed
them: by file in the order the project loaded them (`prom.toml` first,
then the modules by path), a problem in no file (or in a file the project
does not have) last, then by place, code, where it ends and message, the
same problem found twice once (as `check_json::sort` and `dedup_by` did:
the first of them, its keys texts of numbers in 9 digits, which a table
sorts as the numbers). `placed_in` reads a place the way the Rust spans
did, through a byte offset (`SourceFile::offset`, then `line_col`): a
line or a column below 1 is 1, a column past the end of its line goes on
into the lines after it (the end of a line is one character), a place past
the end of the text is its end, and a range that would end before it
starts ends where it starts; the line shown loses the carriage returns at
its end. `shown_of` writes a problem as `render` did, columns and the
width of the `^` counted in characters (Unicode scalar values, which
`length of` counts, as `chars()` did), and a problem in no file as one
line, `error[code]: message`. `summary_of` writes the project, each module
and its flows (names padded to 12 characters, the kind to 6), and the
counts; `json_text` the document, all its texts written as they are when
none has a character JSON escapes (most reports: one look over all of
them), else each through `quoted` (`\"`, `\\`, `\n`, `\t`, `\r`, `\b`,
`\f`, `\u00xx` for the other characters below U+0020). `problems_text`
writes the problems of one file in the order they were found (`prom
tokens`, `prom ast`).

**In the check's own run.** `prom check` runs `output.check_shown`
instead of `checker.check_sources`: it runs the checker with the same
inputs and prints its report in the same run, giving back what the
checker gave but the report. So the report never crosses into Rust:
`prom check` no longer turns it into a `Value`, then into JSON, then
reads that back (the files it reads or keeps typed are given and taken as
before, `GivenTyped`, `TakenTyped`). `prom run`, `test`, `build`,
`serve` and `replay` load the project as before and, only when it has
errors, print them with `check_text`, on the thread that checked it
(`selfhost::load_typed_showing`), then `cannot run: N error(s)`. Each
command now writes its problems to standard error at once, rather than
two writes for each problem.

**What stays in Rust, and why.** `src/output.rs` (`check_text`,
`json_text`, `problems_text`) and `selfhost::check_printed` make what the
flows take and read what they give, and decide nothing. Rust keeps:
whether the terminal wants colors (standard error a terminal, `NO_COLOR`
not set: the system's to say; `colour` is a flag); each file's path as a
problem shows it (`Path::strip_prefix` of the current folder, else the
whole path, written as the system writes paths, from the project's
canonical paths) and as the report names it (`selfhost::relative`);
writing to standard output and error, and the exit codes. Not printing,
and so not moved: `check_json::sort` and `selfhost::diagnostics` (the
problems as `Diagnostic`s for `prom lsp`, the playground's markers and the
library), `check_json::diagnostic_json` (the problems found loading a
project, given to the checker), and the places of the problems of `prom
tokens` and `prom ast`, which are `Diagnostic`s with spans, turned into
lines and columns with `SourceFile::line_col` for `problems_text`. `cannot
run: N error(s); fix them first` stays a message of the command beside its
others (`stopped:`, `error:`), its count the one `check_text` gives. Nothing
needs UTF-16 or the width of a character on a screen: the layout counts
characters, as it did. `check_json::write_document` is kept for the tests
and the library, and writes with `json_text`.

**Its own part.** `output.prom` is one of `linking::TOOLS` (§6.70): its 10
flows are linked in a part of their own, which `prom check` reads each
time and `run` and `test` only to print errors. Measured both ways: in the
first part, `test examples/shop` ran 0.10 M more instructions at its start
(the part's flows made ready with the program), while `check` cost the
same either way. `linking::PLAYGROUND_LEFT_OUT` no longer is `TOOLS`: the
playground keeps `output.prom`.

**The playground prints with it.** The browser playground printed the
problems with `diag::render` and wrote its own summary; its Check, and
what Test and a run show of a file with errors, are now `check_text`'s
(`output.check_text` is among `linking::PLAYGROUND_ROOTS`), the file's
folder shown as `.`, so there is one source of what `prom check` prints.
Its module carries the typed program of the 6 flows that needs (23 KB
before compression).

**Tested.** The goldens of `tests/fixtures/golden/` unchanged (the
`check`, `run`, `test` and `build` runs of `cli/`, the checker's
documents); the cases of the new file (its tokens, tree, check and
formatting, in `index.txt`, `lexer.txt`, `parser.txt`, `trees.txt`,
`fmt-*.txt`) and the checks of the targets in `selfhost/` (whose report
lists the project's modules), in `checker.txt`, were written by main's
code with `selfhost/output.prom` added to its `selfhost/`. Against main's
binary, byte for byte and with the same exit code (paths made the same):
every `.prom` file and every folder holding one of the examples, the test
fixtures (`errors/` included) and `selfhost/` (`samples/` included), of
v0.9.0, v0.12.0 and v0.15.0, and of twelve made for the corners (a file
that cannot be read, `prom.toml` that is not TOML or not right, a file
name that is not a module path, `\r\n` and lone `\r`, tabs, control
characters, quotes and backslashes in messages, a file ending inside a
text): `check` and `check --json` with colors and without (standard error
a terminal or not), from the folder above and from another one (paths
shown whole), `tokens`, `ast`, `run --offline` and `test --offline` with
colors and without, and `build` of each that has errors: 9,422 commands
over 563 files and 137 folders, every one the same. Then 2,000 copies of
the files of the examples, fixtures, `selfhost/` and v0.15.0's examples
broken at random (cut, fragments of prom put in, characters such as tabs,
`\r\n`, control characters, quotes and letters beyond ASCII), each in its
folder: 47,675 commands, the same. The browser playground's module of
main and of this change in Node 24 (the colors, Check, Test, the flows and
a run of the first flow of 176 files): 880 answers, the same.
`scripts/refresh-seed.sh --check`, `scripts/wasm-vm.sh`,
`scripts/native-smoke.sh`, `scripts/temp-check.sh --workspace`, clippy in
the four settings of the CI, `prom fmt --check selfhost/output.prom` and
`prom check selfhost` pass.

**Measured** on an Apple M1 Max shared with other work (load 7 to 11),
release binaries of main and of this change, alternated at random, 40
rounds (`ab.py`, outputs compared with paths made the same: the same
everywhere): the time of the process, best / 10th percentile / median in
ms, and its processor time (10th percentile / median, ms); and the
instructions it retired, the fewest / 25th percentile / median of 30
(millions, `/usr/bin/time -l`). `some` is a file of 20 flows with 40
errors, `many` one of 500 flows with 1,000:

| | main | PROM-153 |
|---|---|---|
| `--version` | 3.64 / 3.79 / 4.08, 2.39 / 2.53; 20.11 / 20.19 / 20.22 | 3.71 / 3.81 / 4.15, 2.40 / 2.56; 20.11 / 20.19 / 20.21 |
| `check` of a two-line file with errors | 4.04 / 4.53 / 4.86, 3.67 / 3.83; 25.71 / 25.91 / 25.98 | 4.24 / 4.48 / 4.85, 3.52 / 3.84; 25.73 / 25.92 / 26.00 |
| `check examples/shop` | 4.38 / 4.60 / 4.94, 3.62 / 3.96; 26.39 / 26.76 / 26.81 | 4.41 / 4.47 / 4.86, 3.51 / 3.94; 26.41 / 26.64 / 26.76 |
| `check examples/support` | 4.59 / 4.76 / 5.12, 3.91 / 4.26; 28.20 / 28.45 / 28.57 | 4.30 / 4.63 / 5.06, 3.69 / 4.13; 28.22 / 28.37 / 28.55 |
| `check --json examples/shop` | 4.51 / 4.61 / 5.05, 3.76 / 4.06; 26.56 / 26.80 / 26.91 | 4.26 / 4.61 / 5.04, 3.62 / 4.04; 26.60 / 26.81 / 26.85 |
| `test examples/shop --offline` | 4.96 / 5.08 / 5.55, 4.60 / 4.81; 30.49 / 30.68 / 30.78 | 4.93 / 5.10 / 5.44, 4.38 / 4.75; 30.26 / 30.42 / 30.48 |
| `run examples/reply --offline` | 4.45 / 4.63 / 5.01, 3.86 / 4.21; 27.12 / 27.36 / 27.51 | 4.39 / 4.52 / 5.05, 3.71 / 4.16; 27.02 / 27.32 / 27.43 |
| `check selfhost` | 29.47 / 29.69 / 30.12, 34.79 / 35.15 | 28.85 / 29.35 / 29.86, 34.46 / 34.85 |
| `check some` | 4.24 / 4.69 / 5.13, 3.90 / 4.18; 28.02 / 28.32 / 28.51 | 4.55 / 4.73 / 5.05, 3.70 / 4.09; 27.56 / 27.78 / 27.85 |
| `check many` | 12.47 / 12.63 / 13.12, 11.69 / 11.92; 137.82 / 138.46 / 138.57 | 10.89 / 10.98 / 11.41, 9.98 / 10.26; 117.58 / 117.78 / 117.85 |
| `check --json many` | 12.85 / 13.06 / 13.37, 11.82 / 12.13; 149.77 / 150.23 / 150.33 | 10.73 / 10.81 / 11.15, 9.55 / 10.02; 112.83 / 113.21 / 113.33 |
| `run many.prom --offline` | 12.82 / 13.23 / 13.63, 12.43 / 12.92; 148.85 / 149.49 / 149.66 | 12.51 / 12.66 / 13.09, 12.04 / 12.42; 147.45 / 147.78 / 147.92 |

A clean check is where it was, within the noise of the time and of the
instructions (0.1 M, 0.4%): the part of `output.prom` read and its flows
entered cost about what turning the report into JSON and printing it in
Rust did. A check with many errors is 13% faster, its `--json` 17%, and a
run that stops on them 4%: the problems are written at once, the report
never crosses into Rust, and it is never turned into JSON values.

**Size.** `prom` for aarch64-apple-darwin, stripped: 11,004,664 →
11,087,224 bytes (+0.75%): the machine code and typed program of
`output.prom`'s 10 flows (the image 795,904 → 821,400 bytes, the text
7,853,684 → 7,889,012), less the Rust they replace. The seed: 2,604,760 →
2,679,817 bytes, and `scripts/refresh-seed.sh --check` reaches the fixed
point. The browser playground's module (`wasm-opt -Oz`): 2,416,781 →
2,440,386 bytes, gzip -9 953,782 → 961,761, brotli -q 11 732,024 →
737,891 (+0.80%): the typed program of the 6 flows its Check runs (23 KB
before compression); its Rust is 950 bytes smaller (its code section
1,297,717 → 1,296,770). That is more than the noise of a change that adds
nothing (a few hundred bytes): the price of one source of what `prom
check` prints. Keeping a copy of the Rust layout in the playground instead
would keep its size where it was.

**Version.** The selfhost sources changed (a new module), so the key of
what `.prom-cache/selfhost/` keeps changed with their hash; no format
changed.

### 6.72. The tree interpreter removed (M10 T5, PROM-154)

The first step of moving lowering into prom, so that the Rust syntax tree
(`src/ast.rs`) can go: the tree interpreter, the one engine that ran that
tree directly, is removed. It was kept to compare the others with (§6.4):
`tests/engines.rs` ran every example, fixture and the checker written in
prom on it, and nothing else needed it. No command fell back to it, the
playground and `prom build` never chose it on their own, stage0 and the
seed never ran on it, and what a run says when it fails was compared with
what the other engines say, byte for byte, on every example and
fixture.

**What went.** `src/runtime/code.rs` (a flow made ready to run: slots for
names, the tree of statements and expressions it ran), the half of
`src/runtime.rs` that ran it (`run_flow` on the tree, the statements,
expressions, calls, `ask` and `together` of the tree), the frames of the
runs it made (`Runtime::codes`), the hasher those were kept with
(`value::BuildAddress`), and `Engine::Tree`. What the other engines
shared with it stays: `Runtime::ask_with` (every engine asks through it),
the built-ins and their errors, and `TextFn`, the built-ins that only look
at their values, which lowering names once (now `src/runtime/text_fn.rs`).
1,778 lines of `src/` deleted and 144 added: 1,634 fewer.

**Refused.** `PROM_ENGINE=tree`, and `PROM_INTERP=tree` that named it
before `PROM_ENGINE` did, are refused rather than ignored, so that a run
asked of the tree interpreter is never quietly made on another engine:
`prom` stops before doing anything, whatever the command (`--version`
included), with exit code 2 and

```text
prom: PROM_ENGINE=tree is no longer taken: the tree interpreter was removed after prom 0.17; PROM_ENGINE names native, vm, vm-dyn or native-dyn
```

(`Engine::removed_in_env`, the names from `Engine::NAMES`), as
`--rust-frontend` was refused when the Rust front end went (§6.62). An
executable made by `prom build` says the same with its own name first.
Other values are as before: an engine's name picks it, anything else is
ignored. `Engine::named("tree")` is `None`, so the playground's
`set_engine("tree")` gives `false` and a run request's `"engine": "tree"`
runs on the default, as any unknown name did; `prom-wasm-vm --engine
tree` says the engines there are.

**Tests.** `tests/engines.rs` compares the four engines left, the dynamic
virtual machine the reference, on the same targets as before; the checker
documents for every checker input were never compared on `tree`.
`tests/cli.rs` and `tests/run.rs` ran their cases on every engine,
`tree` among them, and now on the others; the traces two of them made on
`tree` to replay are made on `vm-dyn`. New: every command refuses
`PROM_ENGINE=tree` and `PROM_INTERP=tree` that way and leaves nothing
behind, and so does an executable `prom build` made. No golden held
output of the tree interpreter; none changed. `scripts/bench.py` no
longer offers `tree`; the results kept in `bench/results/` still have
its column, as they were measured. Also run: `cargo clippy` in the four
configurations of CI, `scripts/temp-check.sh --workspace`,
`scripts/wasm-vm.sh` (Node 24), `scripts/native-smoke.sh` and
`scripts/refresh-seed.sh --check`.

**Measured** on an Apple M1 Max shared with other work (load 24 to 36),
release binaries of main and of this change, alternated at random, 30
rounds (`ab.py`, outputs compared with paths made the same: the same
everywhere): the time of the process, best / 10th percentile / median in
ms, and its processor time (10th percentile / median, ms):

| | main | PROM-154 |
|---|---|---|
| `--version` | 3.86 / 4.11 / 4.98, 2.54 / 3.01 | 4.14 / 4.32 / 4.76, 2.61 / 2.97 |
| `check` of a two-line file | 4.53 / 4.88 / 5.59, 3.90 / 4.52 | 4.43 / 4.75 / 5.43, 4.09 / 4.57 |
| `check examples/shop` | 4.60 / 5.03 / 5.62, 3.85 / 4.52 | 4.72 / 4.84 / 5.54, 3.80 / 4.54 |
| `test examples/shop --offline` | 5.15 / 5.43 / 6.14, 4.57 / 5.45 | 5.16 / 5.30 / 6.25, 4.78 / 5.63 |
| `run examples/reply --offline` | 4.72 / 4.80 / 5.82, 4.02 / 4.79 | 4.74 / 5.10 / 5.65, 3.99 / 4.76 |
| `fmt --check examples` | 5.82 / 6.63 / 7.37, 8.77 / 9.99 | 6.21 / 6.36 / 7.14, 8.83 / 9.78 |
| `check selfhost` | 30.52 / 30.68 / 32.85, 35.97 / 37.93 | 30.74 / 31.47 / 32.40, 36.32 / 37.88 |

and the instructions retired (`/usr/bin/time -l`, the fewest of 15,
millions): `--version` 20.13 / 20.24, the two-line check 25.97 / 25.66,
`check examples/shop` 26.70 / 26.70, `test examples/shop --offline`
30.50 / 30.47, `run examples/reply --offline` 27.42 / 27.29, `check
examples/support` 28.67 / 28.58. Measured again, 21 times each, twice
alternated, `--version` is 20.17 / 20.15 against 20.20 / 20.18 and `fmt
--check examples` (whose threads make it vary by 2%) 45.4 / 46.1 against
46.2 / 46.5. Everything is where it was, within the noise: no engine that
runs did any work for the one removed, but a runtime is made without its
empty table of frames.

**Size.** `prom` for aarch64-apple-darwin, stripped: 11,087,232 →
11,021,040 bytes (−66,192, −0.6%). The browser playground's module
(`wasm-opt -Oz`, as `playground/build.sh` makes it): 2,440,386 →
2,395,205 bytes (−1.9%), brotli -q 11 737,891 → 728,194 (−1.3%): it
carried the tree interpreter for `set_engine("tree")`.

**Next** (PROM-156): with only lowered code run, lowering itself can move
into prom, and then the Rust syntax tree that only lowering still reads.

### 6.73. What `prom tokens` and `prom ast` print, written in prom (M10 T6, PROM-155)

The next step of PROM-156: the printers of `prom tokens` and `prom ast`.
They no longer read the trees and tokens of the front end written in prom
back into Rust. `prom ast` read the parser's tree into the Rust syntax tree
(`ast_read::read`, with the Rust tokens of `ast_read::tokens`) and printed
that tree (`src/ast_dump.rs`, 676 lines). `prom tokens` printed the lexer's
tokens with `src/tokens.rs`. Both printers are now `selfhost/dump.prom`, a
module of the selfhost project compiled into `prom` with the front end
(§6.50, §6.57). It prints from what the lexer and the parser written in
prom give, as they give it. The output is the same, byte for byte, errors
included.

**What moved.** All of the printing. `tokens_shown` runs `lexer.lexed_of`,
and `tokens_text` writes one JSON object per token, its keys in the order
`kind`, `text`, `line`, `col` (spec/tokens.md). `ast_shown` runs
`parser.read_of`, and `tree_text` writes the document of spec/ast.md:
two spaces a level, each node's keys in the order the spec gives, an empty
list as `[]`, a part left out as `null`, and a newline at the end. Both give
back the problems found reading the file, in the order they were found.
Texts are written as `serde_json` wrote them (`output.quoted`, §6.71).
The check for characters to escape is precise: `"` always, `\` only if the
file has one, and only the control characters the file has, or all of them
if the file writes `\u{...}`. Most texts are therefore written as they
are, without a look at each character. Numbers are written as prom writes
them (`1.0`, `1e+16`, `1e-7`), which is how `serde_json` wrote them.

**Where a node starts and ends.** The parser's tree is printed node for
node, with the places the Rust tree had them, as spec/ast.md documents:

- A line made of a value (`expression`) starts and ends where the value
  does.
- `set`, `set_entry`, `stop`, `finish`, an input, a test's input,
  `pretend`, `expect stop`, `expect result` and a `name: value` end where
  their value does.
- `add` ends at the later of its own end and its value's end.
- An input with a type ends where its type does.

The file ends after its last character: its line count, and the length of
its last line plus 1.

**Pieces, not joined texts.** What is printed is a list of pieces. Each flow
is given the list (`out`), adds to it in place (it is held once, so `add`
does not copy it, §6.25) and gives it back. The list is joined once at the
end. A chain of values whose first part is a value (a field, an index, a
call, a unary or binary operation, `one of`, `has`, an update) is walked in
a loop, not by a flow running itself. A chain of 3,000 terms is printed as
main printed it, well under the 1,000 levels flows may run each other.

**What stays in Rust, and why.** `cli::dump_command` (about 50 lines)
reads the file and makes the source map (`one_file`: no file, two files,
a flag, a folder, a file that cannot be read, each refused as before).
It runs `dump.tokens_shown` or `dump.ast_shown`
(`selfhost::dump_run`) and writes the text they give to standard output.
It turns the problems into `Diagnostic`s with their spans
(`selfhost::problems`) and has them printed by `output.problems_text`
(§6.71). It also keeps whether standard error is a terminal that wants
colors, and the exit codes. These things are the system's to say (the
file, the terminal, the streams), so they stay in Rust.

One more thing stays: if `dump.prom`'s run fails, the command runs the
lexer or the parser alone (`selfhost::lexed`, `selfhost::read_once`),
which is what main ran. If that fails too, the command prints main's
message (`prom ast: the parser written in prom failed: ...`, exit code 2).
This case is a file nested deeper than flows may run each other, such as
400 parentheses. If it succeeds, the command prints with `tokens_text` or
`tree_text`. So a file too deep for the parser fails as it did.

Not printing, and so kept:

- `ast_read::read`, which lowering reads (PROM-156's next steps).
- `ast_read::read_with_tokens` and `rust_tokens`, which
  `selfhost::fmt_read` uses and `tests/fmt.rs` compares.
- `ast_read::spanned`, the playground's highlighting.
- `src/token.rs`, for those and `is_plain_name`.

`ast_read::tokens`, which only `prom ast` used, is deleted, as are
`src/ast_dump.rs` and `src/tokens.rs`. `check_json` made each problem's
JSON with `ast_dump::J` and read it back. It now makes it with
`serde_json::json!`, with the same keys in the same order. Rust lines:
812 lines of `src/` deleted and 128 added: 684 fewer.

**Its own part.** `dump.prom` is one of `linking::TOOLS` (§6.70): its 29
flows are linked in a part of their own, read the first time one of them
runs. So `check`, `test` and `run` read at their start what they read
before. It is in `linking::PLAYGROUND_LEFT_OUT`: the browser playground
prints no tokens or trees.

**One difference: a main bug the change removes.** A file with a text
left open on a line that ends in `\r\n` was a failure under main. The
lexer and the parser written in prom end that text before the `\r`, but
the Rust read-back (`ast_read`'s `text_end`) measured it through the `\r`
and found no token ending there. So main's `prom ast` failed with exit
code 2:

```text
prom ast: the parser written in prom failed: no token ends at line L, column C
```

`prom ast` now prints the tree the parser read and the syntax errors, with
exit code 1, as for any other broken file. Matching main would mean putting
back the Rust measuring of tokens this change deletes. `prom tokens`
never differed.

**Tested.** The goldens of `tests/fixtures/golden/` are unchanged, among
them `ast.txt`, `tokens.txt` and the `tokens` and `ast` runs of `cli/`.
Some entries are new: the cases of the new file (its tokens, tree and
formatting, in `index.txt`, `lexer.txt`, `parser.txt`, `trees.txt` and
`fmt-*.txt`) and the checks of the targets in `selfhost/`, whose report
lists the project's modules, in `checker.txt`. Main's code wrote them,
with `selfhost/dump.prom` added to its `selfhost/`.

The output was compared against main's binary, byte for byte, with the
same exit code (paths made the same). Each file was run through `tokens`
and `ast`, with colors and without (standard error a terminal or not),
from the folder above and from another one. Error cases were run too: no
file, a file that is missing, two files, a flag, a folder. The files:

- every `.prom` file of the examples, the test fixtures (`errors/`
  included), `selfhost/` (`samples/` included), `bench/` and `editors/`;
- every `.prom` file of v0.9.0, v0.12.0 and v0.15.0;
- files made for the corners: numbers written every way, deep nesting,
  chains of 1,500 and 3,000 terms, escapes and control characters, tabs,
  an empty file, a file with no newline at the end, a byte order mark.

That made 4,692 commands over 585 files and 141 folders, every one the
same. Then 2,000 copies of the examples, the fixtures, `selfhost/` and
v0.15.0's examples were broken at random (cut, fragments of prom put in,
tabs, `\r\n`, control characters, quotes, letters beyond ASCII). That made
16,000 commands, all the same except 16: `prom ast` (colors on and off,
from either folder) on 4 copies, each with a text left open before
`\r\n`. Those are the case above, where main failed.

These also pass: `tests/tir.rs`, which holds the typing of `selfhost/` at
99.8% (the new flows run no dynamic operation),
`scripts/refresh-seed.sh --check`, `scripts/wasm-vm.sh` (Node 24),
`scripts/native-smoke.sh`, `scripts/temp-check.sh --workspace`, clippy in
the four configurations of CI, `prom fmt --check selfhost` and `prom check
selfhost`.

**Measured** on an Apple M1 Max shared with other work (load 12 to 13).
Release binaries of main and of this change were alternated at random
(`ab.py`, outputs compared with paths made the same: the same everywhere).
The table gives the time of the process (best / 10th percentile / median
in ms, 40 rounds), its processor time (10th percentile / median, ms), and
the instructions it retired (fewest / 25th percentile / median of 30,
millions, `/usr/bin/time -l`). `chain2.prom` is a file with a chain of
3,000 terms:

| | main | PROM-155 |
|---|---|---|
| `--version` | 4.65 / 5.03 / 6.67, 2.35 / 2.78; 21.03 / 21.10 / 21.15 | 4.82 / 5.18 / 7.08, 2.43 / 2.80; 21.01 / 21.12 / 21.15 |
| `check` of a two-line file | 5.14 / 5.88 / 7.41, 3.37 / 4.01; 26.53 / 26.90 / 27.12 | 5.20 / 6.07 / 7.29, 3.40 / 4.01; 26.59 / 26.82 / 27.04 |
| `check examples/shop` | 5.41 / 5.94 / 7.64, 3.50 / 4.31; 27.32 / 27.59 / 27.69 | 5.19 / 6.19 / 7.66, 3.72 / 4.22; 27.44 / 27.53 / 27.66 |
| `check examples/support` (instructions only) | 29.13 / 29.26 / 29.54 | 29.12 / 29.27 / 29.35 |
| `test examples/shop --offline` | 5.56 / 6.01 / 8.15, 4.16 / 4.99; 31.23 / 31.33 / 31.53 | 5.71 / 5.86 / 7.96, 4.14 / 4.70; 31.12 / 31.26 / 31.38 |
| `run examples/reply --offline` | 5.10 / 5.71 / 7.63, 3.65 / 4.34; 27.98 / 28.08 / 28.31 | 5.39 / 5.44 / 7.70, 3.47 / 4.27; 27.92 / 28.03 / 28.18 |
| `tokens examples/reply/reply.prom` | 5.36 / 6.01 / 7.53, 3.30 / 3.77; 25.86 / 25.97 / 26.06 | 5.17 / 5.26 / 7.65, 3.07 / 3.70; 25.64 / 25.85 / 25.91 |
| `ast examples/reply/reply.prom` | 5.35 / 5.89 / 7.61, 3.48 / 3.97; 27.59 / 27.76 / 27.85 | 5.23 / 6.01 / 7.43, 3.37 / 3.81; 26.60 / 26.76 / 26.83 |
| `tokens selfhost/parser.prom` | 14.08 / 15.52 / 16.66, 11.58 / 12.21; 147.33 / 147.50 / 147.99 | 12.17 / 12.86 / 14.78, 10.20 / 11.10; 111.49 / 112.16 / 112.56 |
| `ast selfhost/parser.prom` | 33.42 / 34.17 / 37.05, 29.84 / 31.23; 376.09 / 376.66 / 377.50 | 21.41 / 21.68 / 24.64, 18.28 / 19.65; 205.39 / 205.58 / 206.08 |
| `ast chain2.prom` | 84.29 / 85.04 / 91.40, 60.79 / 63.60 | 51.45 / 53.22 / 59.54, 28.63 / 31.15 |

On a large file, `prom ast` is 37% faster (45% fewer instructions) and
`prom tokens` 17% faster (24% fewer). The tree is never read into Rust
values and then into the Rust tree, and the Rust tokens are never
measured. On a small file both are where they were, or a little faster.
The other commands start as they did, within the noise (0.1 M
instructions, 0.3%): the part of `dump.prom` is not read.

**Size.** `prom` for aarch64-apple-darwin, stripped: 11,021,032 →
11,169,608 bytes (+148,576, +1.35%). That is the machine code and typed
program of `dump.prom`'s 29 flows, less the Rust they replace. The seed:
2,679,826 → 2,817,995 bytes, and `scripts/refresh-seed.sh --check`
reaches the fixed point. The browser playground's module (`wasm-opt -Oz`,
as `playground/build.sh` makes it): 2,395,205 → 2,393,785 bytes, gzip -9
945,612 → 944,652, brotli -q 11 725,796 → 726,475 (+0.09%). It leaves
`dump.prom` out and loses the Rust printers.

**Version.** The selfhost sources changed (a new module), so the key of
what `.prom-cache/selfhost/` keeps changed with their hash. No format
changed: spec/tokens.md and spec/ast.md describe the same output.

### 6.74. The dynamic IR removed: flows that do not run typed run with every value `dyn` (M10 T7, PROM-157)

The second step of moving lowering into prom (PROM-156): there is one
lowering left to move, to TIR, and the dynamic IR (`src/runtime/ir.rs`),
its virtual machine (`src/runtime/vm.rs`) and its native code
(`src/runtime/native/jit.rs`, the IR half of `aot.rs`) go. They were kept
for one release after the typed engines became the default (§6.9,
§7 phase 8), and for one more thing: a flow the typed engines do not run
typed handed over to them.

**What ran there.** A flow runs typed unless its types may not hold
(`tvm::modes_of`, §6.6, §6.9): the checker warned W0280 (a value that may
be missing used without a check, `UNSOUND`); lowering found a value that
is never of the type the checker gives its place (`NEVER_FITS`); two of
its inputs have one name (`SAME_NAMES`); it runs one of these
(`RUNS_UNSOUND`); and, decided as it starts, a record given from outside
with a field its closed type does not declare (§6.39). Such a flow ran on
the dynamic virtual machine, with every flow it ran.

**Every value `dyn`.** Such a flow now runs on the typed engines, lowered
with every value `dyn`: `Lower::checked` gives no type, so every
expression is lowered as the checker's `unknown` is, each operation a
`DynOp` on `Value`s that checks its operands as the dynamic engines did
and fails with their messages (`code::TextFn`, now `text_fn.rs`, and
`says.rs`, shared since T9). A flow lowered so is sound whatever the
checker said: no value is ever of a type it was not checked to have. Each
input is checked where the flow starts, in place, as `vm_start` did
(`DynOp::Input`: today's `Schema::conform`, the value kept as it is when
it remembers having its shape); a record literal is made with its fields
in the order and with the last of two of one name, as the IR made it
(`DynOp::Record`, the field order worked out once per flow); and a quoted
answer is an answer (`Konst::Dyn(Value::Choice)`). The flows that run so
are lowered the first time one runs (`Runtime::dynamic_program`, kept in
`Shapes`): for the flows the typed program runs this way, one program for
all of them and every flow they run, in turn (`Runtime::tir_dynamic_from`);
for the closed-type case, one for that flow and the flows it runs. Only
those are lowered, as the dynamic virtual machine lowered a flow as it
first ran; ownership and verification are those of every typed program
(§4). A call inside it stays in it; a typed flow that runs one goes through
its bridge (§5.3), as it went to the dynamic engine. The program runs on
the typed virtual machine whatever the engine (its operations are on
`Value`s, which machine code does not make faster: measured, below).
`PROM_TYPED_STATS` says which flows run so, and why ("runs with every
value `dyn`: ..."), and how long making the program took.

So that it costs what the dynamic virtual machine cost, the typed VM got
operations for what such a flow does most: `dyn` operations run without
`t_inst` (`Op::Dyn`), whole numbers and yes/no made `dyn` and read back at
once (`Op::ToDynInt`, `ToDynBool`, `FromDynInt`, `FromDynBool`, the
others through `t_inst` with their checks and messages), a `dyn` value
counted and dropped at once (`Op::DupDyn`, `DropDyn`); whole numbers and
yes/no cross between typed and `dyn` values without the crossing tables
(`Layouts::to_dyn_in`, `adopt_in`); and lowering writes a literal used as
a `dyn` value as a `dyn` constant (`Lower::just_written_const`, the typed
constant then taken out: `own::drop_unread_consts`).

**What went.** `src/runtime/ir.rs` and `ir/live.rs` (the dynamic IR and
its lowering), `src/runtime/vm.rs` (its virtual machine),
`src/runtime/native/jit.rs` and the IR half of `native/aot.rs` (its
native code, `native-dyn`), the IR's half of the native cache, the
handover in `typed_run_at`, `Engine::VmDyn` and `Engine::NativeDyn` (the
engines are in `src/runtime/engine.rs`), `Shapes::ir`, the record builders
and shape hints only the IR used (`value.rs`), and `PROM_BUILD_DYN`.
8,553 lines of `src/` deleted by the removal and 1,031 added (the engine
names, the per-flow parts of `dyn` operations, the typed VM's new
operations, the tests that keep the dynamic VM's outputs); with the first
step (every value `dyn`), 8,554 deleted and 1,447 added: 7,107 fewer.

**Refused.** `PROM_ENGINE=vm-dyn` and `native-dyn` are refused as `tree`
is (§6.72), by every command and by the executables `prom build` makes,
with exit code 2 and

```text
prom: PROM_ENGINE=vm-dyn is no longer taken: the dynamic engines were removed after prom 0.17; PROM_ENGINE names native or vm
```

They were never promised past one release: spec/stability.md said the
dynamic engines go in the release after the typed default, so they are
not kept as names of another engine (a run asked of them is never quietly
made elsewhere). `PROM_BUILD_DYN=1`, which spec/stability.md listed among
what may change or go in any release, is refused by `prom build` (exit
code 2: "prom build compiles the typed IR"). `PROM_IR_DUMP` prints nothing
(`PROM_TIR_DUMP` prints the TIR, and marks a flow lowered with every value
`dyn`). The playground's `set_engine("vm-dyn")` gives `false`.

**stage0.** `prom-stage0` ran the seed's selfhost programs on the dynamic
virtual machine on a building machine that is not 64-bit little-endian
(§6.57). It runs them on the typed virtual machine there too: it lays
values out for the machine it runs on (the playground runs it in 32-bit
WebAssembly). No such machine builds prom, and none is tried: every
target of CI and of the releases is 64-bit little-endian, or 32-bit
little-endian WebAssembly. The playground never took its seed fallback
(§6.63); its runs are typed, as before.

**Equivalence**, before anything was deleted: every program of the
repository and of the v0.9.0, v0.12.0 and v0.15.0 tags (examples, test
fixtures, error fixtures, benchmark programs), and fixtures made for each
reason a flow does not run typed (W0280, a value never of its place's
type, two inputs of one name, a flow that runs one, an extra field given
to a closed type): 509 targets, `prom check` and `prom test --offline` of
each, and `prom run` of the flow of each of their 962 tests with its
inputs, with every record given an extra field, with each input given a
value of the wrong type, and with an input left out, answered by a fake
provider and traces kept: 4,027 commands, run with main's `vm-dyn` and
with this change on the default engine, `vm`, `native`, and both with
every flow lowered with every value `dyn` (`PROM_EVERY_FLOW_DYN=1`, a
test aid). Standard output, standard error, exit code and the traces
(times and stamps aside) are the same, byte for byte, in all 4,027, in
every configuration; run again on the final code, the same.

**Tests.** `tests/engines.rs` compares `native` and `vm` with each other
and with every flow run with every value `dyn` (`PROM_EVERY_FLOW_DYN`),
on the same targets as before, the dynamic virtual machine no longer the
reference; what the closed-type fixtures gave on it is kept as their
expected output. The executables `prom build` makes are compared with
`prom run` on `vm`. `tvm::tests` compares the typed engines with the
flows lowered with every value `dyn`, and keeps, for the flows that ignore
W0280, have two inputs of one name or do not run typed for another
reason, what the dynamic virtual machine gave them. `tests/cli.rs`,
`tests/run.rs` and `tests/cache.rs` run their cases on `native` and `vm`;
the traces they replay are made on `vm`. New: `PROM_ENGINE=vm-dyn` and
`native-dyn` are refused, by every command and by an executable, and
`PROM_BUILD_DYN=1` by `prom build`. Gone with the IR: the two tests that
lowered every flow of the repository to it with the checker's types
(`tests/types.rs`; TIR lowers them in every other test). One golden
changed: `tests/fixtures/typed/lowering.dump` loses its four
`PROM_IR_DUMP` blocks (the dynamic IR of `totals`, `narrowed`,
`from_tables` and `answers`, 63 lines); its types are the same. Also
run: `cargo clippy` in the four configurations of CI,
`scripts/temp-check.sh --workspace`, `scripts/wasm-vm.sh` (Node 24),
`scripts/native-smoke.sh` and `scripts/refresh-seed.sh --check`.

**Measured** on an Apple M1 Max shared with other work, release binaries
of main and of this change. Wall time of the process, best / 10th
percentile / median in ms, alternated at random, 30 rounds (`ab.py`,
outputs compared with paths made the same: the same everywhere), and the
instructions retired (`/usr/bin/time -l`, the fewest of 15, millions):

| | main | PROM-157 | instructions |
|---|---|---|---|
| `--version` | 3.60 / 3.75 / 4.17 | 3.79 / 3.93 / 4.23 | 21.51 → 21.22 |
| `check` of a two-line file | 4.14 / 4.32 / 4.81 | 4.27 / 4.43 / 4.78 | 26.69 → 26.32 |
| `check examples/shop` | 4.34 / 4.57 / 4.94 | 4.22 / 4.60 / 5.07 | 27.43 → 27.16 |
| `test examples/shop --offline` | 5.01 / 5.12 / 5.51 | 4.70 / 4.77 / 5.61 | 31.30 → 31.19 |
| `run examples/reply --offline` | 4.53 / 4.66 / 5.05 | 4.56 / 4.69 / 5.03 | 28.19 → 28.12 |
| `test` of `values.prom` (2 flows run with every value `dyn`) | 6.26 / 6.50 / 6.94 | 6.30 / 6.32 / 6.81 | 44.23 → 44.20 |
| `test` of a file of 9 such flows | 6.94 / 7.25 / 7.83 | 7.26 / 7.35 / 8.09 | 51.58 → 55.74 |
| `run` of one such flow calling another 3,000 times | 6.35 / 6.48 / 6.78 | 6.59 / 6.69 / 7.31 | 51.34 → 55.18 |
| the same, 100,000 calls | 11.14 / 11.18 / 11.56 | 17.23 / 17.32 / 17.67 | 135.6 → 187.3 |

Programs whose flows all run typed are where they were, within the noise
(and a little fewer instructions: nothing makes the dynamic IR's
tables). A program that runs flows with every value `dyn` pays to lower
them with ownership and verification as every typed program is
(`PROM_TYPED_STATS`: about 360 µs for 9 flows), where the dynamic virtual
machine lowered each flow lazily in a few microseconds; and a call of
such a flow costs about 60 ns more (on the program above, twice what the
dynamic virtual machine's cost; a flow that does not call costs about
what it did): it checks its inputs as it starts (`DynOp::Input`) in a frame of
the typed VM, where the dynamic VM put small flows in place where they
ran. Putting flows that work on `dyn` values in place (TIR's inliner
refuses them, §5.2) is what would close it; only programs the checker
warned about (W0280) and that call such flows in a loop pay it. Tried
and left out: compiling these flows with Cranelift (no faster: their
operations are calls on `Value`s); one program for each flow that runs
so (lowers the flows they share again: slower over a test file).

`scripts/bench.py`, main and this change alternated twice (best of the
runs, ms; the machine loaded, so both columns are slower than on a quiet
one), `native` / `vm`: startup 5.6 → 5.5 / 5.2 → 5.4, loops 121.5 →
121.0 / 301.1 → 301.4, collatz 213.4 → 213.3 / 1022.9 → 1020.0, fib 33.4 →
33.0 / 176.8 → 180.4, lists 50.7 → 50.0 / 132.9 → 132.9, records 20.7 →
20.6 / 128.4 → 127.8, tables 257.6 → 254.2 / 355.2 → 353.6, text 173.7 →
172.0 / 427.4 → 428.9, choices 50.3 → 50.7 / 221.3 → 220.4, scan 32.4 →
31.8 / 143.4 → 142.3, descend 28.5 → 27.8 / 122.2 → 122.3, names 228.4 →
232.3 / 337.1 → 338.8, `check selfhost` 40.5 → 40.5 / 40.1 → 40.6. Within
the noise, but for `fib` on `vm`, 2% (cycles; instructions +0.5%): the
first version of the typed VM's new operations, in its loop, made `loops`
11% and `fib` 6% slower on `vm`, which `Runtime::t_dyn_op` (out of the
loop, never put in place) and `Program::dyn_parts` (kept out of `Flow`)
took back.

**Size.** `prom` for aarch64-apple-darwin, stripped: 11,169,616 →
10,772,536 bytes (−397,080, −3.6%). The browser playground's module
(`wasm-opt -Oz`, as `playground/build.sh` makes it): 2,393,785 →
2,250,970 bytes (−6.0%), gzip -9 944,652 → 892,834, brotli -q 11 725,143 →
685,205 (−5.5%): it carried the dynamic VM, which it never ran.

**Next** (PROM-156): one lowering is left, from the Rust syntax tree to
TIR; it moves into prom, and then the tree goes.

### 6.75. Character codes and the integers as bits, as built (M12 S1 and S2, PROM-159)

The first two steps of the system layer (spec/system.md §17): character
codes and positions (§3 there) and the integers as bits (§4). The
language side is in core.md §5.10 and §5.15; this is how each runs.

**Names.** The parser (`selfhost/parser.prom`) reads each phrase as a
`call` of a built-in named by the words of the phrase: `"character code
of"`, `"character codes of"`, `"position of"` (two or three values),
`"bit and"`, `"bit or"`, `"bit xor"`, `"bit not"`, `"shifted left by"`,
`"shifted right by"`, `"rotated left by"`, `"rotated right by"`,
`"wrapping plus"`, `"wrapping minus"`, `"wrapping times"`, `"as unsigned
text"`, `"as hex"`. No old call (`f(x)`, W0120) can write such a name, so
these built-ins never had, and never get, an old form; messages name them
by their words with no table (`says::phrase_words` and `calls.prom`'s
`shown_builtin` give a name they do not know back as it is). `calls.prom`
types them (E0250 for a value of the wrong type, the arity checked as for
the others: `position of` takes 2 or 3). `lsp.prom` knows their types
for hovers and offers `position` and the two `character code` phrases;
`fmt.prom` knows their levels for the parentheses it writes.

Reading rules the design left open (system.md §3 records them):
`position of x` is the built-in only when `in` follows `x` (else the
field, as before); the start after `from` is a value with `+ - * /`;
`bit not` is read at the level of `-a` (the fast paths of `expression`
and `list_or_expression` send a value starting with `bit not` down the
levels, as one starting with `not` or `-`).

**The integers as bits are instructions.** `bit and` to `wrapping times`
lower to `Inst::Int` with ten new `IntOp`s (`And`, `Or`, `Xor`, `Shl`,
`Shr`, `Rotl`, `Rotr`, `WrapAdd`, `WrapSub`, `WrapMul`; kept as codes 6 to
15 of the format, §6.10) and `bit not a` to `a bit xor -1`. They are not
kernel functions, as system.md §16.1 has every primitive: a hash's inner
loop is these operations, and a kernel call each would cost more than the
operation. The rule's point is kept: one Rust function, `IntOp::bits`,
gives every result and refusal, which the typed VM (`Op::IBits`, and
`t_inst` for the slow path), the reference interpreter, the operations on `dyn` values of a flow run
with every value `dyn` (§6.74: `text_builtin`, `TextFn::Bits`) and the
playground run, and which
native code matches instruction for instruction (`band`, `bor`, `bxor`,
`bnot` for `xor -1`, `ishl`, `ushr`, `rotl`, `rotr`, `iadd`, `isub`,
`imul`; constants as immediates). A shift or rotation by a number outside
0 to 63 fails, on native code through `k_fail` with the new code
`fail::SHIFT`, everywhere with `says::shifted_by`'s message. Native code
checks nothing for a shift by a constant from 0 to 63.
`may_fail` (ownership's unwinds) counts the four shifts and rotations;
the other six never fail.

**The rest are kernel functions.** `KFn::CharacterCode`,
`CharacterCodes`, `Position`, `UnsignedText` and `Hex` (codes 31 to 35),
each a function of `runtime.rs` (`character_code`, `position`,
`unsigned_text`, `hex`) that `t_kernel_on`, the `dyn` operations
(`text_builtin`) and the reference interpreter call. `character codes of` writes its list of
integers straight into a list block; `position of` gives an optional
integer through `t_adopt_made`. Native code reaches them through
`kernel_apart`, but for `character code of` of one ASCII character kept in
place, which it reads inline (the two length bytes, then the byte, as
`char_test` does), the kernel told only otherwise.

**`for each code in character codes of t`** is stepped through as `for
each c in characters of t` is (§6.21): no list, each character taken
with `PartText` (`k` to `k`) and its code with `CharacterCode`, which
native code then reads inline.

**In selfhost.** `lsp.prom`'s `utf8_size` (the UTF-8 size of a span, for
the shortest name at a place) took the size of each character by sorting
it against `character of 128`, `2048` and `65536`: now one comparison of
its code. On a 64-character line with accents, CJK and an emoji, 200,000
times: native 0.91 → 0.13 s, `vm` 1.64 → 0.34 s. The lexer's character
tests (`is a letter`, `is a digit`, comparisons of one-character texts)
are already inlined by native code for ASCII (§6.15); rewriting them on
codes is left for when the lowering in prom (PROM-156) needs it.

**Tested.** `tests/fixtures/offline/codes.prom` (29 tests) and
`bits.prom` (22) run alike on `vm` and `native`, and with every value `dyn`
(`PROM_EVERY_FLOW_DYN=1`; `tests/engines.rs`), among them the character numbered 0 and the largest
(1114111), empty and two-character texts and an accent written apart
(which fail, on purpose, with the same message everywhere), positions in
empty texts, from before the start and past the end, non-ASCII positions,
the field `position` kept, shifts by 0, 63, 64, -1 and by a constant 64,
wrapping past both ends, `as unsigned text` and `as hex` of 0, -1 and the
least integer, the levels of the phrases, and FNV-1a 64 against its known
values. `tests/fixtures/errors/bits_args.prom` gives E0250 for each value
of the wrong type and E0253 for `character_code(t)`. Unit tests check
`IntOp::bits` at the edges and `position`. The goldens changed only for
the four selfhost files changed and the three new fixtures. The seed is
refreshed and `scripts/refresh-seed.sh --check` reaches the fixed point.

**Speed and size.** Release builds of main (2499fdd) and this change,
alternated at random, 30 runs each (wall min / p10 / median, ms):

| Command | main | this change |
|---|---|---|
| `--version` | 3.74 / 3.98 / 4.58 | 3.67 / 3.90 / 4.48 |
| `check selfhost` | 31.23 / 31.71 / 33.16 | 31.53 / 31.74 / 33.47 |
| `check examples/shop` | 4.48 / 4.64 / 5.45 | 4.42 / 4.54 / 5.26 |
| `test examples/shop --offline` | 4.88 / 4.98 / 6.06 | 4.74 / 4.95 / 5.90 |
| `run examples/reply --offline` | 4.42 / 4.59 / 5.38 | 4.35 / 4.66 / 5.53 |
| `run bench/programs/text.prom`, n = 100,000 | 93.54 / 94.35 / 96.91 | 97.63 / 98.32 / 100.26 |
| `ast selfhost/parser.prom` | 21.27 / 21.43 / 22.85 | 21.19 / 21.57 / 22.97 |
| `check selfhost/parser.prom` | 13.78 / 13.98 / 14.81 | 13.47 / 13.63 / 14.48 |

The same output for every command. `text.prom` is about 4 ms slower,
on both engines, and all of it is in `as integer` (splitting a text into 30 million
pieces takes 0.32 s on both; reading each piece `as integer` as well,
0.67 s → 0.74 s). The program's TIR is the same,
and so is the machine code of `kernel::integer_of` and
`tnative::k_integer_of` in the two binaries, instruction for
instruction: only where the linker places them, and the padding before
them, differs. Against main before PR #129 (67661bf) the same command
was within noise (94.32 → 94.46). It is a layout effect, not work this
change adds; aligning the hot kernels is left for a later measurement.
FNV-1a 64 over the codes of a 54-character text, 2,000,000 times (108
million characters): native 0.18 s, `vm` 2.49 s.

`prom` for aarch64-apple-darwin, stripped: 10,772,544 → 10,805,480 bytes
(+32,936, +0.31%): the machine code and typed program of the larger
parser, checker, formatter and language server, and about 10 KB of
Rust. The seed: 2,817,995 → 2,846,684 bytes. The browser playground's
module (`wasm-opt -Oz`): 2,250,970 → 2,273,603 bytes, gzip -9 892,834 →
900,962, brotli -q 11 685,205 → 690,780 (+0.81%).

**Version.** The selfhost sources changed, so the key of what
`.prom-cache/selfhost/` keeps changed with their hash. The format of kept
programs gained codes, not a version: a key names the build of prom, so no
other build reads them.

### 6.76. Asks run without the syntax tree (PROM-162)

The third step of PROM-156 (removing the Rust syntax tree, `src/ast.rs`):
a question is asked from what lowering worked out, never from the tree.

**What an `ask` read of the tree.** `Inst::Ask` names an `AskInfo` of
its flow's TIR. Before this change it held the question's name, prompt,
model, whether a `when` with `otherwise` follows it (§5.4 of core.md),
the values it is asked about, and two parts of the tree: the type
written after `answer is` (a `TypeRef`) and the documents given with
`with` (dotted names). Each time the question was asked,
`Runtime::ask_with` turned the type into the shape of the answer
(`Runtime::schema`, which looks the record and choice types up among the
declarations of the project's trees) and each document name into its
file (`Runtime::document`, which looks through the module's
`knowledge` and `use` lines), and the typed VM found the flow's name in
its declaration.

**What `AskInfo` carries now.** Lowering works these out once, when it
lowers the `ask`:

- `answer`: the shape of the answer (`value::Schema`), the one the AI
  is told (the request's `schema`), a pretended answer is read in, and
  `--estimate` and traces show; made by `Runtime::schema` from the tree
  at lowering, as `ask_with` made it before;
- `with`: for each document, an `AskDoc`: its name as written (what the
  request and the trace call it) and the file it names, relative to the
  project's folder, or none when it names no `knowledge` line or file;
- the flow's name comes from the TIR (`Tir::name`).

At run time `ask_with` reads each document's file (a document that names
none still fails the question when it is asked, with today's message,
`document `x` not found`, and in the same order with the other checks:
documents, then the model), finds the model in `prom.toml`, and builds
the request from these. Nothing on the way from `Inst::Ask` to the
provider, a pretended answer (`testing::Pretend`), the answer cache
(`--reuse-answers`) or the trace reads the tree. `has_fallback` moved
into lowering, the only code that calls it.

A shape made once is shared by every time its question is asked, where
each ask made one of its own before: an answer's values remember the
shape they were checked against by its id (`value::Payload`), so an
answer checked again against the same shape is found checked; no output
changes. Lowering a flow makes the shapes of all of its questions, asked
or not: once per process, as each flow is lowered once (a program that
asks is lowered in every process: it is not kept, §6.12, as `Schema` is
not written yet; writing it is what would let it be kept too).

**Same output.** Main and this change, compared byte for byte (times and
dates masked) on every `.prom` file of the repository and of the tags
v0.9.0, v0.12.0 and v0.15.0, on `native` and `vm`, each also with
`PROM_EVERY_FLOW_DYN=1`: `check`, `test --offline` of each file and each
folder, `test` with a provider that answers what the tests do not
pretend, `test --estimate`, and for every test a `run` of its flow with
its inputs and its pretended answers given by that provider, the trace
file it saves, `prom trace` and `prom replay` of it, and `run
--estimate`: 18,588 commands over 595 files in 139 folders and 1,064
tests, 2,468 traces among them; none differs.

**Speed and size.** Main (2499fdd) and this change alternated at random,
20 runs each after 3 not counted (p10 of wall time, ms), `native` / `vm`:
`check selfhost` 32.7 → 32.3 / 32.7 → 32.1, `check examples/shop` 4.7 →
4.9 / 4.8 → 4.8, `test examples --offline` 6.2 → 6.0 / 6.1 → 6.2, a test
that asks 2,000 questions with a record answer and a document, all
pretended, 38.2 → 37.3 / 37.7 → 37.0: within the noise, the many asks
slightly faster (no shape made for each). `prom` for
aarch64-apple-darwin, stripped: 10,772,544 → 10,755,928 bytes (−16,616).
The browser playground's module (`wasm-opt -Oz`, as
`playground/build.sh` makes it): 2,250,970 → 2,250,813 bytes, gzip -9
892,834 → 892,800, brotli -q 11 685,205 → 685,677 (+472, how brotli
packs the bytes moved; the module is 157 bytes smaller).

**Next** (PROM-156, step 4): the run-time uses of the tree left are
listed in the pull request of this change (PROM-162): finding a flow and
its inputs to run (`Runtime::flow`, `Runtime::run` taking a
`FlowDecl`), the shapes of the inputs a run is given (`typed::schema_of`,
`Runtime::input_shapes`), deciding how each flow runs (`tvm::modes_of`),
checking a kept program against the declarations
(`keep::types_declared`), and the commands that pick a flow or a test
(`prom run`, `prom test`, `prom replay`, `prom serve`, `prom build`). They
move to lowered declarations (`Decls`) instead of the `File` tree.

### 6.77. Bytes, as built (M12 S3, PROM-163)

The third step of the system layer (spec/system.md §17): the type `bytes`
(§5 there). The language side is in core.md §5.16; this is how it runs.

**Names.** As for S1 and S2 (§6.75), the parser names each built-in by
the words of its phrase: `"empty bytes"`, `"as bytes"`, `"digest of"`,
`"byte of"` (position, bytes), `"bytes of"` (from, to, bytes); a kind of
integer of fixed width by its words, `"unsigned 32 bit little endian at"`
for a read, `"set unsigned 32 bit little endian at"` for a write (`set
<kind> at i of buf to n` is the statement `set buf to` that call on `i`,
`buf` and `n`) and the words alone, and `"byte"`, for the bytes `add
<kind> n to buf` and `add byte n to buf` append (an `add` of the call).
`b as text`, `b as hex`, `starts with`, `ends with`, `contains`,
`position of`, `count of`, `+` and `is` keep their names and take bytes
by the type of their values. `calls.prom` types them, with E0404 at a
kind wider than 8 bits written without its order; `statements.prom` lets
`add` append bytes to bytes and `for each` step through bytes (each an
integer); `checker.prom` reads the type name `bytes` when the project
declares no type of that name. `lsp.prom` knows their types for hovers,
and `fmt.prom` their levels.

**The type and its layout.** `Type::Bytes` (`types.rs`), `Kind::Bytes`
(`typed/layout.rs`) and `Value::Bytes` (`value.rs`) wrap the layout of
`Text` (§3.3): 24 bytes, up to 14 bytes in place, else a view of a counted
string, so the engines copy, count and drop bytes as text. What tells them
apart is the type, not the string: the blocks made for bytes say each byte
is one character (`Text::bytes_new`, `value/text.rs`), so the character
count of a view is its byte count, `count of b` and native code's length
of a text read it as they are, and nothing that counts characters looks
into the bytes. Bytes are never read as a Rust `str`: `value::Bytes`
(`value/bytes.rs`) compares, hashes and shows its bytes as `[u8]`. `t as
bytes` is the text's own view (one count, no copy). `b as text` checks
UTF-8 once; it shares the string when it is ASCII or a whole string made
as text, and copies it otherwise. A part (`bytes a to b of data`) is a
view of the same string, or bytes in place. The kept formats gained the
type and kind codes 12 and 13 and the value code 10 (the cache's codec);
images hold no bytes.

**Kernel functions.** Sixteen new `KFn`s, codes 36 to 51 in `tir/keep.rs`:
`BytesOfText`, `BytesOfList`, `BytesText`, `BytesHex`, `Digest`, `ByteAt`,
`BytesPart`, `BytesConcat`, `BytesStartsWith`, `BytesEndsWith`,
`BytesContains`, `BytesPosition`, and `IntAt(k)`, `IntBytes(k)`, `Byte`,
`SetIntAt(k)`, where `k` is the kind as a number (`IntKind::code`: width,
sign, float, order). Each is one function of `runtime/bytes.rs`, called by
`t_kernel_on` (`kernel.rs`, `t_bytes_kernel`), by native code through
`kernel_apart`, and, for flows run with every value `dyn` (§6.74), by
`bytes::dyn_call` with the same values in the same order; so every engine
gives the same result, the same failure and the same message by
construction. `digest of` is BLAKE3 from the official `blake3` crate,
its portable Rust code only (`default-features = false, features =
["pure"]`: no C, no assembly, no `std`), which builds for both WebAssembly
targets.

**In place.** `add b to buf` is `buf = BytesConcat(buf, b)`, `add byte n`
and `add <kind> n` the same with `Byte(n)` and `IntBytes(k)(n)`, and `set
<kind> at` is `buf = SetIntAt(k)(buf, i, n)`. Ownership gives these two
kernel functions their first value (`own::effects`), as it gives `add`
its list: the flow owns `buf`, copies it first when it is still read, and
drops it no more; the kernel takes it and appends to or writes over its
string in place when it is the only view of a whole string held once
(`Text::bytes_push`, room doubled, and `Text::bytes_write`), else copies.
`SetIntAt` checks the place and the value before it takes anything, and
drops what it was given when it fails, as an instruction that fails does.
Building 1,000,000 records of 13 bytes with three `add`s each takes 0.08 s
on native code and 0.09 s on the typed VM.

**Native fast paths.** `count of b` is native code's length of a text.
`byte i of b` is inline (`Gen::byte_at`): a bounds check and a byte read
from the register's words when the bytes are in place, or from the string
of a view; the kernel only to fail. `<kind> at i of b` for an integer kind
is inline for a view (`Gen::int_at`): a bounds check and one load of the
kind's width at any alignment, turned round for big endian, extended by
its sign; the kernel for bytes in place, places outside the bytes and an
`unsigned 64 bit` above the largest integer. Floats, writes, conversions,
searches and `digest of` go through the kernel. Over 130 million bytes
stepped through with `for each`, native code takes 0.11 s (the typed VM
1.29 s); 10 million `unsigned 32 bit little endian at` reads, 0.02 s
(the typed VM 0.21 s).

**`for each n in b`** is a counted loop over `ByteAt`, as `for each` over
the characters of a text is (§6.21): no list. A flow run with every value
`dyn` steps through the list of the byte values.

**Out of range.** `byte i of b` fails as `item i of l` does, in its own
words; reads and writes past the end name the bytes they wanted
(`` `unsigned 16 bit big endian at`: there are no bytes 4 to 5: there are
4 bytes, numbered from 1 to 4 ``); a value that does not fit its kind,
`add byte` of a number outside 0 to 255 and an item of `l as bytes`
outside 0 to 255 stop the run (errors.md lists the messages). A float
read that is infinite or not a number stops the run; a `float 32 bit`
write rounds, and stops the run past the largest 32-bit float.

**Elsewhere.** JSON and traces show bytes as the list of their numbers
(`[104, 105] as bytes` in a trace). `Schema::Bytes` is the shape of
`bytes` in an input, as a whole or a field: bytes as they are, or the JSON
list of their numbers (each 0 to 255; else `expected bytes`), the same for
`FromDyn` (§6.12) and the virtual machine's check; tests cannot write
bytes. `count of (t as bytes)` is not folded: the
view costs one count. `n random bytes` waits for S5.

**Tested.** `tests/fixtures/offline/bytes.prom` (95 tests, 27 failing on
purpose) runs alike on `vm` and `native`, and with every value `dyn`
(`tests/engines.rs`): empty bytes, bytes 0, past the end and negative,
text that is and is not UTF-8 (half a character included), parts in
place and of a long string, every kind signed and unsigned at both ends
of its range and one past, both orders, floats, reads inline in native
code (from a long string, at odd places) and through the kernel, writes,
a buffer built in a loop, records, lists, tables and optional values of
bytes, bytes given to a flow, the example of system.md §5.4, and BLAKE3's
known values (the empty input, `abc`, and the test vectors of 1, 1024,
1025 and 8193 bytes). `tests/fixtures/errors/bytes_args.prom` gives E0250
for each value of the wrong type, E0254 and E0404. Unit tests check the
kinds, their numbers, the edges of every width, positions and the empty
digest. The goldens changed for the selfhost files changed, the two new
fixtures, and the note of E0211, which now names `bytes` among the
built-in types. The seed is refreshed and `scripts/refresh-seed.sh
--check` reaches the fixed point.

**In selfhost.** Nothing in `selfhost/` handles bytes yet. The places
that will: the lowered TIR's codec handed to Rust as one `bytes` (PROM-156
step 6), the cache's codecs (`cache/bytes.rs`, `value_codec.rs`), and
FNV-1a and `hash128` over bytes rather than character codes (§6.75).

**Speed and size.** Programs without bytes run as before: release builds
of main (b571bc5) and of this change, the commands alternated at random,
30 runs each after 3 to warm up, wall time in ms (min / p10 / median) and
CPU (p10 / median), on the machine of §6.75:

| command | main | this change |
|---|---|---|
| `--version` | 4.16 / 4.28 / 4.91, cpu 2.60 / 2.88 | 4.13 / 4.37 / 5.16, cpu 2.58 / 3.00 |
| `check selfhost` | 32.20 / 32.41 / 33.13, cpu 37.74 / 38.28 | 32.61 / 32.79 / 34.16, cpu 38.49 / 39.23 |
| `check examples/shop` | 4.77 / 5.19 / 5.82, cpu 4.07 / 4.55 | 5.01 / 5.35 / 5.84, cpu 4.23 / 4.53 |
| `test examples/shop --offline` | 5.16 / 5.62 / 6.50, cpu 4.80 / 5.40 | 5.46 / 5.80 / 6.43, cpu 4.97 / 5.44 |
| `run examples/reply` | 4.89 / 5.14 / 5.66, cpu 3.88 / 4.55 | 4.78 / 5.56 / 6.16, cpu 4.38 / 4.87 |
| `run text.prom` (n = 100000) | 99.37 / 100.09 / 101.80, cpu 100.37 / 101.80 | 96.08 / 96.30 / 97.57, cpu 96.64 / 97.87 |
| `ast parser.prom` | 22.20 / 23.09 / 23.95, cpu 20.18 / 21.18 | 22.38 / 23.05 / 24.09, cpu 20.15 / 21.18 |
| `check parser.prom` | 14.74 / 14.81 / 15.58, cpu 13.95 / 14.40 | 14.19 / 14.71 / 15.65, cpu 13.74 / 14.43 |

`check selfhost` again, 40 runs: 32.10 / 32.24 / 32.71 against 31.55 /
32.44 / 33.18 (the checker has more built-ins to tell apart; within a
percent). The outputs are the same but for `check parser.prom`, whose
notes of E0211 now name `bytes`. The stripped `prom` grows from 10,805,488
to 10,970,760 bytes (+165 KB, 1.5%); the playground's module, after
`wasm-opt -Oz` and brotli, from 690,780 to 710,495 bytes (+19.7 KB, 2.9%),
of which BLAKE3 is about 4 KB, so `digest of` stays in the playground
(system.md §16.3).

**Version.** A new built-in type and new phrases: each word is a phrase
only where the rest of it follows, so no program that ran changes meaning,
and a project's own type named `bytes` stays its own (`calls.prom`,
`checker.prom`). The kept formats only gained codes.

### 6.78. Run time reads declarations, not the syntax tree (PROM-164)

The fourth step of PROM-156 (removing the Rust syntax tree,
`src/ast.rs`): once a project is lowered, nothing outside lowering reads
the tree. (§6.77 is PROM-163's.)

**What read the tree after lowering.** §6.76 listed them: finding a flow
and its inputs to run (`Runtime::flow`, `Runtime::run` taking the flow's
`FlowDecl`, which the typed engine found again among the module's
declarations by its address), the `use` lines and the record and choice
declarations a type names (`Runtime::module`, `Runtime::type_decl`) and
the shapes made of them (`Runtime::schema`, `typed::schema_of`, the
shapes of the inputs a run is given and of a run's dynamic program),
deciding how each flow runs (`tvm::modes_of`: two inputs of one name),
checking a kept program against the declarations
(`keep::types_declared`, `keep::flows_of_project`), the tests (`prom
test`, `testing::plan`: the flow, the inputs and the pretended answers,
the questions each flow asks, the expected steps, stop and result), and
the commands that pick a flow or a test (`prom run`, `prom test
--estimate`, `prom replay` and `--to-test`, `prom serve`, `prom build`,
the browser playground's list of flows and tests).

**The declarations (`src/decls.rs`).** Each module has a `ModuleDecls`:
one `Decl` for each declaration of its file, in the same order, so a
declaration is still known by its module and its place (`decl`), as the
checker's types and the TIR know it:

- `Flow(FlowSig)`: its place, its name, its inputs (each a name and the
  type written, or the type of its name when none is), what it gives
  (and whether optional), and the names of the questions it asks, in the
  order they are written;
- `Record(RecordShape)` and `Choice(ChoiceShape)`: the name, the fields
  (name, type, optional, description) and the options (label,
  description, fields);
- `Use(UseLink)`: the module's path and the name it is known by;
  `Knowledge(KnowledgeLink)`: the name and the file;
- `Test(TestCase)`: the name, the flow, the inputs, the `pretend` lines
  (the question as dotted parts, the values) and what it expects (the
  steps as dotted parts, the stop, the result), each value a `Lit`, the
  value as written (a number, a text, `yes`/`no`, `missing`, a bare
  name, `-x`, a list, a record with the type written, a dotted name, or
  anything else, which a test cannot use: it fails with today's message
  when the test runs).

A type is a `TypeName`, the `TypeRef` without the places it was written
at (`Named` dotted parts, `YesNo`, `List`, `OneOf`, `Table`). Lowering
makes a module's declarations from its tree (`tir::lower_decls`) the
first time something reads them (`Module::decls`), and keeps them with
the tree: a tree replaced (the front end's, read back after a check)
has its declarations made again. The shapes of the record types and
choices the project keeps (`Shapes`) are found by module and place
instead of by the address of the declaration, and are forgotten with the
checker's types when the trees are replaced (`Shapes::clear_types`).

**Who reads them.** `Runtime::flow` and `Runtime::flows` give `FlowSig`s;
`Runtime::run` takes one and runs its place (`typed_run_at`), with no
search; `module`, `type_decl`, `variant_kind`, `schema`,
`shared_schema`, `input_schema`, `document_path` and `typed::schema_of`
read them, so the shapes of answers, of inputs and of a kept or linked
program are made from them; `tvm::modes_of`, `input_shapes`,
`typed_record`, `keep::types_declared` and `keep::flows_of_project` too;
`testing` runs the tests from `TestCase`s (`literal_in` reads a `Lit`;
`resolve_step` finds a question in the flows' `asks`); and `prom run`,
`prom test --estimate`, `prom replay` and `--to-test`, `prom serve`,
`prom build`'s choice of flow, the selfhost programs' `decl_of` and
`roots_in`, and the playground's list of flows and tests. Two helpers
only lowering calls moved into it: whether quoted text is an answer
(`L::quoted_answer`, read from the checker's types, found by the tree)
and `PROM_TYPES_DUMP` (`Runtime::types_dump`). The operators (`BinOp`,
`UnOp`), which the TIR keeps, moved out of the tree (`src/ops.rs`).

**What still reads the tree** (none of it after lowering, but one):

- lowering itself (`tir::lower`, `lower_decls`, `Bridge::new`, whether a
  flow's types may not hold, `is_unsound`), with the checker's types,
  which are found by the tree's addresses (`types.rs`,
  `prom_types.rs`): until lowering is written in prom (step 7);
- the executables `prom build` makes carry each module's tree
  (`ast_codec`) and lower their flows from it when they start: the one
  use after lowering, until they carry the lowered program (the lowered
  TIR's codec, step 6);
- the selfhost programs linked into prom carry each file's declarations
  as a tree without the flows' bodies (`linking::declarations`): decoded
  only to lower the module's `ModuleDecls`, until those go into the
  image with the lowered TIR (step 6); the project with every tree, for
  a flow that leaves the typed engines, until step 7;
- the front end's tooling that pairs the checker's types with places in
  the source: `prom fmt`'s lists (`fmt::list_places`), until the
  checker's types come with lowering in prom (step 7);
- the tree's codec and reader (`ast_codec`, `ast_read`), the parse
  cache, `prom ast`'s tests: deleted with the tree (step 9).

**Same output.** Main (067c360) and this change, compared byte for byte
(times, dates and ports masked) on every `.prom` file of the repository
and of the tags v0.9.0, v0.12.0 and v0.15.0, on `native` and `vm`, each
also with `PROM_EVERY_FLOW_DYN=1`: the commands of §6.76 (`check`, `test
--offline` of each file and folder, `test` with a provider that answers
what the tests do not pretend, `test --estimate`, and for every test a
`run` of its flow with its inputs and its pretended answers, the trace
file it saves, `prom trace` and `prom replay` of it, and `run
--estimate`), and besides: `prom replay --to-test` of every trace, `run`
of each file without a flow or inputs, with a flow that is not there and
with a text, and `prom serve` of each file with tests (the list of
flows, a call of each test's flow with its inputs, a flow that is not
there, a call without inputs): 26,820 commands over 598 files in 139
folders and 1,115 tests, 2,672 traces among them; none differs (in a
second run, one trace of a slow run printed `1.1 s` where the masks
expect milliseconds, and was otherwise the same). `prom build` of nine programs
(the six examples with one flow and three bench programs), each prom with the
runtime library of its own source, and the executables run with each
test's inputs and pretended answers, on their machine code and with
`PROM_ENGINE=vm`, the trace each saves, and `--help`: the same, but for
what `prom build` prints of the executable's size, rounded to 0.1 MB,
which moves for three of them (11.1 → 11.2 MB): the runtime library
grew by the code below.

**Speed and size.** Main (067c360) and this change alternated at random,
20 runs each after 3 not counted (p10 of wall time, ms), `native` /
`vm`: `--version` 3.97 → 3.70 / 3.93 → 3.83, `check selfhost` 32.24 →
32.17 / 32.24 → 32.31, `check examples/shop` 4.57 → 4.71 / 4.96 → 4.78,
`test examples --offline` 5.98 → 5.94 / 5.83 → 6.16, `test
examples/shop/shop.prom --offline` 4.76 → 5.14 / 5.32 → 5.10, `run
bench/programs/fib.prom` (n = 20) 5.36 → 5.50 / 5.68 → 5.59, `run
bench/programs/records.prom` (n = 2,000) 8.32 → 8.33 / 29.62 → 29.79,
a test of 2,000 pretended record answers with a document 36.24 → 36.76
/ 36.40 → 36.71; measured again on `native`, 40 runs each, the last two
tests are 5.39 → 5.72 (fastest run 4.96 → 4.93) and 37.12 → 37.10: within
the noise. The declarations are lowered once per module, when first read,
in microseconds for these projects. `prom` for aarch64-apple-darwin,
stripped: 10,822,008 → 10,838,632 bytes (+16,624: lowering the
declarations, the `Lit` values of tests, and their types);
`libprom_rt.a` 19,261,728 → 19,303,336, an executable `prom build` makes
+30,592. The browser playground's module (`wasm-opt -Oz`, as
`playground/build.sh` makes it): 2,273,444 → 2,278,858 bytes, gzip -9
900,836 → 903,086, brotli -q 11 691,401 → 693,165 (+1,764).

**Next** (PROM-156, step 5 is built, §6.73): step 6, the lowered TIR's
codec, so that `prom build`'s executables and the selfhost image carry
the lowered program and the declarations instead of trees.

### 6.79. The lowered program as bytes: executables lower nothing when they start (PROM-165)

The sixth step of PROM-156 (removing the Rust syntax tree): one versioned
encoding of a lowered program, [tir-codec.md](tir-codec.md), which the
executables `prom build` makes carry instead of syntax trees, and which
the lowering written in prom (step 7) will produce. (§6.77 is PROM-163's.)

**What it holds.** A lowered program is a container (magic text, version
1, an 8-byte checksum of the rest) of three parts: each module's
declarations (`decls::codec`, the `ModuleDecls` of §6.78, by the module's
file), the typed program (`tir::keep`, the format the project's cache
already kept, §6.10: the type table, then each flow's TIR, its signature
and whether its types may not hold), and every flow lowered with every
value `dyn` before ownership (§6.74). The layout is LEB128 numbers,
zigzagged signed numbers, 8-byte little-endian doubles, texts and lists
with their length first, and no alignment, so it is the same on every
target. `keep`'s format is 6: it now writes each flow's questions (the
type written after `answer is`, the model, the documents by name, the
values asked about) and whether the flow's ownership is explicit. It
covers `bytes` (§6.77) as that change wrote it: the type (13), the kernel
functions 36 to 51 with their kinds of integer, checked as
`IntKind::of_code` checks them, and bytes values in constants (kind 10);
the shape `Schema::Bytes` of an answer or input is made again from the
type written, as every shape is.

**What is made again when it is read, not written.** What a question is
told: the shape of its answer is made from the type written and the
module's declarations (`Runtime::schema`), and each document's file from
the module's `knowledge` lines and the project's documents
(`Runtime::document_path`), as lowering does. So the bytes need no
`value::Schema` codec, and a kept program whose documents moved finds
them where they are now. Likewise each input's shape (as before) and how
each flow runs (`tvm::modes_of`).

**Executables (`prom-program 5`).** `prom build` writes the project's
lowered program (`runtime::lowered_program`: the typed program as it ran
in `prom build`, with the signatures ownership gave it, and each flow
lowered `dyn` with its layouts) where it wrote each module's tree and the
checker's types (`ast_codec`, `typing`). At start the executable makes the
project of its files with each module's declarations from the bytes and
no tree (`Ast::decls_only`), reads the type table and checks it against
the declarations, reads every flow's TIR and verifies it as lowering does,
checks the flows are the project's, and runs them
(`Runtime::carry_program`): nothing is lowered or type-checked, no tree
is decoded. A flow that runs with every value `dyn` (one whose types may
not hold, or every flow under `PROM_EVERY_FLOW_DYN=1`) takes the carried
flows lowered `dyn`, read the first time one runs, found in turn from the
flow run as lowering finds them, then pruned, made exact, given explicit
ownership and verified, as if just lowered (`tir_dynamic_each`): the same
program as `prom run` makes, and the same native code is found by each
flow's fingerprint. Bytes that are not such a program print
`<name>: the program in this executable cannot be read: <why>` and exit
with 1. The flows lowered `dyn` are read lazily, so they are refused
when a run first needs them: read, each verified before the passes after
it read it and again once its ownership is explicit, any failure stops
that run with ``error: the program in this executable cannot be read:
<why>; build it again with `prom build` `` and exit code 1, never a panic.

**Refusing what is not one.** Every count is checked against the bytes
left before anything is made of it, every tag and flag against those
there are, every type, register, block, constant and call against the
lists it names into, nested types and values against a depth; a part
must be used to its last byte. The checksum refuses bytes cut or changed
anywhere before any part is read, and what gets past it is checked
against the project and verified. `carry_tests` writes the lowered
program of three projects (one with questions, documents, several
modules and tests; one flow for each typed instruction; one whose flows
run with every value `dyn`), reads it back into a project with no tree
and finds the same declarations, the same TIR, modes and dumps, the same
bytes when written again, and the same results and questions on every
run, `dyn` or not; then changes the bytes at random (a bit, a run of
bytes, cut, a byte put in or taken out), whole and each part behind a
checksum that matches, 1,200 times over, and reads made-up bytes of
every length up to 300: refused, never a panic. It also writes, behind a
checksum that matches, flows lowered `dyn` that are bytes of nothing,
none, one not sound and one missing: the program starts, and a run with
every value `dyn` stops with the error above; and 400 random changes of
that part, each made into the program a run takes: the program or the
error, never a panic. (A flow changed so may loop for ever, as a program
written so can; it is not run.) Reading a type table refuses a list,
table, optional or structural record that names a type not before it (a
table that holds itself would have no layout), and a flow's TIR that names
a type not in the table anywhere (what it gives, its bridge, `dyn`, its
calls), as the verifier assumes.

**The selfhost image (format 7)** holds each selfhost file's declarations
as `decls::codec` bytes where it held a tree of them (§6.78): decoded the
first time a module's declarations are read (`Ast::lazy_decls`), never
into a tree; 859,018 → 827,081 bytes. **Programs that ask** are kept
between processes: the second `prom test examples/support --offline`
reads the program kept with the project (read and verified in 18 µs)
instead of lowering it again.

**For a writer in prom (step 7).** Every number but doubles and the
checksum is LEB128, and every list says its length first, so a writer
fills one list of bytes front to back (with prom's `bytes` type, §6.77,
or a list of integers 0 to 255), with integers as bits (§6.75) for the
groups of seven bits; a part that is itself bytes is written apart and
then put in after its length.

**Same output.** Main (284436b) and this change, compared byte for byte
as in §6.78 (every `.prom` file of the repository and of the tags
v0.9.0, v0.12.0 and v0.15.0, on `native` and `vm`, each also with
`PROM_EVERY_FLOW_DYN=1`; `check`, `test`, `run`, traces, `prom trace`,
`prom replay` and `--to-test`, `prom serve`): 26,820 commands, 2,672
traces among them; none differs. `prom build` of ten programs (the six
examples with one flow, `examples/support/support.prom` with its three
modules, three bench programs), each prom with the runtime library of
its own source, and the executables run with each test's inputs and
pretended answers on their machine code and with `PROM_ENGINE=vm`, each
also with `PROM_EVERY_FLOW_DYN=1`, the trace each saves, and `--help`:
120 results, the same but for what `prom build` prints of the
executable's size, rounded to 0.1 MB, which moves for seven of them
(11.1 → 11.2 MB). Again after `bytes` (§6.77) was merged, on main
a1c8792: those ten programs, 120 results, and `prom build` of each of the
43 flows of `tests/fixtures/offline/bytes.prom` that has tests, run with
each test's inputs in the same four ways, 406 results: the same but for
the size printed (11.3 → 11.4 MB for nine of the ten, 12.4 → 12.5 MB for
the 43).

**Speed and size.** An executable starts sooner: main and this change
alternated at random, 30 runs each after 3 not counted (p10 of wall
time, ms, and of CPU time), on machine code: `fib` with n = 1 5.99 → 4.68
(CPU 4.34 → 3.06; fastest run 5.83 → 4.56), n = 20 6.05 → 4.91 (CPU 4.39
→ 3.18); `records` (n = 2,000) 8.99 → 7.79 (CPU
7.31 → 6.21); with `PROM_ENGINE=vm`, `fib` 5.84 → 4.71, `records` 30.25 →
29.16; about 1.2 ms (a fifth of `fib`'s run) that went to decoding the
trees and lowering. The two programs that ask take as long (37 ms, 122 ms:
the provider used here is a shell script). `prom` itself (p10, 20 runs,
`native` / `vm`): `--version` 3.84 → 3.75 / 3.90 → 3.77, `check selfhost`
31.83 → 32.15 / 31.64 → 31.59, `check examples/shop` 4.43 → 4.40 / 4.61 →
4.75, `test examples --offline` 5.81 → 5.63 / 5.78 → 5.66, `test
examples/shop/shop.prom --offline` 4.98 → 4.77 / 4.90 → 4.67, `run
bench/programs/fib.prom` (n = 20) 5.01 → 5.17 / 5.33 → 5.24, `run
bench/programs/records.prom` (n = 2,000) 8.17 → 8.00 / 29.03 → 29.32, a
test of 2,000 pretended record answers with a document 35.89 → 36.11 /
35.63 → 35.78: within the noise. `prom` for aarch64-apple-darwin,
stripped: 10,838,632 → 10,871,816 bytes (+33,184: the readers and
writers of the declarations, the questions and the container, and the
flows lowered `dyn` taken from bytes); `libprom_rt.a` 19,302,160 →
19,364,808; an executable +57,744 to +74,256 (its program is now its
TIR, not its trees; the tree's codec and lowering are still linked, see
below). The seed is unchanged. The browser playground's module
(`wasm-opt -Oz`): 2,278,858 → 2,268,502 bytes, gzip -9 903,086 →
885,862, brotli -q 11 693,165 → 680,463 (−12,702: the image's
declarations are smaller than their trees).

**What still reads the tree:**

- lowering (`tir::lower`, `lower_decls`, `Bridge::new`, `is_unsound`)
  with the checker's types found by the tree's addresses (`types.rs`,
  `prom_types.rs`), in `prom` and in `prom build`: until lowering is
  written in prom and writes this format (step 7);
- the selfhost image's declarations are made from each file's tree when
  prom is built (`linking::declarations`), and the project with every
  tree for a flow that leaves the typed engines: step 7;
- an executable no longer reads a tree, but the runtime library is
  still the whole crate, so the tree's codec (`ast_codec`) and lowering
  are linked into it, unused; they go when the tree does (step 9) or
  when the runtime library is cut down to what an executable runs;
- `prom fmt`'s lists (`fmt::list_places`): step 7;
- the tree, its codec and reader, the parse cache, `prom ast`: deleted
  in step 9.

**Next** (PROM-156): step 7, lowering written in prom, producing this
format.

### 6.80. Every file read by a check kept under its own text (PROM-166)

A fix to the cache of what the prom parser reads of each file
(`.prom-cache/selfhost-typed/`, `.prom-cache/selfhost/`, §6.11, §6.53).
(§6.77 is PROM-163's, §6.79 PROM-165's.)

**What was seen.** Once, on CI (`native x86_64-unknown-linux-musl`, PR
#132), `typed_runs_agree_with_every_value_dyn` failed on its last 109
runs: every `prom run` of a file of `tests/fixtures/offline/` on `vm` and
on `native` stopped with `prom: the front end written in prom failed:
there is no item 139: the list has 62 items, numbered from 1 to 62`, the
same for every file; the runs with every value `dyn` passed. A file with
no `prom.toml` is a project of every file of its folder, so all those
runs checked one project of 30 modules; 62 is the number of lines of
`gaps.prom`, and 139 the line of a token of `bits.prom`, the first
module: `places.prom` looked a token of `bits.prom` up in the lines of
`gaps.prom`.

**Why.** A check on the typed engines is given what the cache keeps typed
of each file (`GivenTyped`, the field `read` of each item of `sources`,
written into the input made typed); `check_sources` reads the files
whose `read` is missing and gives back what it read of them, in order,
and `Session::check_showing` pairs those reads with the files it did not
give, in order, to keep them in the cache. A run with every value `dyn`
(`PROM_EVERY_FLOW_DYN=1`, the third engine of `tests/engines.rs`) took
the typed engines' path to the cache, but `Runtime::typed_run_at` went
to the dynamic run without what was given typed: the run read those
files again and gave back a read for each of them too, and the first
reads were kept under the texts of the files the run was to read. Here
`gaps.prom` was kept with what the parser reads of `bits.prom`; every
later check of the project loaded that entry (the project's own entry,
§6.54, is made of the files' entries) and failed, and wrote nothing, so
the failure stayed.

It needs a cache that keeps some files of a project typed and not
others. In that test the folder's cache goes over its size limit (100 MB,
`crate::cache::gc`): each of the 30 targets writes an entry of the whole
project (`selfhost-project`, about 4.5 MB each), and a sweep removes the
entries used least recently, sometimes some files' entries and not
others, depending on when each was last read (a read sets the time of
an entry older than 10 minutes). The next run with every value `dyn`
then wrote the wrong entry. How long each run took decided it: a rerun
of the same commit passed.

**What changed.**

- `Runtime::typed_run_at` gives what was given typed as `Value`s (put in
  the items, as for a flow that does not run typed or another program's
  layouts) whenever the flow runs on the dynamic path, with every value
  `dyn` included: every run sees each file's `read`, typed or not.
- `Session::check_showing` checks that the run gave back exactly one
  read for each file it was to read (`TakenTyped::count`, or the reads
  given as `Value`s): one more (never, but for a bug) is an error, and
  nothing of the run is kept, rather than a file kept under another's
  text or a tree given to another module.

The format of entries is the same: an entry written wrong before is in
the folder of a build of prom before this one (`gc::build_name`), which
this one never reads.

**Tests.** `tests/cache.rs`,
`a_check_with_every_value_dyn_keeps_each_file_under_its_own_text`: on
`examples/support`, after a warm check (on `vm`, then on `native`), the
project's entry and the last file's entries are removed, a check with
every value `dyn` is run, then checks on `vm` and on `native`: each
prints what a check without the cache prints. Before the fix the checks
after the one with every value `dyn` reported `support.prom` with the
declarations of `billing.prom` (11 errors); with the error alone, the
check with every value `dyn` failed. It runs on every target CI tests.

**Speed and output.** Main (284436b) and this change, release builds,
alternated at random, 20 runs each after 3 not counted (p10 of wall
time, ms, `native`): `--version` 3.75 → 3.67, `check
examples/shop/shop.prom` 4.84 → 4.65, `test examples/shop/shop.prom
--offline` 5.16 → 5.21, `check selfhost` 32.61 → 32.39, `test examples
--offline` 6.38 → 6.20: within the noise (the check of the reads is a
comparison of two counts). `check --json` of `examples/shop/shop.prom`
and of `tests/fixtures/offline/`, `test --offline` of `examples/` and of
`tests/fixtures/offline/`, and `check selfhost` print the same on `vm`
and on `native`.

**Left as it is.** Each target of a folder without a `prom.toml` keeps an
entry of the whole folder's project, so `tests/fixtures/offline/` (30
targets) fills about 135 MB and is swept while the tests run; a sweep
removing some files' entries is now harmless, but those entries could be
smaller (one entry per set of texts rather than per target).

### 6.81. Failure as a value and permissions, as built (M12 S4, PROM-168)

The fourth step of the system layer (spec/system.md §17): outcomes,
`try`, `or stop` (§6 there) and permissions (§7), with the first
operations that use them, `read text of file`, `read bytes of file` and
`file p exists`. The language side is in core.md §5.17; where the design
left a choice, system.md's *As built (S4)* says what was chosen.

**Carried.** The lowered program's bytes (§6.79, spec/tir-codec.md) name
all of it, at version 6, which no release has read: types 14 (`outcome
of`, then its value's type) and 15 (`system problem`), kernel functions 52
(an operation of the system, n = 2 × the operation + 1 if tried; any other
n refused) and 53 (`or stop`), and `outcome of X` as written in a
declaration (`typename` 5, `decls/codec.rs`). Nothing else is new there:
narrowing and `system reads files` are the checker's and are not lowered,
and a project's grants travel in its `prom.toml`, which an executable
carries among its files but needs no more than before (it reads only the
copies it holds). `tvm/carry_tests.rs` writes, reads back, runs (on the
typed VM and with every value `dyn`) and damages the program of
`tests/fixtures/offline/outcomes/`, as it does those of §6.79.

**Names.** As in S1 to S3 (§6.75, §6.77), the parser names each operation
by its words: `"read text of file"`, `"read bytes of file"`, `"file
exists"` (`file <value> exists`, the path read at the `+`/`-` level, the
parser going back when no `exists` follows, so `file` stays a name),
`"try"` (a call of one value, the operation's call, read where `of`
phrases are read, only when a value follows `try` on the line) and `"or
stop"` (`or` followed by `stop`, which no yes/no `or` can be). `outcome of
X` is a type node, `outcome_type`, kept in the cache's tree codec (tag 5)
and in `decls::TypeName::Outcome`; `system problem` and `problem kind`
are two-word named types.

**The checker** (`calls.prom`, `values.prom`, `statements.prom`). The
types are texts as before: `outcome of X`, `system problem`, and the
problem kind written as the inline choice of its fifteen answers. An
outcome is a choice with fields everywhere the checker asks
(`is_choice`, `is_variant`, `options_of`, `option_fields`): `done` with
`value: X`, `failed` with `problem: system problem`; `system problem` is
a record (`is_record`, `record_fields`). `outcome.done { value: v }` and
`outcome.failed { problem: p }` are typed by where they go, or by their
value when nothing is wanted; `outcome of unknown` (a failure made with
no value) is assignable to every outcome. `try` checks that its value is
an operation (E0401), and a line that is only a `try` is E0403; `x or
stop` takes an outcome (E0250) and gives its value type; `r otherwise d`
on an outcome checks `d` against the value type. Each operation adds
`reads files` to what its flow uses (`walk.system`); `report_of` closes
that set over the flows each flow runs, as it does for `uses_ai`, and
`output.prom` prints a flow that does not ask the AI and uses the system
as `system` followed by what it uses. `outside_read` gives E0420 for a
path written as one text that leads outside the project (a `..`, an
absolute path, or `~` when something is granted) and outside every folder
granted, the grants being given to the checker in the project record
(`permissions`: the folders made whole by Rust, `Permissions::reads`,
the root and the home folder). The narrowing that §6.3 there relies on is
new for every choice with fields: `variant_facts_when_no` gives the other
option for `x is o` when the choice has two and `x` is never missing, and
`check_when` gives `otherwise:` the one option no arm handled.

**Types and layouts.** `Type::Outcome(value)` and `Type::Problem`
(`types.rs`), interned on demand (`Types::outcome`, `Types::problem`),
each with its variant or record shape registered as declared ones are:
an outcome is a choice with fields whose options are `done` and `failed`
(`OUTCOME_OPTIONS`), so the layouts (`typed/layout.rs`: `Kind::Variant`,
`Kind::Record`), `IsOption`, `OptionField`, `switch` on an option, `x is
o` and the lowering of `when` work on it unchanged, given
`Types::options` for the option names where they read
`Type::Choice { options }` before. The kept formats gained the type codes
14 (outcome) and 15 (problem) (`tir/keep.rs`), and the schemas of values
given from outside (`system::outcome_schema`, `problem_schema`).

**Kernel functions.** Two new `KFn`s, codes 52 and 53 in `tir/keep.rs`:
`System(code)`, where the code is the operation and whether `try` is
before it (`Op::code`: `op * 2 + tried`), and `OrStop`. Each is one
function of `runtime/system.rs` (`call`, `or_stop`), called by
`t_kernel_on` (`kernel.rs`), by native code through `kernel_apart`, and,
for flows run with every value `dyn` (§6.74), by `system::dyn_call` from
`dyn_builtin` with the same values (`"try read text of file"` for an
operation after `try`); so every engine reads the same file the same way,
and gives the same outcome, problem and message by construction. A tried
operation makes its outcome as a `Value` and writes it into the
register's layout (`t_adopt_made`): outcomes are made once per operation
on a file, never in a loop the kernel could keep in registers. `r
otherwise d` on an outcome is lowered inline: `IsOption` on `done`, then
`OptionField` of its `value` or `d`, worked out only when it failed; an
optional outcome the checker knows is there is narrowed first. `read
file p` is `ReadFile` as before, now through `system::call`, so it reads
granted folders and words its errors as it did.

**Paths and permissions** (`runtime/system.rs` `place`,
`permissions.rs`). A path is refused when empty (`"not valid"`). A path
of plain parts (no `..`, not absolute, no `~` where something is granted)
is the project's, from its root: read from the copies of a project in
memory (an executable made by `prom build`, the playground), or followed
on disk with its links and refused when it leads outside the project and
every grant. Any other path is refused with the same messages `read file`
always gave when nothing is granted, and in memory; otherwise it is made
whole (`~`, the root, `.` and `..` taken away), checked against the
grants, followed, and checked again, so a link out of a granted folder is
refused. The grants are those of `[permissions]` (`project::Config`,
E0209 for an unknown kind or a value of the wrong shape), or, for a
single file, of `prom run --allow` (a value set once per process before
the project is loaded, read where a project without `prom.toml` gets its
configuration). The trace of a run has a `permissions` object when
anything was granted. Every comparison of paths, the checker's and the
run's, is of `permissions::slashed` forms (`/`, the parts joined by `/`;
on Windows the drive first, no `\\?\`, lower case): the checker gets the
root, the home folder, the grants, the drive a path from `/` is on and
whether to fold case so written (`checker.permissions`), and the run
compares with `permissions::within`, each granted folder as written and
with its links followed (Windows' short names and macOS's `/tmp` link
are both found).

**Equivalence.** Main (8daa5c7) against this step on it, each built
from its own sources, over the repository and the tags v0.9.0, v0.12.0
and v0.15.0 (139 folders, 600 files, 1210 test cases; every command on
`vm` and `native`, each with and without every value `dyn`; 27,640
commands with 3,052 traces, their `prom trace` and `prom replay`): 24
differ. Sixteen are the one intended change: `prom check tests/fixtures/
errors/builtin_args.prom` (in each of the four corpora, on each engine and
way) shows the flow `tidy`, which reads a file, as `system reads files`
where it showed `fixed`. The other eight are the time a trace took (`took
1.1 s` against `took N ms`, some one way, some the other) in offline runs
on `native` with every value `dyn` while the machine's load was 100 to
150; the harness hides only times under a second. Executables: each of
the 22 flows tested in `tests/fixtures/offline/outcomes/`, made into an
executable by `prom build`, gives what `prom run` gives for each of its
tests, on the compiled code and on `vm`, with and without every value
`dyn` (136 runs, none differing).

**Speed and size.** Release builds of main (229416d) and this step on it (measured before the rebase onto 8daa5c7),
Apple M1 Max, a load of 6 to 8, 30 runs of each alternated, ms, best /
median (`check selfhost` 60 runs):

| command | engine | main | this step |
|---|---|---|---|
| `--version` | native | 3.84 / 3.90 | 4.02 / 4.10 |
| `check selfhost` | native | 32.48 / 33.18 | 33.43 / 33.79 |
| `check examples/shop` | native | 4.64 / 4.84 | 4.48 / 4.70 |
| `test examples --offline` | native | 5.75 / 5.85 | 5.82 / 5.90 |
| `run fib.prom` (n 20) | native | 5.17 / 5.46 | 5.34 / 5.50 |
| `run records.prom` (n 2000) | native | 8.21 / 8.48 | 8.15 / 8.33 |
| `test asks.prom --offline` | native | 35.57 / 36.27 | 35.77 / 36.06 |
| `--version` | vm | 3.88 / 3.92 | 3.68 / 3.72 |
| `check selfhost` | vm | 32.71 / 33.26 | 33.20 / 33.76 |
| `check examples/shop` | vm | 4.36 / 4.42 | 4.41 / 4.83 |
| `test examples --offline` | vm | 5.61 / 5.75 | 5.88 / 5.94 |
| `run fib.prom` (n 20) | vm | 5.26 / 5.41 | 5.33 / 5.43 |
| `run records.prom` (n 2000) | vm | 28.96 / 29.25 | 29.22 / 29.44 |
| `test asks.prom --offline` | vm | 35.48 / 36.18 | 35.50 / 35.96 |

Every output is the same. Running is unchanged within the noise; checking
pays about 0.1 ms to start (a larger checker image) and about 1 to 2 % on
the selfhost sources (the same input on both: the new phrases are tried
where a value or a type starts, and a field's type asks one more
question); inlining the record test and trying `system problem` only
after `system` took back about half of it. Sizes: the stripped `prom`
binary 11,003,936 to 11,169,136 bytes (+165,200, +1.5 %);
`libprom_rt.a` 19,502,112 to 19,692,624; the playground, after `wasm-opt
-Oz`, 2,347,347 to 2,412,075 bytes (gzip 930,286 to 956,142, brotli
714,136 to 731,096: +16,960, +2.4 %).

### 6.82. Lowering's types worked out in prom (PROM-169)

The seventh step of PROM-156 (removing the Rust syntax tree) is lowering
written in prom, in three parts: 7a the types each flow is lowered with,
7b expressions and statements, 7c records, `with`, `when`, `together` and
`ask`. This is 7a, and what the other two need from it: a way to name a
node without the Rust tree, a way to hand prom's result to Rust, and a
switch to run either side or both. (§6.81 is PROM-168's; this covers what it added.)

**What part of lowering it is.** Before the TIR of a flow is made, lowering
takes a `Types`: the type table, interned type by type; the type of every
value and of every `ask`'s answer; each flow's inputs, what it gives and
whether it is unsound; the fields of each record type and the options of
each choice with fields. `prom_types::types` makes it by replaying the
prom checker's log of types (`typing`, §6.56) on the Rust trees, and
`Types::finish_flow` then works out, for each flow, definite assignment
(the values that may be read unset, the statements that make a variable
that may be unset, what each `run` and handover surely sets) and the joins
of the variables (a least fixed point of at most 16 rounds, holes filled
from what was written). `selfhost/lower.prom` (2,017 lines) does all of
it in prom, from the parser's trees and the checker's log, in 72 flows: the replay
(`flow_of`, `structural_at`, the interning and the table's operations
`join`, `fits`, `widens`, `common_record`, `holds_dyn`), definite
assignment (`a_block`, `a_stmt`, `a_expr`) and the joins (`refine`,
`r_block`, `r_stmt`, `r_expr`). `outcome of X` and `system problem`
(§6.81) are interned as `Types::outcome` and `Types::problem` intern
them, with their options and fields, and the problem's fields are a
record's everywhere a record's are (`fits`, `widens`, the joins, a field
read). What it replaces in Rust is about 1,500
lines (`prom_types.rs`'s replay and `types.rs` from `finish_flow` on);
those stay, as the default and as the reference.

**Naming a node.** Rust keys its types by the address of a node of its
tree, which prom cannot see. A flow's values and statements are numbered
instead, from 0, in the order a walk of its body meets them
(`tir::walk_stmts`, the walk lowering itself makes). The parser written
in prom and the Rust tree read from its trees (`ast_read`) have the same
nodes in the same order, so `lower.prom` (`number_block`, `number_stmt`,
`number_expr`) and Rust (`prom_types::numbered`) count alike, and no
number has to come from the parser or be added to its trees. The
checker's log names a value by its kind and the places it starts and
ends, which `lower.prom` looks up in the numbers it made; a record written
out without a type keeps the numbers of its fields' values for the
structural type made of them.

**The handover.** Rust runs `lower.flow_types` with the text of each
module and the checker's `typing`; it reads each module again with
`parser.read_of`, works the types out and gives one `bytes` (§6.77):
magic `prom flow types`, version 1, the type table as the typed program
starts with it (tir-codec.md §4) and each flow's types by number
([tir-codec.md](tir-codec.md) §9). `prom_types::decode` reads it into the
same `Types` (`FlowTypes::from_parts`, by node address again), refusing
bytes that are not the project's (the table against its declarations,
every flow at its place, every number below the flow's count of values or
statements, every byte used). The bytes are built with `add … to buf` on
a `bytes` held once, so in place (§6.77); handing them over is a copy of
one buffer, about 0.3 MB for the selfhost project.

**`PROM_LOWER`.** `rust` (the default, and any empty value) is lowering as
it was: `lower.prom` is not run, nor even read. `prom` lowers with the
types `lower.prom` worked out (and Rust for everything else of
lowering). `compare` works them out both ways, lowers with Rust's and,
at the first difference, stops with exit code 101 and says where it is:
the type number and both types, or the flow, the value (its place and its
first 40 characters), the `ask`, the variable or the `run` that differs.
With `prom` and `compare`, a failure of `lower.prom` or bytes it gives
that Rust refuses stop the command the same way: these come from prom's
own code, never from the user's. Another value is refused with exit
code 2. `PROM_TYPED_STATS=1` prints how long each side took. Lowering
runs when the project's typed program is not in its cache (§6.10), so a
comparison is made once for each project, as the types are worked out.

**Linked on first use.** `lower.prom` is one of `selfhost::TOOLS`: its
flows are in a part of their own of the program linked into prom, read
the first time one of them runs (§6.70), so a command that does not set
`PROM_LOWER` reads nothing of it. The playground leaves it out
(`PLAYGROUND_LEFT_OUT`, §6.68): its module does not hold it.

**Tests.** `selfhost::tests::lowering_s_types_from_prom_are_rusts`: the
types of the selfhost project (`lower.prom` included) worked out by
`lower.prom` are Rust's, a value whose type was changed is found and the
flow named, and the bytes cut at five places, with a byte more, or with a
byte changed every 1% of their length are refused or read, never a
panic. `tests/cli.rs`, `lowering_s_types_worked_out_in_prom_are_rusts`:
`test --offline` and `build` of `examples/shop` and `examples/support`, on
`native` and `vm`, with `PROM_LOWER=prom` and `compare`, print what they
print by default, and `lower.prom` ran; so does `test --offline` of
`tests/fixtures/offline/outcomes` with `compare`; `PROM_LOWER=python` is
refused.

**Measured.** Release builds, macOS arm64; main is 8daa5c7, before
PROM-168. Rebased on PROM-168 (1e166a0), the same sweep with
`PROM_LOWER=compare` gives 1,302 targets, 3,704 commands, 740 of which
lowered a project (235 builds, 214 tests, 291 runs): no difference, and
with `PROM_LOWER=prom` no failure; `tests/fixtures/offline/outcomes`
(its tests and builds of four of its flows), `permissions_granted` with
its refused read removed, and the selfhost project compared the same.

- *The same types.* `PROM_LOWER=compare` on every `.prom` file and every
  folder of the repository (the test fixtures and `selfhost/` among them)
  and of v0.9.0, v0.12.0 and v0.15.0, each target in a copy of its own
  with empty caches: 1,287 targets, 3,662 commands (`build T -o x`, `test
  T --offline`, `run F` of its first flow), of which 736 lowered a
  project (234 builds, 211 tests, 291 runs): no difference. The others
  stop before lowering (errors in the program, forms prom no longer
  takes, a build that needs `--flow`). With `PROM_LOWER=prom`: the same
  736, no failure. The selfhost project itself is compared by the unit
  test above and by `run selfhost/lexer.prom`, whose project it is (792
  flows). Main's equivalence harness, every file and folder of the same
  four trees on `native` and `vm`, with and without every value `dyn`
  (`check`, `test` offline, with a fake provider and `--estimate`, `run`
  of every test case with its trace, `prom trace` and `prom replay` of
  it, `serve`), with `PROM_LOWER=compare` on this change's side: 27,640
  commands and 3,052 traces, the same output as main's, no command
  stopped on a difference, but for 203 whose times the harness does not
  mask (runs of over a second on a loaded machine, `took 1.1 s` against
  `took N ms`).
- *The default unchanged.* The same harness, main against this change
  with `PROM_LOWER` unset: 27,640 commands and 3,052 traces, the same
  output, but for 3 whose times the harness does not mask (`took 1.1 s`
  against `took N ms`).
- *Lowering's types, prom against Rust* (`PROM_TYPED_STATS=1`, empty
  caches, median of 7): the selfhost project (15 modules, 792 flows)
  93.7 ms against 7.2 ms, 13 times slower, of which `lower.prom` runs
  88.3 ms (the part of its flows read on first use included) and
  `decode` the rest, for 207,230 bytes; `test --offline` of each example
  0.29 to 0.49 ms against 0.02 to 0.04 ms, 12 to 16 times slower. Of
  the 88 ms (measured by stopping `lower.prom` after each part), reading
  the 15 modules again with the prom parser is about 35 ms, numbering the
  values and statements about 15 ms, the replay of the log about 18 ms,
  definite assignment about 9 ms, the joins about 7 ms and writing the
  bytes about 9 ms. Keeping the tables that grow
  (the types of the values, the places looked up, the names made) apart
  from the state record while they change, so that each is changed in
  place rather than copied, took it from 155 ms to 88 ms.
- *What would make it faster.* Taking the trees the check has just read
  rather than reading each module again (about 40% of the time);
  numbering the values in the checker's log itself, which walks them in
  the same order, rather than by kind and place, which removes the tables
  keyed by text that numbering fills; and lists of integers indexed by
  number, changed in place, for the type of each value, instead of tables
  keyed by text (the blocker of in-place item update in a list held in a
  record). None of it is on the default path, which does not run
  `lower.prom`.
- *Speed of the default.* Main and this change alternated at random, 20
  runs each after 3 not counted, p10 of wall time in ms, `native`:
  `--version` 3.79 → 3.79, `check selfhost` 31.98 → 31.74, `check
  examples/shop` 4.40 → 4.31, `test examples --offline` 5.65 → 5.46,
  `test examples/shop/shop.prom --offline` 4.78 → 4.68, `fib` 5.14 →
  5.06, `records` 7.93 → 8.18 (again, 40 runs: 7.98 → 8.01), `test
  asks.prom --offline` 35.66 → 35.62; on `vm` (15 runs) within 0.35 ms
  of main each way (`test examples --offline` 5.53 → 5.87, again with 40
  runs 5.66 → 5.55): within the noise. Outputs the same.
- *Sizes.* `prom` 12,260,224 → 12,733,216 bytes (+3.9%: the 72 flows of
  `lower.prom`, their TIR and machine code in a part of their own, and
  their declarations); the seed 2,908,698 → 3,204,901 bytes; the
  playground's module (`wasm-opt -Oz`) 2,337,989 → 2,338,333 bytes, brotli
  700,049 → 701,364 (+0.19%), as it leaves `lower.prom` out.

**What is left of step 7.** 7b, the TIR of expressions and statements,
and 7c, records, `with`, `when`, `together` and `ask`, written in prom
the same way: `lower.prom` goes on from these types to the TIR of each
flow, given as tir-codec.md §7 writes it, and `PROM_LOWER=compare` compares
the TIR, flow by flow, as it compares the types now. They need what this
step made: the numbering of values and statements (a register or a block
is named by it), the type table built in prom, `bytes` built in place for
the handover, and the switch. Before them, the costs above: the trees
taken from the check rather than read again, and per-value lists changed
in place, since lowering every flow is more work than its types. Step 8
then makes `prom` the default and keeps the seed's TIR made by it; step 9
deletes `lower.rs`, `prom_types.rs` and `ast*.rs`.

### 6.84. Lowering's types in prom, made fast (PROM-172)

§6.82 left `selfhost/lower.prom` 13 times slower than the Rust it
replaces: 93.7 ms against 7.2 ms for the selfhost project. Steps 7b and
7c build on its structure, so it is made fast first. (§6.83 is
PROM-171's.)

**What changed.**

- *The trees of the check.* With `PROM_LOWER` set to `prom` or `compare`,
  the check runs `lower.check_sources`, not `checker.check_sources`. It
  runs the check, keeping the trees the check has just read, and when
  there is no error it works out the types from those trees. It hands
  them over in `lowered` of the check's `typing` (an optional `bytes`).
  `prom_types::prom_bytes` takes them from there, so no module is read
  twice. `flow_types`, which reads the modules again, stays for a
  `typing` that comes from elsewhere. With `PROM_LOWER` unset, nothing of
  this runs.
- *One walk, values in bytes.* The values of a flow are numbered by the
  same walk that works out definite assignment (`a_block`, `a_stmt`,
  `a_expr`), with no walk of its own. What is known of each value is kept
  in a `bytes` written over in place, 32 bytes per value at `number * 32
  + 1`:
  - where the value starts (8 bytes);
  - where it ends, times 32, plus its kind (8 bytes);
  - its type plus 1, with 0 for none (4 bytes);
  - the number after the last value inside it (4 bytes);
  - how many values before it may hold a hole (4 bytes).

  The buffer is kept from flow to flow and grows only when a flow has
  more values than any before it. This replaces the tables keyed by text
  (`"start:end:kind"`) and the per-value lists.
- *The log matched by slots.* The checker's log names a value by its kind
  and the places it starts and ends. Each value is put in a table of
  8-byte slots, a `bytes` hashed on its start and end (a multiply-xor
  hash, the next free slot on a collision). The slot holds the flow's
  stamp, so the table is never cleared between flows: a slot with an
  older stamp counts as empty. A record written out without a type is
  found by where it starts.
- *Rounds that skip.* Before the joins, `hot_values` counts, for each
  value, how many values before it may hold a hole: a type that is or
  holds `dyn`, or a record written out without a type. When a round of
  `r_expr` reaches a value whose count equals the count at its end, none
  of the values inside it can change. The round takes the checker's type
  and jumps past them.
- *Shared state not copied.* A flow given `st of now` while `now` is
  still used gets a shared state record, so changing a table in it
  copies the table. The hot paths now read without changing: the
  integer type's number is kept in the state (`ints`), `list_known`
  looks up `list of T` before interning it, and `declared` reads the type
  out of the table before it recurses. The scope's names are made
  without a table per name (`made_names` takes the scope's own lists and
  gives them back), and an input is found in the input names with `is
  one of`.
- *Writes of integer kinds in native code* (system.md §5.5). `set <kind>
  at i of buf to n` on bytes longer than 14 compiles inline when the
  buffer is a whole block held once and made as bytes or ASCII:
  - a bounds check;
  - a check that `n` fits the kind;
  - a store, byte-swapped for big endian.

  Anything else goes to the kernel as before: bytes kept in place, a
  shared or partial view, a block that is not ASCII, an out-of-range
  write, floats. 30 million writes take 0.09 s against 0.82 s through
  the kernel. Writing bytes no longer resets a character index that was
  never built (`bytes_write`).
- *Decoding.* `prom_types::decode` reserves room for the values' types
  up front, as `types` does, and reuses one `Numbered` across flows: 4.1
  to about 3.2 ms for the selfhost project.

**Measured.** Release builds on macOS arm64. The base is PROM-169
(256737b). The machine was loaded throughout (load average 20 to 40), so
the medians below are of runs alternated at random.

- *Lowering's types, selfhost project* (15 modules, 792 flows, about
  240 KB of bytes handed over): `lower.prom` went from 88 ms to about 13
  ms (`types_of`, inside the check, from a profile), and decoding to
  about 3.5 ms. Rust's `types` takes about 8 to 9 ms on the same
  machine. Of the 13 ms:

  | Part | Share | About |
  |---|---|---|
  | One walk: numbering and definite assignment | 29% | 3.7 ms |
  | Replay of the log, slots included | 25% | 3.2 ms |
  | Joins: rounds, `hot_values`, `joins` | 24% | 3.1 ms |
  | Scope and names | 10% | 1.3 ms |
  | Writing the bytes | 9% | 1.2 ms |
  | Reading the modules again | 0 (was 35 ms) | |

  Across all parts, about 11% of the time goes to text-keyed table
  lookups (the type table's `at` and `by_text`) and about 6% to
  releasing values.
- *End to end* (`run lexer.prom` on a copy of `selfhost/` with one module
  changed, empty caches, median of 11 in ms):

  | | `PROM_LOWER` unset | `rust` | `prom` |
  |---|---|---|---|
  | base | 199.7 | 203.5 | 299.1 |
  | this change | 199.9 | 198.4 | 210.0 |

  `prom` was 47% slower than `rust` and is now 6% slower. `check` of the
  same copy does not lower: 65.1 to 66.5 ms in every cell. `test --offline
  --no-cache` of each of the nine examples: every cell within 0.5 ms of
  the others, 5.7 to 7.6 ms; lowering an example takes 0.02 to 0.04 ms
  either way. `test --offline --no-cache` of `tests/fixtures/offline`
  (base, this change): unset 119.3, 116.6; `rust` 120.2, 120.8; `prom`
  140.2, 120.6.
- *The default path* (`PROM_LOWER` unset) runs none of this. Its cells
  above are within noise of the base.
- *The same types.* `PROM_LOWER=compare` with the sweep of §6.82 (every
  `.prom` file and folder of the repository and of v0.9.0, v0.12.0 and
  v0.15.0) finds no difference on either engine. Each run had 1,302
  targets and 3,704 commands (`build`, `test --offline`, `run`), of
  which 740 lowered a project (235 builds, 214 tests, 291 runs). With
  `PROM_LOWER=prom` the same sweep has no failure.
  `tests/fixtures/offline/bytes.prom` gains tests of long writes: in
  place, copied when shared, in a loop, at both ends, out of range, of a
  value that does not fit, and over the bytes of a text that is not
  ASCII. Both engines run them.
- *Sizes.*

  | | Base | This change | Change |
  |---|---|---|---|
  | `prom` | 12,914,352 B | 12,961,344 B | +0.36% |
  | Seed | 3,299,317 B | 3,380,115 B | +2.4% |
  | Playground (`wasm-opt -Oz`) | 2,403,192 B | 2,403,419 B | +227 B |
  | Playground, brotli | 719,744 B | 720,141 B | +397 B |

**Still slower than Rust, and why.** The prom side is about 13 ms of
lowering plus 3.5 ms of decoding, against 8 to 9 ms for Rust's `types`.
For the selfhost project that is about 12 ms end to end, 6%. These
costs remain:

- *Tables keyed by text are the only maps.* Interning a type looks it up
  by a key built as text (`"list 5"`) in a SipHash table. Rust hashes the
  type itself. A map keyed by integers, or a table with a faster hash for
  keys the program makes itself, would remove most of the 11%.
- *No array of integers changed in place but `bytes`.* Per-value data
  lives in `bytes` read with `signed 32 bit little endian at`, which
  works but costs a bounds check and a kind dispatch for each access. A
  `list of integer` whose `set item i of l to n` writes in place when
  held once, inline in native code, would do the same more plainly.
- *A record field given to a flow that takes it owned is copied.* `run f
  with st: st of now`, with `now` used afterwards, duplicates `st`, and
  the first change in `f` then copies the tables inside it. The hot paths
  avoid this by reading first. Ownership that moves a field out and puts
  it back around the call would remove it everywhere.
- *Decoding is a second pass.* The bytes are decoded into Rust's `Types`
  (3.5 ms). That cost goes away when lowering itself is in prom (steps
  7b and 7c).

## 7. Migration

Each phase is shippable: all tests green, default behaviour unchanged
until the phase that switches it, and every engine giving the same
output. Gains are estimates from §8 except where measured.

| Phase | What | Default changes | Expected gain on `prom check --selfhost --no-cache` (0.19 s today) |
|---|---|---|---|
| 0 | This design, the prototype (§8) | none | — |
| 1 | Hashed tables in the dynamic runtime (T2) | table internals | small (the checker's symbol tables); measured in T2 |
| 2 | Types recorded by the checker; lowering uses them; structural record types (T1, done: §2.6) | none (lowering's types get better: more typed instructions hit) | 0-5%; measured (§2.6): the front end's phases in one process 183 → 176 ms (−4%); a whole command about 5 ms slower (the selfhost programs typed once per process) |
| 3 | Layouts, `ToDyn`/`FromDyn`, fixed `Text` layout (T3, done: §3.10) | none | 0 |
| 4 | TIR, lowering, verifier (T4, done: §2.7); ownership pass (T5, done: §4.6) | none (`PROM_TIR_DUMP` only) | 0 |
| 5 | Typed VM, `PROM_ENGINE=typed` (T6, done: §6.6) | none | estimated 2-3× over today's VM; measured (§6.6): 204 → 243 ms (slower: the passes, conversions at `dyn` joins and an operation per TIR instruction), *descend* 1.5× faster |
| 6 | Typed native code: JIT, cache, `prom build` (T7, done: §6.2.1) | none (`PROM_ENGINE=typed-native`, `PROM_BUILD_TYPED=1`) | estimated 6-10× over today: 20-35 ms; measured (§6.2.1): 201 → 183 ms (compiling included), the front end in one process 168 → 106 ms, *descend* 5.4× faster |
| 7 | Counts not atomic, shared marking for `together` (T8) | none | 20-30% of what is left (§8, `typed/arc`) |
| 8 | Typed engines become the default; dynamic VM behind `vm-dyn` for one release, then removed (T9, done: §6.9; removed by PROM-157, §6.74) | yes | measured (§6.9): 212 → 89 ms (136 ms with an empty user cache; 161 ms on the typed VM) |
| 9 | Reuse, closed records, TIR inlining, bounds checks hoisted (T10, done: §4.8) | none | toward the 10 ms of the Rust front end; measured (§4.8): 72.6 → 65.3 ms (the front end in one process 53.1 → 42.8 ms; warm 35.7 → 33.9 ms), 3.7 times the Rust front end's 17.5 ms |
| 10 | The front end written in prom becomes the default; the Rust one behind `--rust-frontend` and `PROM_FRONTEND=rust` for one release, then removed (T55, done: §6.55; removed by T62, §6.62) | yes | measured (§6.55): `prom check --selfhost --no-cache selfhost` 23.5 ms against the Rust front end's 20.7; a warm command 0.12 to 0.57 ms behind it, on `native` and `vm` alike |

### Risks

- **A different value or message.** The typed engines must agree with
  the dynamic ones everywhere, including `number`'s whole-or-not, field
  order in output, integer overflow, and every error message. Mitigation:
  every observable value goes through `ToDyn` and today's code (§3.9); the
  dynamic VM and the tree interpreter remain as oracles in
  `tests/engines.rs`; property tests per instruction and per type.
- **Memory safety.** Layouts, moves and in-place updates are `unsafe` in
  the kernel and in generated code. Mitigation: the TIR verifier (types,
  count balance) on every flow; layout code tested under Miri; a debug
  build that counts live blocks and fails a test that leaks or frees
  twice; the selfhost programs as a large stress test.
- **Open records.** The `extra` word and widenings add cost and code to
  every record type that receives wider records (the selfhost parser's
  `node`). Mitigation: the closed-type analysis; widening is one
  allocation where today a whole record is allocated anyway.
- **Compile time.** Typed code is more code per flow than calls of
  `vm_step`. Mitigation: the native cache (ir.md §9); the typed VM for
  short runs; `opt_level` chosen by measuring.
- **Cranelift is not LLVM.** On the prototype's loop, Cranelift's code
  takes 1.8 times as long as rustc's (§8). Typed native code will not
  match Rust on tight loops by codegen alone; it will on code dominated
  by allocation, counting and calls, which is where prom loses today.
- **Two IRs during migration.** The dynamic IR and TIR live side by side
  for several releases. Mitigation: bridges per flow (§5.3) so either
  can call the other; the dynamic VM is removed one release after the
  switch.
- **The language's shape.** The selfhost parser threads an immutable
  `spot` through every flow and builds a `parsed` record per call, where
  the Rust parser mutates one position. Moves and in-place records make
  this cheap, not free: the prototype's recursive descent is 4.7 times
  slower than the Rust one written with mutation (§8). Closing that last
  gap is T10's work (reuse, inlining), not a reason to change the
  language.

## 8. Prototype

`bench/typed/kernels.prom` holds three kernels shaped like the selfhost
workload; `tests/typed_proto.rs` (ignored, experimental, used by nothing
else) times each:

- **vm** and **native**: the prom flows on today's virtual machine and
  native engine (compiling left out);
- **typed**: hand-written Rust in the shape TIR code would have: records
  as structs, in place, passed by address and given back by value;
  integers unboxed and checked for overflow; `value::Text` for texts;
  lists of items in place, copied on write, with counts that are not
  atomic; every flow a function of its own (`#[inline(never)]`) except
  those the IR already runs in place; inputs borrowed or owned as §4.2
  infers them; partial moves as §4.3 makes them; list positions checked;
  `repeat while` counted; failures returned, not unwound;
- **typed/arc**: the same, counts atomic;
- **rust**: the same algorithm as a Rust programmer writes it (an enum
  for a token's kind, the parser's position mutated in place, a
  `HashMap<String, i64>`).

Every way must give the same result. The kernels:

1. **scan**: make 200,000 tokens (`token`: kind, text, line, column),
   then for each the place where it ends (`end_of` of
   `selfhost/parser.prom`), summed.
2. **descend**: a recursive descent over 220,000 tokens of `1 + 1 * (3 +
   4) + ...`, threading a `spot` (position and errors) through `sum`,
   `product`, `primary`, each giving a `parsed` (ok, next spot, node).
3. **names**: count 200,000 names (500 different) in a `table of
   integer`, then look 200,000 up.

Apple M1 Max, release build, best of 7, wall time:

| Kernel | vm | native | typed | typed/arc | rust | vm ÷ typed | typed ÷ rust |
|---|---|---|---|---|---|---|---|
| scan | 50.6 ms | 52.8 ms | 2.82 ms | 3.59 ms | 1.22 ms | 18× | 2.3× |
| descend | 69.9 ms | 70.9 ms | 2.50 ms | 3.45 ms | 0.53 ms | 28× | 4.7× |
| names | 102 ms | 98.4 ms | 60.3 ms | 60.2 ms | 17.0 ms | 1.7× | 3.5× |
| names, table hashed (§3.6) | | | 13.6 ms | | 17.0 ms | 7.5× | 0.8× |

The typed model is compiled by rustc, which optimizes better than
Cranelift. To see how much, the second test (`typed_codegen`) compiles
the inner loop of *scan* both ways, over 2,000,000 tokens laid out with
fixed offsets (a compact stand-in: 16-byte short texts compared as two
words, 48-byte tokens):

| Compiled by | Time |
|---|---|
| rustc (LLVM) | 2.86 ms |
| Cranelift, `opt_level=none` (what `prom` uses today) | 5.15 ms |
| Cranelift, `opt_level=speed` | 5.12 ms |

What it shows:

- **The representation is the cost.** Today's native engine is no faster
  than the virtual machine on these kernels (as on the checker): machine
  code that calls the same runtime functions on the same values saves
  only the dispatch. Typed layouts, moves and unchecked calls take 94%
  to 96% of the time away on record, list and call work.
- **Codegen is second order.** Cranelift costs at most about 1.8× over
  LLVM on a tight loop, so typed native code should land about 10 to 15
  times faster than today on such code, against 18 to 28 times for the
  rustc-compiled model.
- **Atomic counts cost 27% to 38%** of the typed time where lists and
  texts are copied (§4.5).
- **Tables are a separate problem.** A sorted tree of `Text` keys costs
  as much typed as dynamic; a hash table with keys sorted only when shown
  is 4.4 times faster and beats Rust's default `HashMap` (SipHash and a
  `String` per key). It needs no types, so it comes first (T2).
- **The remaining gap to Rust** is the program's shape (a state record
  threaded and rebuilt per call instead of a position mutated), which
  ownership (§4.4) and T10 address.

Run it with:

```sh
cargo test --release --test typed_proto -- --ignored --nocapture --test-threads=1
```

## 9. Implementation tickets

| # | Title | Scope | Depends on | Tests | Expected gain |
|---|---|---|---|---|---|
| T1 | Types from the checker | The checker records a `TypeId` for every expression and the contextual type of every record literal, the join type and definite assignment of each variable; structural record types for literals without a type; lowering uses these types instead of its own `ir::Ty` (same IR otherwise). | — | Every program of the repository: the new types are never weaker than `ir::Ty` (a debug cross-check); `tests/engines.rs` unchanged; `PROM_IR_DUMP` snapshots | 0-5% (more typed instructions) |
| T2 | Hashed tables | `value::Entries` becomes a hash table of texts; keys sorted where an order shows (`keys`, JSON, printing, traces, equality independent of order). Dynamic runtime only. | — | All tests; new tests that `keys`, JSON and traces keep their order on tables built in many orders; `tests/engines.rs` | Table work 2-4× (kernel 3); a few % on the checker |
| T3 | Layouts and conversions | `src/typed/`: layout of every type (size, alignment, offsets, pointer map, niches, in place or boxed, `extra`); generated copy, drop and compare; `ToDyn`/`FromDyn` with today's checks and messages; `Text` with a fixed `repr(C)` layout. Not used by any engine yet. | T1 | Round trips `FromDyn(ToDyn(x)) = x` and `ToDyn(FromDyn(v)) = v` on every type of every program in the repository, values generated from the types; failing `FromDyn` gives today's message; Miri on the layout tests | 0 |
| T4 | Typed IR | TIR: typed registers and frames, typed instructions, `dyn` for the rest, lowering from the typed tree, bridges, the verifier; `PROM_TIR_DUMP`. | T1, T3 | TIR made and verified for every flow of the repository (examples, fixtures, selfhost); dump snapshots | 0 |
| T5 | Ownership | Borrow inference, liveness with field paths, moves, copies, precise drops, in-place `with`/`add`/`set t[k]`, the count-balance check in the verifier. | T4 | Verifier on every flow; a debug runtime that counts live blocks: every test ends with none; hand-written cases of moves and partial moves | 0 (enables T6, T7) |
| T6 | Typed virtual machine | `PROM_ENGINE=typed`: the VM runs TIR; kernel functions on typed values; bridges to the dynamic VM for anything not lowered yet; the playground can use it. | T5 | `tests/engines.rs` gains the engine (output, messages, exit codes, traces equal); property tests per instruction against the dynamic operation; `--selfhost=compare` on every example | Estimated 2-3× over today's VM on the selfhost front end |
| T7 | Typed native code | Cranelift from TIR: fixed offsets, inline integer and short-text work, direct calls with the convention of §5, cold failure blocks; the JIT cache keyed by layouts; `prom build` from TIR. | T6 | `tests/engines.rs` for the JIT and `prom build`; `tests/typed_proto.rs` turned into a benchmark of the real engines against the hand-written model | Estimated 6-10× over today: selfhost check 0.19 s → 20-35 ms |
| T8 | Counts not atomic | Signed counts: not atomic until marked shared; marking before `together`; immortal constants; long texts on the same scheme. | T6 | `together` examples and fixtures under a thread sanitizer build; stress test sharing values across branches | 20-30% of the remaining time on record and list work |
| T9 | Typed engines by default | `vm` and `native` mean the typed engines; the dynamic VM stays as `vm-dyn` for one release, then is removed with the dynamic IR; spec/ir.md rewritten for TIR. | T7, T8 | Full suite on all engines; CI benchmark of `prom check --selfhost --no-cache selfhost` with a regression threshold | The gains of T6-T8 for everyone |
| T10 | Toward Rust | Reuse of dying blocks, closed record types (no `extra`), inlining of small flows in TIR, bounds checks hoisted out of loops, Cranelift `opt_level` per flow. | T7 | Benchmarks against the Rust front end; `tests/engines.rs` | Selfhost check toward 10-15 ms |
| T11 | Benchmark harness | The kernels of `bench/typed/` and the selfhost phases timed on every engine against Rust, in CI (no thresholds at first, recorded per release). As built: programs of every common shape in `bench/programs/` against Rust twins in `bench/rust/`, `scripts/bench.py`, the `bench programs` job of CI, `bench/results/` (§6.19). | T6 | Every engine prints the checksum Rust prints, on every program | Keeps the gains; `native` 1.1-13x Rust by program, selfhost check 1.6x (measured) |
| T12 | The selfhost cache typed | `.prom-cache/selfhost-typed/`: what the prom parser gives kept as typed images, loaded in place and given to the run typed, the run's reads taken typed; the selfhost programs loaded on threads (§6.11). | T10 | Images load back as the values; bad images are not loaded and never panic; values given and taken typed are the values given and given back on every engine; `--selfhost=compare` cold and warm | Warm selfhost check 33.9 → 30.6 ms, cold 86.1 → 67.7 ms (measured) |
| T13 | The kept program ready sooner | The count balance and the frames' zeroing without allocating, kept flows verified as each is read, the largest first; fingerprints fed by `Hash`; the code of a whole program in one entry, read ahead (§6.12). | T12 | Fingerprints tell flows apart as before; packs bad or of another program are misses and never panic; the count balance as before on flows with one count changed; `--selfhost=compare` cold and warm | Warm selfhost check 30.7 → 26.5 ms, `vm` 40.3 → 37.0 ms (measured) |
| T14 | The checker's run shorter | Inputs copied whole taken; lifts from records kept in place; tables of a few keys not hashed; `split` and `lines` in one pass, `integer_of` and `is one of` typed, kernel functions and `set t[k]` straight from the slow path; the checker keeps what a walk knows, not the walk (§6.13). | T13 | The same results on every engine (walks and tables changed and kept, texts split); Miri on the new code; `--selfhost=compare` cold and warm | Checker's run 12.3 → 9.6 ms, warm selfhost check 26.7 → 24.1 ms, `vm` 38.0 → 35.3 ms (measured) |
| T16 | The prom lexer and parser faster | The parser reads chunks in place in the file's tokens and the lexer adds tokens to the file's list in place; one character of an ASCII text, `normalize` of a short one and a switch on texts by its first word in native code; texts compared with constants by their words; long lines not ASCII strings of their own; `split` eight bytes at a time; names, numbers and text literals read in the line (§6.15). | T15 | The prom lexer and parser the same as the Rust ones, on broken inputs too; the same results on every engine (characters of texts of every kind, switches of many cases); Miri on the new code; `--selfhost=compare` cold and warm | `--no-cache` selfhost check 54.3 → 44.2 ms, `vm` 134.3 → 127.7 ms; the lexer and parser in the process about 30 → 18.5 ms (measured) |
| T17 | Smaller results in the parser | Values, names and statements read into results kept in place instead of the 18-field `parsed`; records made by a plan and long switches on texts by a search in the typed VM; the files' tokens and trees left to the end of the process; the checker given the parser's lines (§6.16). | T16 | The prom parser the same as the Rust one, on broken inputs too; the same results on every engine; Miri on the new code; `--selfhost=compare` cold, warm and without the cache | `--no-cache` selfhost check 41.8 → 35.3 ms, `vm` 123.7 → 100.3 ms (measured) |
| T18 | Fewer trips to the allocator and the kernel | Integer comparisons exact where one side is bounded below 2^53; a few characters of an ASCII text cut in generated code; the items of a list dropped in one loop; small blocks from an arena of each thread; `split` and `lines` straight into their list and to the kernel (§6.17). | T17 | The same results on every engine, integers at the edges of 2^53 too; Miri on the arena; `--selfhost=compare` cold, warm and without the cache | `--no-cache` selfhost check 35.7 → 34.7 ms (33.1 in a second series), cold 43.1 → 40.4 ms, `vm` 102.6 → 101.1 ms (measured) |
| T19 | Values held in machine registers | Texts, optional texts and records kept in place of up to 80 bytes held in Cranelift variables, a word each, written to the frame only where the kernel, the typed engine, an unwind or the end of a flow reads it; registers most of whose instructions go to the kernel, and inputs never written, left in the frame (§6.18). | T18 | The same results on every engine, with every such register held too, on aarch64 and x86_64; `--selfhost=compare` cold, warm and without the cache | `--no-cache` selfhost check 32.8 → 30.2 ms (32.7 → 29.8 in a second series), cold 39.4 → 36.8 ms, in the process 22.3 → 19.1 ms; compiling 60 → 67 ms (measured) |
| T20 | Cheaper calls and records | Values and the depth given to compiled flows in machine registers, each flow making its own frame or none; small blocks made and freed in generated code from the thread's arena; `div`, `rem`, `+`, `-` by constants; `sort` of integers and texts typed; the frame stack's first chunk made once (§6.20). | T19, T11 | The same results on every engine (calls of every kind and width, the depth limit, arithmetic at the edges, `sort`), on aarch64 and x86_64; Miri on the frame stack and `sort`; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `records` 13.8x → 7.8x Rust, `descend` 7.5x → 4.4x, `fib` 4.5x → 2.7x, `collatz` 4.0x → 1.8x, `lists` 4.5x → 1.0x; `--no-cache` selfhost check 30.1 → 28.5 ms (measured) |
| T21 | Texts built in place, lists and calls that cost less | `for each c in characters of t` walked without the list; `a + b` appending to `a` in place when `a` dies there; `integer_of` and `text_of` straight to the kernel, `integer_of` read quickly; frames made only on the cold paths that need them; a list's last large block kept for the next list that grows; lists of records and blocks freed with their type looked at once; options without fields made in generated code; the subject a `when` shows given a copy (§6.21). | T20 | The same results on every engine (characters of every kind, texts appended to themselves and their views, numbers at their edges, lists made again, failures holding records), on aarch64 and x86_64; Miri on the spare block and the texts; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `text` 4.1x → 1.7x Rust, `records` 8.0x → 5.9x, `choices` 2.7x → 2.3x, `names` 1.6x → 1.4x, `tables` 1.1x → 0.9x; `--no-cache` selfhost check 28.4 → 27.8 ms (measured) |
| T22 | Flows in place in loops, blocks made and freed for less | A flow of up to 48 instructions, or one that makes records kept in place with `with`, put in place as the only call of a loop; integer constants not held in registers; `add`'s check in two branches; blocks carved from the arena's chunk in native code; records written once, without zeroing; lists of choices freed by option (§6.23). | T21 | The same results on every engine (flows put in place at the depth limit, failing, with extra fields; records made in blocks let go; blocks past a chunk; choices let go), on aarch64 and x86_64; Miri on the drops; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `records` 5.9x → 3.7x Rust, `choices` 2.4x → 1.8x, `scan` 1.1x → 0.8x, `descend` 4.6x → 4.3x, `collatz` 1.8x → 1.7x; `vm`: `records` 54x → 40x, `scan` 4.4x → 3.7x (measured) |
| T23 | The typed virtual machine faster | `div` and `rem` as operations, by constants without checks; the step of a loop over integers one operation; comparisons without a branch; `with`, `add`, fields of options, narrowings and tables in the loop; switches on options by a table and on texts by a hash; tests of `missing` fused with their branch; copies read in place further on; short blocks in place of jumps to them; calls and returns with less to look up (§6.22). | T6 | The same results on every engine (a flow of the new operations on generated values and at their edges, `div` and `rem` at theirs); Miri on the typed VM; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `vm`: `loops` 16.7x → 4.6x Rust, `collatz` 38.5x → 22.2x, `choices` 18.0x → 9.7x, `records` 82.7x → 55.5x, `lists` 6.8x → 4.2x; `--no-cache` selfhost check on `vm` 99.6 → 85.3 ms (measured) |
| T24 | Cheaper calls | A small flow that runs itself put in place in itself once, its calls and `deep` made `more` levels below the flow's own on every engine (which also fixes `deep` in flows put in place in flows put in place); frames of up to 4 KB slots of the function's frame on the machine's stack (§6.24). | T22, T23 | The same results on every engine (flows running themselves at the depth limit and one past it, through either run, holding values, failing), on aarch64 and x86_64; Miri on the typed VM; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `fib` 2.6x → 1.6x Rust, `descend` 4.3x → 4.2x; `vm`: `fib` 19.0x → 14.7x (measured) |
| T25 | Choices in place, a run that starts sooner | Choices with fields whose options hold only integers, numbers and yes/no kept in place (the option word, the `extra` word, the fields; the same pointers for every option) on every engine, in the cache's images and their check; a project's typed program kept in its cache, its machine code read ahead, the native stack not zeroed (§6.25). | T22, T24 | The same results on every engine (choices in place in lists, records, optional fields, lists of lists and tables, changed with `with`, compared, as inputs, results and answers), on aarch64 and x86_64; Miri on `typed::` and the typed VM; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `choices` 1.8x → 1.4x Rust, `startup` 2.1x → 1.6x; `records` 3.5x → 3.6x, `descend` 4.1x → 4.0x (measured) |
| T26 | Lists made with their room, loops that step for less | Room made before a loop for the items its body adds to a list at its own level (`Reserve`, at most 16 MiB) on every engine; a loop's counter stepped without an overflow check (`Step`); a copy of a record's `extra` word counted in native code without a call; lists of records and of texts freed four items at a time (§6.26). | T22, T25 | The same results on every engine (lists made again each round, ranges at the integers' ends, lists held twice, filled twice or sometimes, loops that stop early, a list walked and added to), on aarch64 and x86_64; Miri on `typed::` and the typed VM; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `records` 3.7x → 2.9x Rust; `descend` 4.3x → 4.5x (within the noise); `collatz` and `lists` 7% and 10% slower from where their unchanged loops fall (measured) |
| T27 | Loops whose heads start a line of the cache | The head of each flow's hottest loop (read from its aarch64 branches: natural loops, the one in the most loops, then the smallest) put on a multiple of 64 bytes by padding put before the flow's code, its entry moved (`Machine::entry`, the cache's entries, packs and the table of `prom build`'s executables) (§6.27). | T24, T26 | The same results on every engine; the same code bytes after the padding; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums; x86_64 unchanged | `native`: `collatz` 245 → 228 ms (back to before T26), the other programs the same; `lists`' 10% since T26 found to be a spill of its last loop's total, not placement, and left (measured) |
| T28 | Cold paths with constants of their own | Each integer constant a cold block of a flow at `speed` stores, passes or jumps with made again in that block from a word of the context that is always 0 (`Ctx::zero`), after the removal of constant block parameters, so that Cranelift does not merge it with a hot loop's constant held in a register across the flow (§6.28). | T27 | The same results on every engine; a unit test of the pass (cold constants made there, hot ones and those computed with left); `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums; x86_64 under Rosetta; every flow at `speed` of the bench programs and the selfhost front end scanned | `native`: `lists` 60.7 → 54.4 ms (1.03x Rust), `records` 38.2 → 32.9 (2.7x → 2.35x); `collatz` kept; `tables` 1.5-2% slower (its second loop's total spilled by the allocator's new choice) (measured) |
| T29 | The frame's addresses and constants made where they are used | For flows at `speed`, Cranelift's optimizations run first, then each address in the frame's slot used other than as a load's or a store's address made again right before its use from the slot, and each integer constant made again in the block that uses it after the last call before the use; the function lowered at `none`; §6.28's pass and `Ctx::zero` removed (§6.29). | T28 | The same results on every engine; a unit test of the pass (addresses and constants made in their blocks after the last call, loads and stores folding the slot); `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums; x86_64 under Rosetta; every flow at `speed` of the bench programs and the selfhost front end scanned | `native`: `tables` 247.1 → 242.8 ms (back to before T28); `lists`, `records`, `collatz` kept; the stack read and written 13% less in the selfhost front end's code (measured) |
| T30 | The typed virtual machine faster again | Each operation's operands read where it uses them; copies of 16-64 bytes and zeroing without loops or calls; `Dup`/`Drop` of one pointer at any offset; records made with `with` or written out made in the list they are added to; `rem` by a power of two and its branch, `*` and `+` of constants, a `repeat while`'s tick and its branch back, a field of a record copied out of a block, a switch on a constant, each one operation; a second lane of each flow's code without `Deep`; small helpers of texts inlined for the playground's WebAssembly (§6.30). | T23 | The same results on every engine (the fused operations on generated values and at their edges, past the round limit, at the depth limit); Miri on the typed VM and `typed::`; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `vm`: `collatz` 22.5x → 14.6x Rust, `descend` 27.3x → 21.7x, `records` 38.5x → 32.1x, `loops` 4.6x → 3.8x, `fib` 14.8x → 12.9x, `choices` 8.8x → 8.0x; the playground's WebAssembly 9-42% faster on every bench program (measured) |
| T31 | Calls on `native`, measured, not changed | `descend` profiled and its calls taken apart: a call's own work is about 1 ns of 14; 40% fewer calls gave 2%, every check of a call 2.7%; the time is the work on values (`errors` as an integer 6%, `parsed` kept in place 12%). Two prototypes (entries and exits without a chain of stack-pointer moves; float conversions made where used) gave 1-2% and were not kept; the next lever is records holding texts kept in place and cheaper short texts (§6.31). | T29 | The prototypes passed the suite, `--selfhost=compare`, the fixtures on every engine and `scripts/bench.py` checksums before they were withdrawn | None shipped: `descend` stays 3.9x Rust on `native` (measured) |
| T32 | Records holding texts kept in place | Records of up to 80 bytes of fields kept in place (64 before), so `descend`'s `parsed` (a yes/no, a record of a word and a list, a record of a text and two words) lives in the caller's frame; in native code a word of narrow values put together in a register and stored once (no load waiting for a byte's store), and a record given back by a block's last instruction made in `out`; on the typed VM a field of a field read in one copy, `Dup`/`Drop` of up to three blocks, texts or `extra` words one operation each, `DropExtra`. Short texts left as they are (already kept in the value, compared inline; their cost is 24 bytes in memory), choices holding texts not kept in place (§6.32). | T31 | The same results on every engine (a recursive descent of 73-byte records, records of exactly 80 bytes and one more, in lists, tables, optional fields, changed, compared, as inputs and results, held by a failing flow); Miri on `typed::` and the typed VM, Stacked and Tree Borrows; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `descend` 3.8x → 3.3x Rust (-13%); `vm`: `descend` -9%; `vm` `text` 2-3% and `fib` 1% slower from the binary's layout (the VM's code and operations unchanged for them) (measured) |
| T33 | Ranges, loops and failing paths in native code | `records` on `native` profiled: bound by instruction fetch (about 8 instructions a cycle), three registers spilled a body because held values lived across the failure call on cold paths, two branches a range test, two taken branches a loop round. Built: what a failing check unwinds written to the frame before the failure is told (cold blocks shared per unwind); `x < 0 or x > 10000` tested with one unsigned comparison; loop heads branching out so the body is laid out next; `add`'s slow path and the `extra` word's code cold. Dropped: merging equal block parameters, a list's length kept in a variable, a fused overflow flag (§6.33). | T32 | `tests/fixtures/offline/ranges.prom` alike on every engine (every range form, overflow and missing items failing in loops that hold lists, records and texts, `extra` words, shared lists); `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `records` 2.4x → 2.2x Rust (-11%; -12% in cycles), `collatz` -8%, `choices` -5%, `descend` -4%, the rest the same; `vm` `collatz` 2-3% slower from the binary's layout (its code unchanged) (measured) |
| T34 | Results kept where the caller wants them, and records read where they are | `descend` on `native` profiled: about 10 million cycles of 124 start prom, 22 million are `make_cursor`'s page faults (texts of 24 bytes), the parse runs about 175 instructions a call at 7 a cycle. Built: the register a flow gives back most kept in `out` (no copy at `finish with`); records of 32 bytes or more given by address, and read in the caller's register when only read; a text comparison compiled with its branch; runs of `add`s to one list with their room made once (`K::Room`). Dropped: integer comparisons made exactly when they can be (merged or branching), inlining flows that run flows, a bigger stack reserve. Next: records without an `extra` word (§6.34). | T33 | `tests/fixtures/offline/descent.prom` alike on every engine (a recursive descent failing every way and past the depth limit, results changed in loops and held by a failing flow, a record both input and `out`, records of four words by address, texts compared, runs of `add`s shared, grown and failing); Miri on the typed VM, Stacked and Tree Borrows; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `descend` 3.3x → 2.9x Rust (-10%; -13% in cycles, -14% in instructions), `records` -2%, `text` -1.5%, the rest the same (measured) |
| T35 | Closed records | Record types the whole program never gives a field they do not declare (no `FromDyn`, dynamic result or widening reaches them) get no `extra` word on `vm` and `native`, in kept programs and selfhost images; a value from outside with such a field runs on the dynamic engine. Closed: all of `descend`'s and `scan`'s records, `records`' `body`, 90 of 96 of `selfhost/`'s. Built besides: a record result of four words or more kept in `out`, not held in words. Fixed: a closed record holding an open one in place. Dropped: values held in words up to 56 bytes, records by address from 24 (§6.35). | T34 | `tests/fixtures/offline/closed.prom` alike on every engine; closed types given more fields from outside (`tests/engines.rs`); Miri on the typed VM, Stacked and Tree Borrows; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `records` 2.1x → 1.8x Rust (-17%), `scan` -22%, `descend` -1 to -2% (-3% in cycles), `text` +1.3% (layout, same cycles); `vm`: `descend` -6%, `scan` -6% (measured) |
| T36 | Large lists kept in place, and a faster start from the cache | Page faults counted (`/usr/bin/time -l`): `descend` 7,483 against Rust's 2,483, of which 2,048 came from the allocator moving large blocks' pages (`realloc`), each faulting again. Built: on macOS, blocks of 2 MB or more in mappings of their own with room after them, grown in place, by more room, or moved by their pages, one freed mapping kept; a project's trees in one `asts` cache entry; a native pack bound to the checksum of the kept TIR it is the code of (no fingerprints made); the kept program read while the project is checked; no teardown at the end of `prom run`; `hash128` in one pass. Dropped: room of at least 64 MB, a keep limit of 256 MB, `MADV_WILLNEED`, reading files on threads (§6.36). | T35 | `tests/fixtures/offline/large.prom` alike on every engine (lists grown past every size, held twice, let go and made again, failing mid-growth); `tests/cache.rs` (the `asts` entry, a pack bound once); Miri on the typed VM, Stacked and Tree Borrows; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `native`: `descend` 2.9x → 2.8x Rust (-5%; -2.5% in cycles, 27% fewer page faults), `startup` -7% (-6% in cycles), `lists` -3%; `vm`: `startup` -5% in cycles; `prom check selfhost/` -3% (measured) |
| T37 | The typed VM joins more operations | `records` on `vm` profiled: 10 operations a round, dispatch about 46% of the time, the record's copies 15%; `descend`: records made field by field 16-17%, then calls. Built: one test of a range for two branches on one integer (`BrIRangeK`), the loop over a list's items with its item read and place counted (`BrItemAt`), the round of `repeat while` on a yes/no counted in its branch (`BrTick`), an item of a list of texts compared where it is (`BrIndexTextEqK`), short blocks taken in after fall-throughs and branches on constants, copies forwarded past counts and into records' fields, records kept in place made with merged copies and only the words no copy writes zeroed. Dropped: record plans as whole-word moves, a record made in the loop of operations in WebAssembly, cheaper calls (§6.37). | T36 | `tests/fixtures/offline/joined.prom` alike on every engine (ranges at the edges, records moved and made from their own fields, texts compared in their list, failing on purpose); `t37ops` and `t37_tick` against the dynamic VM; Miri on the typed VM, Stacked and Tree Borrows; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `vm`: `records` 34x → 19x Rust (-45%), `descend` 21x → 17x (-19%), `lists` -12%, `choices` -10%, `scan` -6%, `text` -3%, the rest the same; `native` the same; the playground: `records` -39%, `descend` -14% (measured) |
| T38 | The typed VM without waiting on its branches | `collatz`, `fib` and `text` on `vm` profiled: every branch of the loop chose its place by value, so each next operation waited for the test (a round of a loop one chain through the frame); `collatz`'s two ways guessed wrong half the time; `text`'s `line + more` copied `line` each time, its characters cut and switched on by calls. Built: branches as branches; a branch whose two ways each set one integer then go on alike one operation, both worked out, one kept (`Select`); switch places and a call's first place by branches, returns with the caller's operations kept; `a + b` with `a` handed over (`ConcatTake`); one ASCII character read in place (`CharAt`); short texts switched on in the loop. Dropped: callees' frames in the call plans, `Select` going on where the test went (§6.38). | T37 | `tests/fixtures/offline/chosen.prom` alike on every engine (ways at and past the integers' edges, taken and not, failing on purpose; texts appended to, held, not ASCII; characters and switches of every short length; choices; the depth limit); `t38ops` against the dynamic VM; Miri on the typed VM, Stacked and Tree Borrows; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `vm`: `collatz` 14.3x → 7.9x Rust (-45%), `records` -36%, `choices` -34%, `text` -31%, `scan` -31%, `lists` -29%, `fib` -25%, `descend` -11%, `names` -9%, `loops` -7%; `native` the same; the playground: `records` -37%, `collatz` -33%, `text` -32%, `choices` -24%, `fib` -19% (measured) |
| T39 | Cheaper calls on the typed VM | `fib`, `descend` and the selfhost check on `vm` profiled: a `Call` ran about 110 instructions and a `Ret` about 40 (`fib`: 264 a frame); the callee found through the program's flows, two `OnceLock`s read, the caller's place pushed on a `Vec` and read back through its length and address. Built: a call of the flow itself keeps its operations (`CallOwn`); the caller's place written just before the callee's frame and read by `Ret` from its own frame (no `Vec`); `Ret` copies its value first; a plan holds its callee's address and the operations their bytes to zero. Dropped: the place in variables of the loop or at a fixed place, the depth worked out once a call, `Call` and `CallOwn` as one operation, inputs written straight into the callee's frame (§6.39). | T38 | `tests/fixtures/offline/linked.prom` alike on every engine (flows running themselves and each other with records, texts, lists and yes/no given and given back, a record of ten integers, failures at the bottom holding values, runs from loops and `together`, at the depth limit and past it); `t39`, `t39_deep` against the dynamic VM and under Miri, Stacked and Tree Borrows; `--selfhost=compare` cold, warm and without the cache; `scripts/bench.py` checksums | `vm`: `fib` 10.2x → 8.5x Rust (-17%), two flows running each other -11%, `descend` -2%, `records` -2%, the selfhost check -1%; `native` the same; the playground: `fib` -24%, two flows running each other -15%, `descend` -2%, `records` +3% (measured) |
| T40 | The lexer's tokens given back for less | The `lexer` phase on `native` profiled: 64% of it made the tokens `Value`s (each record's fields in a `Vec`, sorted, then moved; `malloc` 13%), and the program's crossings kept every run's tokens (26 MB a run); the lexer itself 36% (`read_line`, `name_at`), with `+` of an empty list, `last` and the length of a view through the kernel each line. Built: records without extra fields made a `Value` field by field in name order; crossings nothing else holds let go at the start of a run; record blocks kept up to 2 MiB a thread and left to the next thread; `first`, `last`, `+` with an empty list and the length of a view in native code. Dropped: blocks kept by count, the stash joined by walking, runs on the caller's thread, Cranelift levels, `name_at`'s loop by hand (§6.40). | T39 | `tests/fixtures/offline/crossing.prom` alike on every engine (records given back with optional and extra fields, lists joined with either side empty and added to after, `first`/`last` of integers, texts and records and of an empty list failing while values are held, lengths of views); `--selfhost=compare` cold, warm and without the cache; Miri on `tvm::tests::miri` (new: `miri_crossings_let_go`) and the typed tests of values and blocks, Stacked and Tree Borrows; `scripts/bench.py` checksums | `native` lexer phase 14.2 → 6.9 ms (6.0x → 3.0x Rust, -51%), checker -3%, the selfhost command -3%; `vm` lexer -21%; the programs within noise (measured) |
| T41 | The parser's tree given back for less | The `parser` phase on `native` profiled: 46% of `read_of` made its result `Value`s, mostly the tree's choices with fields, each put in a `Vec`, sorted and copied (as records were before T40), then the typed tree walked again to be freed; the parser itself 23%, spread over its flows. Built: a choice with fields without extra fields made a `Value` field by field, its answer where its name goes; what a run gives back taken apart as it is made a `Value` (blocks held once read, texts moved, each freed at once); fields of integers, yes/no and texts known from the field; fields written into the record's room and counted once. Dropped: no lookup in the crossings deep in the result, `Value` records from the typed arena, the thread's record blocks found once a result (§6.41). | T40 | `tests/fixtures/offline/taken.prom` alike on every engine (a tree of choices with fields 300 levels deep held once, held twice and two records deep, `kind` before, between and after the fields, optional fields, texts of every size, choices in place, an answer, extra fields); `--selfhost=compare` cold, warm and without the cache; Miri on `tvm::tests::miri` (new: `miri_given_back_taken`) and the typed tests of values and blocks, Stacked and Tree Borrows; `scripts/bench.py` checksums | `native` parser phase 12.7 → 8.0 ms (3.8x → 2.4x Rust, -37%), lexer -1%; `vm` parser -19%; the checker, the selfhost command and the programs within noise (measured) |
| T42 | The trees given to the checker made typed for less | The `checker` phase on `native` profiled: 42% of the run made the files' trees typed from the `Value`s the session kept (each field looked up by name in a hash map and marked in a `Vec`, each answer compared with every option's name; the tokens were found among the crossings), the checker's flows 51%, letting the trees go 8%. Built: a record's fields walked beside its type's in the order of their names, with no lookup and no list of the fields seen; integers, yes/no and texts written from the field. Dropped: in-place records not a level deeper for the crossings (checker 7.1 ms, but reads +5%), records not looked for among the crossings, options found by the words of a short answer (2%, but other work 5% slower with the binary's layout) (§6.42). | T41 | `miri_given_adopted` (a tree of choices with fields given at three depths, fields before and after `kind`, optional fields, a long option name, an undeclared field); `--selfhost=compare` cold, warm and without the cache; Miri on `tvm::tests::miri` and the typed tests of values and blocks, Stacked and Tree Borrows; `scripts/bench.py` checksums | `native` checker phase 13.4 → 9.9 ms (3.0x → 2.2x Rust, -26%); `vm` checker -17%; the lexer, the parser, the selfhost command and the programs within noise (measured) |
| T43 | `descend` faster on `native` | `descend` on `native` profiled: about 4.4 ms the start, 11 `make_cursor` (5.5-6 of it page faults, 5,428 reclaims against Rust's 2,483), 17 the parse, 1.3-2 letting the cursor go; in the parse each count of the always-empty `errors` list took three branches, and positions were compared as numbers. Built: on macOS, a large block's new pages faulted in ahead on a thread of their own (`madvise(MADV_WILLNEED)`), large lists grown by a quarter (or to what they need); two integers compared as numbers in a branch compared as integers first; counts of lists and choices testing for zero (immortal) first. Dropped: doubling with all of it faulted in (memory), half of it faulted in, `mlock`, superpages (not on arm64 macOS), the length kept in a register through a run of `add`s, letting the cursor go on another thread, every block testing for zero first (`names` +1.2%) (§6.43). | T42 | `tests/fixtures/offline/branches.prom` alike on every engine (comparisons at and past 2^53 and at the ends of the integers, the empty list given around, options without fields, large lists grown by runs of `add`s); `a_large_list_grows_by_a_quarter`; `--selfhost=compare` cold, warm and without the cache; Miri on `tvm::tests::miri` and the typed tests of blocks, Stacked and Tree Borrows; `scripts/bench.py` checksums | `native`: `descend` 2.8x → 2.2x Rust (best of four `bench.py` rounds; -13% median, -5% instructions), `scan` -20%, `choices` -12%, `lists` -4%, `text` +2% (the kernel's layout, §6.43); `vm`: `scan` -9%, `choices` -5%, `descend` -4%; largest memory of programs with large lists up to +18% (measured) |
| T44 | Pages faulted in ahead, bounded | §6.43 kept up to a quarter of a large list's room faulted in and never written (`scan`'s largest memory 190 → 224 MB, `choices` 160 → 181, `lists` 45 → 51). Built: on macOS, a large list grows by at most 512 KB at a time (a quarter of its room, or what it needs when more), and a block that grows has 512 KB past its new end faulted in ahead, the mapping's head saying how far was asked for. Dropped: a window with growth by a quarter (the same memory), small steps without a window (`scan` loses a third of the gain), steps and windows of 1-4 MB (the same time, more memory) (§6.44). | T43 | `a_large_list_grows_by_a_step`; `--selfhost=compare` cold, warm and without the cache; the offline fixtures alike on all five engines; Miri on `tvm::tests::miri` and the typed tests of blocks, Stacked and Tree Borrows; `scripts/bench.py` checksums | largest memory against before §6.43 at most +2.9% (`lists`), `scan` +0.5%, `choices` +0.6%, `descend` +2.1%; `native` `descend` 26.6 → 26.3 ms and `scan` 30.1 → 29.3 (all of §6.43's gain kept); `vm` `descend` and `scan` 94-95% of it (measured) |
| T45 | Loops whose lists have room, and flows that check their depth once | `records` on `native` profiled: of 69.8 M cycles, the start 10.9 M (Rust 5.4 M), the loop the rest at about 8 instructions a cycle, 46 instructions a round against Rust's 22, of which the depth compared for `step` put in place and the `add`'s tests that the list is held once and has room; all three left out 57.4 M cycles. Built: a loop that makes room in its lists, steps its counter by one and only adds to them runs a copy whose `add`s check nothing when a test before it finds each list held once with room for every round (the length in a variable, the ways out through cold blocks, the values it never writes given to it anew, the loop it copies cold, the copy aligned); a flow with flows put in place checks its depth once at its start and runs on the typed engine where one of them would be too deep. Dropped: the deep path through the kernel (`fib` +18%), the copy's ways out on its own edges, values defined again at each block, the head's branch turned, the code after the loop cold, the cold loop aligned (§6.45). | T44 | `tests/fixtures/offline/reserved.prom` and `in_place.prom` alike on every engine (no rounds, two lists, a list held twice, a counter at the end of the integers, `add`s on some rounds, a failure partway; two flows in place at, below and past the limit); `--selfhost=compare` cold, warm and without the cache; Miri on `tvm::tests::miri`, Stacked and Tree Borrows (no unsafe Rust changed); `scripts/bench.py` checksums | `native` `records` 23.5 → 18.9 ms (`bench.py`, median of four rounds; 1.8x → 1.4x Rust; 69.8 → 56.0 M cycles, 495 → 385 M instructions); every other program and `vm` within noise; largest memory the same (measured) |
| T49 | The selfhost program's code kept whole by the first command, and its flows read before the project | The start of `prom check --selfhost` profiled: a process 3.7 ms, Rust's work 0.2, the prom check's 5.8 (the run 0.4), the rest reading (0.7 ms on threads, 1.7 on one) and verifying (1.1, 4.4 on one; the count balance 52%) the 327 kept flows, the trees 2.2, the code 1.7; and on a small project the code never kept whole, each command compiling again. Built: the first command waits, after its report, for the code to be compiled and kept whole; the kept flows read and verified before the project is there, what needs it checked when the program is made; a pack bound to the program put in place before the run; less copying (layouts, block states); an instruction table found by a search dropped (`tables`, `names` 9-12% slower). Not reached: 3 ms over Rust (5.3 left; verification stays, §6.10) (§6.49). | T48 | `tvm::keep_tests` (read ahead: the program made, another key or project, bad entries, unsound TIR); `tests/cache.rs` (the first command keeps the code whole); `--selfhost=compare` on every example and `selfhost/`, cached, `--no-cache` and with an empty user cache, `native` and `vm`; Miri on `tvm::tests::miri` | `examples/shop` warm 9.59 → 9.14 ms; from an empty cache, the commands after the first 13 → 10 ms (median), the first +100 ms once; `vm` and `scripts/bench.py` within noise |
| T50 | The selfhost programs compiled when prom is built, and linked into it | `build.rs` builds `src/` for the building machine (`prom-stage0`) and with it makes the selfhost programs' typed program (verified once there) and, for `native`, their machine code for the target, compiled by Cranelift with the target's baseline features; both are linked into `prom` (the code by `global_asm!` and `.incbin`, needing no relocation), with the trees of the declarations. At run time nothing is read from the user's cache, verified or compiled for them; a flow's TIR is read when first needed; the project with every tree only for the dynamic engines. Nothing linked (and a warning) for a target that is not 64-bit little-endian, code not linked without `native`, under Miri, or with debug assertions set otherwise than the build script's; `PROM_SELFHOST_LINKED=0` makes them at run time as before. Not reached: `native` within 0.5 ms of Rust (3.5 ms left: the layouts, the declarations' trees, TIR read for kernel calls) (§6.50). | T49 | `tvm::keep_tests` (a linked program is the program made, flow for flow, and runs the same; the selfhost program linked is the one made); `tvm::tests::miri_flows_run_typed` on a linked program (Miri); `tests/cache.rs` (nothing written to the user's cache; the cache's paths with `PROM_SELFHOST_LINKED=0`); `scripts/native-smoke.sh`; `--selfhost=compare` (`check`, `test --offline`) on every example and `selfhost/`, linked and not, `native` and `vm`, empty, filled and no user cache; x86-64 macOS under Rosetta | `examples/shop` warm 11.4 → 7.6 ms (Rust 4.1); empty user cache 139 → 7.0 ms; `vm` 12.2 → 10.8 ms; binary +2.0 MB, clean release build +12 s |
| T51 | The selfhost programs started with less work and fewer waits | The start of `prom check --selfhost` timed step by step on every thread: `main` 1.96 ms against the Rust front end's 0.31, its path the program read (the layouts made 0.60 ms), the declarations decoded (0.65), each wait for another thread 0.1-0.17, and a run of 0.65 of which 0.45 decoding the TIR of 30 flows for the instructions their machine code runs through the kernel. Built: `Kernel`, `TableSet` and `EmptyTable` run by kernel functions given their registers, without the TIR (3 flows' TIR read on `examples/shop`, not 30); the layouts linked as made; the type table read when first needed, the record types and their layouts' fingerprints with the program; reading started first, the checker's thread loading the selfhost programs and running them (`prom-prepare` gone on `native`), values handed over rather than joined; the main thread decoding half the declarations, reading the cache's entries and listing the folder meanwhile; no descriptions in the declarations, the sources not copied; a few small cache files on the asking thread; the registers apart; nothing let go on a thread at exit. Dropped: spinning waits (the same time, +1 ms processor time), a thread for half the declarations. Not reached: within 0.5 ms of Rust (`examples/shop` 0.9-1.1 ms over, `examples/` 1.7-2.4: decoding the program and declarations, the run itself, thread starts and wake-ups) (§6.51). | T50 | `tvm::keep_tests` (the linked program's layouts, record types, fingerprints and type table those made); `tvm::tests` (`kernels_apart` on `vm`, `native` and `vm-dyn`); `handoff` tests; Miri on `tvm::tests::miri`, Stacked and Tree Borrows; `--selfhost=compare` (`check`, `test --offline`) on `selfhost/`, `examples/` and each example, `native` and `vm`, linked and not, empty, filled and no cache (264 runs); `scripts/native-smoke.sh` | `examples/shop` warm 4.79 → 4.03 ms best, 5.61 → 4.64 median (Rust 3.13 / 3.51); empty caches 5.77 → 4.93; `examples/` 6.52 → 6.08; `vm` not slower (8.75 → 7.61); `scripts/bench.py` within 2.2%, `selfhost/` −3.9%; binary +110 KB, build processor time +2% |
| T52 | The selfhost programs' start nearer the Rust front end's | The start of `prom check --selfhost` timed step by step again, with each thread's processor time, page faults and resident memory: on `examples/shop` `main` took 1.10 ms against the Rust front end's 0.27, the run 0.26 of it (0.11 decoding the TIR of 3 flows), the program read 0.41 ms of processor time (half of it pages first touched), the machine code's tables 0.34, the declarations of all 8 files 0.50, each hand-over between threads 0.05-0.18; the process touched 4.4 MB more, and its end took 0.2 ms longer. Built: what machine code needs of each flow's TIR linked apart from it (inputs, texts, lists, unwinds, `switch` tables, the frame's zeroes, the instructions it runs through the kernel, which the code generator names), so no TIR is decoded in a check; the declarations of the checker and the parser decoded at start, the others when first read (`project::Ast`); the cache's entries loaded on the checker's thread as the main thread reads them; one walk of the folder; the flows' entries apart from their TIR, a flow 296 bytes not 1,152, callees and passes in one block, a record's field index made when needed, the linked code's long texts made without the process's table. Dropped: spinning waits again, half the declarations on the main thread. Not reached: within 0.5 ms (`examples/shop` 0.65-0.80 ms over, `examples/` 1.0-1.4): decoding the program, the machine code's tables and two files' declarations, hand-overs between threads on a busy machine, pages touched, the run (§6.52). | T51 | `tvm::keep_tests` (what is kept apart is the TIR's, the program linked with its kernel instructions, runs the same on `vm` and `native`); `project::tests` (the files listed with the modules); `selfhost::tests` (the linked declarations have no syntax errors); Miri on `tvm::tests::miri`, Stacked and Tree Borrows; `--selfhost=compare` (`check`, `test --offline`) on `selfhost/`, `examples/` and each example, `native` and `vm`, linked and not, empty, filled and no cache (264 runs); `scripts/native-smoke.sh` | `examples/shop` warm 5.15 → 5.04 ms best, 5.88 → 5.68 median (Rust 4.34 / 4.94); `examples/` 7.05 → 6.62 best, 8.14 → 7.12 median; `main` to its end on `examples/shop` 1.02 → 0.79 ms; `vm` not slower; `selfhost/` −10.8%; `scripts/bench.py` within noise; binary +139 KB |
| T53 | The selfhost programs' start, nearer again | The start of `prom check --selfhost` timed again on every thread with its processor time and the page faults: on `examples/shop` `main` took 0.82 ms against the Rust front end's 0.29, the declarations, the program and the machine code's tables each about 200-270 µs of processor time on its own thread (the threads waiting on the allocator's lock and on the process's table of names), the run 200 µs, a third of it reading registers and what is kept apart; on `examples/` 12 cache entries read one after the other before the run. Built: no declarations decoded (the flows and records linked by name, a run started from the flow's place); the constants' texts of the binary not copied, made in one block, the pools in one; the layouts' names those of the binary; each flow's registers used where they are in the binary (the image at a multiple of 8); the typed entries of a project's files in one entry too, loaded on two threads. Dropped: reading each file's entry as the file is read. Not reached: within 0.5 ms (`examples/shop` 0.59 ms over warm, `examples/` 0.87-0.95): the program and the machine code's tables still decoded, a hand-over before the run, the process's end (2.9 MB more touched), the run on many files (§6.53). | T52 | `selfhost::tests` (the names linked are the declarations'); `tvm::keep_tests` (registers read in place or copied, the same, refused when wrong); `value::text::tests` (texts of the binary); `cache::tests` and `tests/cache.rs` (the entry of a whole project); Miri on `tvm::tests::miri` and `value::text::tests`, Stacked and Tree Borrows; `--selfhost=compare` (`check`, `test --offline`) on `selfhost/`, `examples/` and each example, `native` and `vm`, linked and not, empty, filled and no cache (264 runs, the same output as main); `scripts/native-smoke.sh` | `examples/shop` warm 4.90 → 4.86 ms best, 5.61 → 5.51 median (Rust 4.25 / 4.86); `examples/` 6.18 → 6.06 best, 6.93 → 6.80 median; `main` to its end on `examples/shop` 0.82 → 0.70 ms, on `examples/` 2.07 → 1.96; 0.5 MB less touched; `scripts/bench.py` within 2%, `selfhost/` −1.3%; binary +165 KB |
| T54 | The prom checker's run, and the project's entry read while the project is | `prom check --selfhost` profiled again: the gap is inside `main` (the end of the process 0.05 ms more, not 0.4 to 0.5); on `examples/` the run started 0.35 to 0.5 ms after the project was read (the project's entry read, then its 12 parts loaded), and the run took 0.63 to 0.69 ms (the Rust checker 0.26), spread over tables, texts, letting go of blocks and `malloc`; the prom checker worked out how a choice is shown for every `when` value and where a test's name and `pretend`s are for every test, though only problems print them; on `examples/shop` the start is late (the checker's thread starts 0.12 to 0.52 ms after it is asked for). Built: the project's entry found by the target checked, read and loaded by the checker's thread while the project is read, kept only for the texts it was written for; the checker works out what only problems need only for a problem; `decomposed` of ASCII text without `Value`s; flows found by place with a cheap hash. Dropped: all linked flows at Cranelift's `speed` (no faster), machine code touched ahead (no faster), the main thread preparing for a late checker thread (no change). Not reached: within 0.5 ms (`examples/` 0.47 to 0.69 over at best, 0.52 to 0.91 median; `examples/shop` as main, 0.42 to 0.61 / 0.58 to 0.88), the run as fast as the Rust checker's, less memory (§6.54). | T53 | `cache::tests` (the entry of a project by its target, for its texts only); `tests/cache.rs` (the entry read ahead used only for its texts, written again after an edit, one for each target; bad entries are misses); Miri on `tvm::tests::miri`, Stacked and Tree Borrows; `--selfhost=compare` (`check`, `test --offline`) on `selfhost/`, `examples/` and each example, `native` and `vm`, linked and not, empty, filled and no cache (288 runs, the same output as main); `scripts/native-smoke.sh` | `examples/` warm 6.11 → 5.75 ms best, 6.78 → 6.43 median (Rust 5.14 / 5.68, load 14), over Rust +0.97 / +1.09 → +0.56 / +0.69; `examples/shop` unchanged within noise; the run of `examples/` in one process 0.73 → 0.68 ms; `scripts/bench.py` within 1.5% but `choices` on `vm` +3% (code placement), `selfhost/` −3.0% on `native`; binary +20 KB |
| T55 | The front end written in prom made the default | `prom check`, `run`, `test`, `replay`, `serve`, `build` and `lsp` read and check with the lexer, parser and checker written in prom; `--rust-frontend` and `PROM_FRONTEND=rust` select the Rust ones, kept for one release; `--selfhost` still taken, `--selfhost=compare` as before; the client's `"selfhost": false` for `lsp`. The selfhost programs run on their linked machine code whatever engine runs the program (`PROM_ENGINE` is the user program's). Not switched: binaries without that code (no `native`; the prom front end would run on the typed VM, 4 ms slower), the playground (no thread with a large stack, no selfhost program linked), executables made by `prom build` (load their files with the Rust parser, unchecked), `prom tokens`, `ast` and `fmt` (the Rust formats, the oracle); the types for lowering still come from the Rust checker. Built: the prom parser's trees kept as Rust trees in one entry of the project (`prom-asts`), so a warm run checks as `prom check` does and decodes the trees meanwhile; the project's typed program read while it is checked; `PROM_NATIVE_STATS` leaves out the front end on commands that run flows. Not reached: within 0.5 ms everywhere (warm +0.12 to +0.57 at best), with an empty project cache (+0.4 to +1.7 ms) (§6.55). | T54 | `tests/cli.rs` (every case the same bytes and exit code with the default, `--selfhost`, `--rust-frontend`, `PROM_FRONTEND=rust` and `--selfhost=compare`; which front end ran, by flag, variable and engine); `tests/lsp.rs`, `tests/serve.rs` (the same with each); `tests/cache.rs` (the parse cache with `--rust-frontend`, both front ends filling one cache, the trees kept for runs: used, damaged, after an edit); `lsp::tests` (half-typed files: the prom parser's trees are the Rust parser's); `tests/engines.rs` (`PROM_NATIVE_STATS` without the front end); the compare matrix: `check` and `test --offline` on `selfhost/`, `examples/` and each example, `native` and `vm` (linked and not), `vm-dyn`, `native-dyn` and `tree`, empty, filled and no cache, each the same as main's and as `--rust-frontend` (1,848 runs); `scripts/native-smoke.sh` | warm over main, `native` and `vm` alike: `check examples/shop` +0.46 / +0.49 ms and +0.57 / +0.48, `check examples/` +0.37 / +0.47 and +0.46 / +0.47, `run` (fib 10) +0.12 / +0.34 and +0.15 / +0.23 (was +1.3 before the run's start was changed), `test` +0.36 / +0.52 and +0.39 / +0.48 (`vm` was +4.4 before the front end ran on its own code); `--rust-frontend` as main; `scripts/bench.py` `startup` 5.0 → 5.3 ms on `native` and on `vm`, programs −2.6% to +2.9%; editor 5.9 ms per keystroke on 2,000 lines (Rust 1.9); binary +22 KB |
| T56 | The types lowering takes, from the checker written in prom | What lowering took from the Rust checker written down (§6.56: the table of types, id for id; each expression's type, contextual and structural types; each `ask`'s answer; each flow's inputs, result and W0280; the fields and options of the types met). `selfhost/checker.prom`, asked with `project.typing`, writes down the type of every value it types in the Rust checker's order (`values.noted`) and gives the log, the types it names and the symbol table's fields (`checked.typing`); `src/prom_types.rs` reads it into `Types` with the Rust checker's calls in its order, then `finish_flow`. The front end written in prom lowers with them and never runs the Rust checker: the check gives them only when the command may lower (`run`, `serve`, `replay`, `build`; `test` with a test; not `--estimate`; not when the typed program is in the cache), read when a flow is first lowered; else the prom checker is run again for them. `--selfhost=compare` on `run`/`test`/`replay`/`serve`/`build` compares the types, the tables, the IR and the TIR (by name and by id). `--rust-frontend` unchanged. | T55 | `tests/cli.rs` (`PROM_NO_RUST_CHECKER` on every engine, empty, filled, damaged and no cache, the same bytes as `--rust-frontend`; the compare's types and code the same); `--selfhost=compare` over the 70 projects and programs of the repository without errors, every type, table, IR and TIR the same; the compare matrix (1,122 runs); the suite through `scripts/temp-check.sh` | where types are needed, faster: `selfhost/` as a project on `vm-dyn` 30.41 / 30.84 → 27.92 / 28.42 ms, with an empty cache 1.6 to 4.3 ms less at best on every engine; elsewhere the same within the noise (measured) |
| T57 | The selfhost programs compiled by themselves, from a seed | `build.rs` no longer runs the Rust lexer, parser or checker: the seed (`stage0/seed/selfhost.seed`, format 1, 1.54 MB: each selfhost file's path, text and prom-parser tree in `ast_codec`, the prom checker's typing in `value_codec`, a checksum; the same bytes on every machine) is decoded into a project with its types, made the selfhost programs `prom-stage0` runs (on the typed VM), and run over the current selfhost sources; what they read (trees and typing) is lowered, verified, compiled and linked as before, and written as the next seed. `PROM_SEED_CHECK=1` runs that seed again and requires the same bytes (fixed point); `scripts/refresh-seed.sh` (`--check` in CI) checks it and refreshes the seed; `PROM_SEED`/`PROM_SEED_OUT` name other files. In `prom-stage0` (`cfg(prom_stage0)`) the Rust lexer, parser and checker panic. A seed older than the sources builds the same prom; one that cannot compile them is refreshed in two steps (§6.57). | T56 | the build itself, with the guard; `selfhost::tests::the_seed_is_a_fixed_point` (stage 2 on the target's linked machine code, every CI target; damaged seeds refused); the guard shown to stop a build script calling the Rust lexer; a stale seed building changed sources, then refreshed; `selfhost.ast`, `selfhost.image` and `selfhost.code` the same bytes as main's (release); the compare matrix (264 runs, the same as main); `scripts/native-smoke.sh` (and on x86-64 macOS under Rosetta); the suite through `scripts/temp-check.sh` | clean and incremental release builds the same within the noise (127.2 / 128.0 s against 124.3 / 137.1); the build script's stage 1 0.7 s in release, 1.0 s in debug; startup unchanged; binary −2.4 KB; seed 1.54 MB in the repository |
| T58 | `prom fmt` and the executables `prom build` makes, off the Rust checker | `prom fmt` takes its types (`part`, `l[i]` on a list) from the prom checker (`selfhost::types_of`), worked out only when a file needs them, the prom parser's reads kept in the project's cache; `prom fmt -` has them too (it had none). `prom build` carries what the prom front end made of the project (`Checked`: the trees, encoded; the calls; the typing log), so an executable neither parses nor checks at start and its `--estimate` follows the prom checker's calls (`prom-program 2`). `--rust-frontend` keeps the Rust checker for both. Not switched, measured or planned: binaries without the selfhost programs' machine code (the prom front end on the typed VM is 4.3 to 52 ms slower), the playground (no 32-bit image, no threads; after PROM-138), `prom tokens` and `prom ast` (the oracle; until PROM-123). `PROM_NO_RUST_CHECKER` stops any use of the Rust checker. | T56 | `tests/cli.rs` (`fmt_takes_the_prom_checkers_types`; `build_with_the_front_end_written_in_prom` with `--estimate` and `PROM_NO_RUST_CHECKER`); `tests/engines.rs` (every built executable with `PROM_NO_RUST_CHECKER`); `prom fmt` against main's on every example, fixture and `selfhost/` (318 runs, the same bytes), `fmt -` on 158 files; the compare matrix (264 runs); `scripts/native-smoke.sh` | executables' start the same or faster (−5.5 ms on `selfhost/` as a project); `fmt` on `examples/` the same, on `selfhost/` +12 ms; executables larger by what they carry (+18 KB to +1.1 MB) |
| T59 | The browser playground on the front end written in prom | For WebAssembly `build.rs` writes the seed of the current selfhost sources (trees and the prom checker's typing, 1.54 MB), which the playground's module carries (`selfhost::SEED`, WebAssembly only); on first use it makes the selfhost programs from it (`Seed::selfhost`) and runs them on the dynamic VM, each flow lowered when first run (the typed VM gives wrong E0207 in WebAssembly, cause not found). `selfhost::load_memory` reads and checks a file and its documents in one run of `checker.check_sources`, without threads, files or caches, and gives the prom parser's trees and the prom checker's types; `selfhost::tokens` (the prom lexer, placed by `ast_read::spanned`) colors the editor and the website. The selfhost programs' runs get 1000 levels (`Runtime::max_depth`, WebAssembly only), as everywhere else, against 250 for a program's flows. The Rust lexer, parser and checker panic in a WebAssembly build (`not_in_the_browser`). | T57, T58 | the playground's tests; `playground/test-depth.sh` (197 nested blocks checked, 198 too deep as for `prom check`; 2,284 before Chrome's stack runs out); before/after in Node on the nine picker examples (the same bytes) and 150 files alone (the same but for 5 orders of diagnostics at one place, now `prom check`'s; diagnostics the same as `prom check --json` on all 150, 145 before); colors the same on 201 texts; the suite through `scripts/temp-check.sh` | module 1.59 → 3.05 MB (gzip 660 → 1,167 KB, brotli 525 → 915 KB); first check 63 to 66 ms in Node, 30 to 60 in Chrome with the module's load; a check 0.7 to 2.7 ms (0.1 to 0.4 before); colors under 1 ms on the examples, 126 to 280 ms on 72 to 92 KB files |
| T60 | Ready to delete the Rust front end | What the Rust lexer and parser printed for every `.prom` file of the repository kept in `tests/fixtures/golden/` (exit code and hashes of stdout and stderr, outputs of 32 KB or less whole); `prom tokens` and `prom ast` print from the lexer and parser written in prom (`lexed_of`; `read_of` read back with `ast_read`, its tokens with `ast_read::tokens`, printed by `ast_dump`), the same bytes, `--rust-frontend` for the Rust ones; the prom parser ends a text continued past a `\` at the end of a line where the lexer does. `Tok`, `Token`, `Kw`, `punct`, `is_keyword`, `unicode_escape` moved to `token.rs`, `BUILTIN_PHRASES`, `builtin_phrase`, `continues_a_value` to `words.rs`; `ast::label_text` no longer lexes (`token::is_plain_name`). `cache::parse` (and so `project::load`) reads with the prom parser, `ParseCache::rust()` and `parse_rust` with the Rust one; the types of a project nothing else typed are the prom checker's; the prom checker's types that cannot be read stop the process; `selfhost.ast` carries the selfhost programs' typing (their trees found by a hash of their text) and `whole` is lowered with it, a text without a tree stops; binaries without `native` default to the prom front end on the typed VM, whatever the program's engine; `prom build` always carries what the prom front end read (`prom-program 3`). Tests take goldens (`tests/golden.rs`; `lexer.txt`, `parser.txt`, `trees.txt`, `checker.txt` and their broken inputs, written after the Rust-oracle tests passed on the same inputs) or the prom checker (`tests/check.rs`, `selfhost::problems_of`, `types_of_project`). `cache::parse` and the default types no longer reach the Rust ones in the playground either. §6.60 lists every use left: `--rust-frontend`, `prom fmt` (lenient parsing of retired forms), `prom-stage0`'s guard, and the tests of `--rust-frontend`. | T58, T59 | `tests/golden.rs` (322 runs); the four selfhost tests against their goldens, broken inputs included; the compare matrix (198 runs each: default, `PROM_FRONTEND=rust`; 132 without `native`); `scripts/refresh-seed.sh --check`; `scripts/native-smoke.sh`; `playground/test-depth.sh` | default path unchanged (within 0.2 ms); without `native` the prom front end is the default at +4.2 ms (`check examples/shop` 4.0 → 8.2), profiled: 57% decoding the typed VM's operations, 18% reading TIR |
| T61 | `prom fmt` on the front end written in prom | `parser.lenient_read_of` (a `lenient` field of `cursor`: the three places that report E0117 keep the value instead) reads a `run` inside a larger value as `parse_lenient` did; `selfhost::fmt_read` gives the prom front end's tokens (as `Token`s), tree and errors, read back in one pass (`ast_read::read_with_tokens`); `prom fmt` reads each file once, strictly, on up to 8 threads (leniently too only where E0117 was found; again if pass 1 changed it), lists the files without reading them (`ParseCache::unread`) and loads its project from those trees (`ParseCache::keep`); `fmt::Front` (`Prom`, `Rust` for `--rust-frontend`) replaces `TypesOf`. Pass 1 counts a statement's line only where it is said (it was quadratic), pass 2 finds modules by path once. `PROM_NO_RUST_FRONTEND` stops the Rust lexer, parser and checker. §6.61: the Rust front end is now used only by `--rust-frontend`, its tests and `prom-stage0`'s guard. The goldens' entries for `selfhost/parser.prom` (and the targets of its project, and the broken inputs made from them) written again, each first compared with the Rust front end's output. | T60 | `tests/fmt.rs` (tokens, trees and errors the same as the Rust front end's, strictly and leniently; fmt the same with each front end on every `.prom` file and six old programs, on stdin, by file and by folder); `tests/cli.rs` (`fmt_never_reaches_the_rust_front_end`); against main's binary on 590 files (the repository and the `.prom` files of v0.9.0, v0.12.0, v0.15.0): 1,924 runs, the same bytes, files written and exit codes, by default and with `--rust-frontend`; `scripts/refresh-seed.sh --check` | `fmt --check selfhost/` 114.4 → 53.5 ms, `examples/` 9.1 → 8.7 ms (medians of 40 rounds) |
| T62 | The Rust front end deleted | `src/lexer.rs`, `src/parser.rs`, `src/check.rs` deleted with all that only they used: `cli::Front` and `PROM_FRONTEND`, `--selfhost=compare` (`compare_checkers`, `compare_fronts`, `prom_types::compare`, `ir_dump`, `tir_compare_dump`, `selfhost::differences`, `tree_differences`), `fmt::Front`, `check_json::Report` and its `run`s and `json`, `lsp::analyze` and `analyze_cached`, `cache::parse_rust` and `ParseCache::rust`, the Rust tokens' printing (`tokens::json_lines`), `Tok::describe`, and the guards (`not_while_building`, `not_in_the_browser`, `not_without_rust_front_end`, `PROM_NO_RUST_FRONTEND`, `PROM_NO_RUST_CHECKER`); 8,825 lines of `src/` fewer. `--rust-frontend` and `--selfhost=compare` are refused by every command (exit code 2, one line saying why, `cli::front_flag`); `--selfhost` is still taken and does nothing; `PROM_FRONTEND` and the editor's `"selfhost"` setting are ignored. Tests that compared with the Rust front end compare with what it gave, written by main on the same inputs: `tests/fixtures/golden/cli/` (23 runs of `check`, `run`, `test`, `--estimate`, `replay`, `build`, with no AI provider found), `fmt-*.txt`, `lsp*.txt`, `serve.txt`; no golden kept before changed. CI no longer runs the Rust front end; the native jobs check and test every example. | T61 | `scripts/temp-check.sh --workspace`; the new goldens, first passed against the binary and library of main with the Rust front end; `tests/cli.rs` (`the_flags_of_the_rust_front_end_are_refused`); clippy on the workspace, without `native`, for the playground (wasm32) and `prom-wasm-vm` (wasip1); `scripts/native-smoke.sh`; `scripts/wasm-vm.sh`; `scripts/refresh-seed.sh --check` | the same within the noise (`check selfhost` 21.4 → 21.1 ms median of 25, alternated); binary 12,817,776 → 12,219,360 bytes |
| M10 T1 | `prom fmt` written in prom | `selfhost/fmt.prom` (both passes, the levels of the phrases, the notes, and a check of what `ast_read` could read back) replaces the rewriting of `src/fmt.rs` and `src/words.rs`; `src/fmt.rs` keeps the files, the threads and the types of the project, asking lowering's types (`Refine`) only where the checker said `unknown` (`phrased_with`); deep chains walked in loops (§6.65) | T61, T62 | `tests/fmt.rs` and the goldens, the new file's cases written by v0.17.0's code; 2,559 runs against v0.17.0 on the repository and three tags; 60,000 broken files and 4,800 projects at random | `prom fmt --check selfhost` and `examples` faster (measured, §6.65) |
| M10 T2 | `prom lsp`'s answers written in prom | `selfhost/lsp.prom` (go to definition, hover, symbols, completion, the types as far as the tree tells, and the places of names from the parser's tokens as `ast_read` measured them) replaces `src/lsp/analysis.rs`; `src/lsp/` keeps the protocol and positions; the runs keep what they are given among the crossings (`Runtime::keep_given`), and what does not change between checks is worked out once a check (`prepared_of`); the playground leaves `fmt.prom` and `lsp.prom` out (§6.68) | M10 T1 | the LSP goldens unchanged, the new file's cases written by main's code; 4,505,814 answers against main on the repository and three tags, 399,306 on 1,200 broken files: the same | hover and definition 2 to 9 times faster, completion and symbols faster on large files and the same on small ones, a check after an edit 23% faster on `selfhost/` (measured, §6.68) |
| M10 T3 | `--estimate` written in prom | `selfhost/estimate.prom` (the questions reachable from a flow by the checker's calls, their models, documents and values, the schema of their answers written as a run sends it, the smallest answers, the tokens and the totals per model with the providers' prices) replaces `src/estimate.rs`; Rust keeps the documents, the values given (JSON) written as a run sends them, the price tables and the printing; the playground leaves `estimate.prom` out (§6.69) | M10 T2 | the `--estimate` goldens unchanged, the new file's cases written by main's code; the schema of 96 questions the one a run sends; 56,855 runs against main on the repository and three tags, 78,012 on 2,144 broken files: the same | the same within the noise; `test --estimate` with no test that asks 2.6 times faster (measured, §6.69) |
| M10 T4 | What `prom check` prints written in prom | `selfhost/output.prom` (the order of the problems, their places read as the Rust spans did, the layout of each with its colors, the summary and counts, the `--json` document) replaces `diag::render`, the printing of `src/cli/mod.rs`, `check_json::write_document` and the playground's copy; `prom check` prints in the run that checks (`output.check_shown`); Rust keeps the colors asked for, the paths shown and the writing; `output.prom` is linked in a part of its own (§6.71) | M10 T3 | the goldens unchanged, the new file's cases written by main's code; 9,422 commands against main on the repository, three tags and twelve corner cases, 47,675 on 2,000 broken files, 880 answers of the playground: the same | a clean check the same within the noise, one with many errors 13% faster (17% with `--json`); the playground's module +0.80% brotli (measured, §6.71) |
| M10 T5 | The tree interpreter removed | `src/runtime/code.rs` and the tree half of `src/runtime.rs` (`Runtime::codes`, `value::BuildAddress`, `Engine::Tree`) deleted; `TextFn` moved to `src/runtime/text_fn.rs`; `PROM_ENGINE=tree` and `PROM_INTERP=tree` refused with exit code 2 by `prom` and by built executables (`Engine::removed_in_env`); `tests/engines.rs`, `tests/cli.rs` and `tests/run.rs` compare the four engines left; 1,634 lines of Rust fewer, `prom` 66 KB smaller, the playground's module 1.9% (§6.72) |
