# Prom: the system layer (design)

Status: **design** (PROM-158, M12 T1); steps S1 and S2 (§3, §4) are built
(PROM-159, [typed.md](typed.md) §6.75), S3 (§5, PROM-163, typed.md
§6.77), S4 (§6, §7, PROM-168, typed.md §6.81), and S5 (§8, the folders,
time and random bytes of §9.3 and §9.5, and §11's rules for streams,
PROM-171, typed.md §6.83); the rest is not. It is the contract
for M12 (PROM-126): a low-level layer
in prom good enough to write prom's own runtime, so that the last Rust
(about 83,000 lines today, most of it the runtime and its two engines) can
move into prom. Each part below names the step of §17 that builds it; the
step adds the part to [core.md](core.md) and [cheatsheet.md](cheatsheet.md)
when it lands, and its record ("as built") to [typed.md](typed.md).

The layer covers, in the order they are built:

| § | Part | Unblocks |
|---|---|---|
| 3 | Character codes | the lowering written in prom (PROM-156), UTF-16 positions in `prom lsp` |
| 4 | Integers as bits | hashes and codecs in prom |
| 5 | `bytes` | the cache's codecs, file formats, network buffers |
| 6 | Failure as a value: `outcome`, `try`, `or stop` | every operation that can fail for reasons outside the program |
| 7 | Permissions | keeping AI workflows away from files, programs and the network unless the project says so |
| 8 | Files and folders | the cache, project loading, `prom fmt`, traces |
| 9 | The program, its environment and standard streams | the command line (`src/cli/`) |
| 10 | Child processes | providers, the link step of `prom build` |
| 11 | Handles | the rules shared by open files, processes, connections and tasks |
| 12 | Tasks, channels and shared cells | `prom serve`'s workers, parallel loading, the language server's loop |
| 13 | Sockets | `prom serve` |
| 14 | `unsafe`: raw memory and foreign calls | the runtime kernel, the allocator, reference counts |
| 15 | The build cache | a toolchain whose cache stays small when prom builds itself |
| 16 | Engines | how each primitive runs on the typed VM, on native code and in the playground |

Grammar blocks extend core.md's: `::=` defines a form, `<value1>`,
`<value2>` and `<value3>` are values at the levels of core.md §5.8, `[...]`
is optional, `{...}` repeats and `|` separates choices. Every new word is
contextual: special only where the rest of its form follows, so no name a
program uses today changes meaning (stability.md §2.1).

§17 is the implementation plan, PR by PR, with the Rust each step lets us
delete. §18 lists the decisions taken on the questions this design raised, and §19
the new error codes.

---

## 1. Principles

1. **Ordinary prom stays ordinary.** A flow that asks the AI and branches on
   its answers never meets this layer. Everything here is advanced level
   (core.md §0) and most of it is unavailable until the project grants it
   (§7). Nothing in this document changes the meaning of a program that
   `prom check` accepts today.
2. **Natural words, no calls.** System operations are phrases and statements
   in the style of core.md §5.8: `read bytes of file p`, `write report to
   file p`, `send job to jobs`, `wait for worker`. There are no `f(x)` calls,
   no `::`, no method dots. Flows written in prom are still run with `run`.
3. **Values stay values.** Every prom value is immutable to everyone who can
   see it, and is changed in place only when it is held once (typed.md
   §4.4). The system layer keeps that rule. What is not a value (an open
   file, a running program, a connection, a task) is a **handle** (§11):
   it has one owner at a time and is never copied.
4. **Safety at Rust's level without Rust's annotations.** prom has no
   references, no closures and no global mutable state. A flow sees only
   its inputs and what it makes. That is why it needs no lifetimes: the
   ownership pass already decides, without the author, where values are
   moved, lent and dropped (typed.md §4.6). The checker adds four rules,
   and only four: handles are moved, not copied (§11); a `change` block of a
   shared cell does not block (§12.5); system operations need a permission
   (§7); raw memory and foreign calls only inside `unsafe:` blocks of the
   modules `prom.toml` lists (§14). With those, a program without `unsafe`
   cannot read freed memory, read memory out of bounds or race on data.
5. **Failure is a value when you ask for it.** Without `try`, a system
   operation that fails stops the run with a message, exactly as `read file`
   does today. With `try`, it gives an `outcome` the flow can branch on
   (§6). There is no exception and no unwinding.
6. **The minimum that the real Rust needs.** Every primitive here is used
   by code that exists in `src/` today (§2). Conveniences come later, as
   flows written in prom, not as more built-ins.
7. **One behaviour on every engine.** Each primitive is one function of the
   runtime kernel, called by the typed VM and by native code alike (§16),
   so the two engines cannot disagree. The playground reports what it
   cannot do when the program is checked, not halfway through a run.
8. **Small and shared caches.** Whatever this layer lets prom build (its
   own runtime, executables), the cache it leaves behind is
   content-addressed, shared across projects and checkouts, bounded and
   collected (§15).

---

## 2. Where the needs come from

What the Rust that has to move uses today (line counts from `wc -l`, main at
1ccce75). This table is the reason each primitive exists; §17 maps the steps
back onto it.

| Rust | Lines | What it needs from the system |
|---|---|---|
| `src/cli/mod.rs`, `fmt_cli.rs`, `trace_cli.rs`, `src/main.rs` | 2,244 | the arguments; exit codes 0, 1 and 2; whether stdout and stderr are terminals (`is_terminal`) and `NO_COLOR`; writing and flushing stdout and stderr; reading all of stdin (`prom fmt -`); the current folder; about fifteen environment variables (`PROM_ENGINE`, `PROM_CACHE_LIMIT`, `PROM_CACHE_DIR`, `HOME`, `XDG_CACHE_HOME`, `CC`, `PATH`, ...) |
| `src/project.rs` | 1,079 | listing folders with the kind of each entry, links told apart; following a linked folder; `canonicalize`; walking up to find `prom.toml`; reading files as text; parsing files on up to 8 threads |
| `src/cache/` | 3,482 | LEB128 and zigzag integers, `f64` as 8 bytes little-endian, length-prefixed UTF-8; FNV-1a 64 and a 4-lane multiply-rotate checksum (64-bit wrapping arithmetic, xor, rotations); write to a file of its own then rename; modes `0700` and `0600`; reading a file whole; modification times read and set (as "last used"); listing and deleting folders; the time now; a counter and the process id for unique names; raw deflate (`miniz_oxide`) |
| `src/cli/serve.rs` | 889 | binding a TCP listener; a pool of worker threads, each accepting; read and write timeouts; `shutdown(Write)`; a thread per run with a deadline (`recv_timeout`); a constant-time comparison of secrets |
| `src/cli/build.rs`, `built.rs` | 732 | a temporary folder; writing an object file; running `cc` with arguments and reading its exit status and stderr; the path of the running program; a C entry point taking `argc` and `argv` |
| `src/provider.rs` | 440 | finding a program on `PATH` (and next to `prom`); running it with stdin, stdout and stderr piped or discarded; writing a request to its stdin and closing it; waiting for its output |
| `src/lsp/` | 1,950 | Content-Length framing over stdin and stdout on reader and writer threads; a receive with a timeout (80 ms debounce); UTF-16 code units of a text (`pos.rs`) |
| `src/handoff.rs` | 81 | a one-shot channel and a thread that catches a panic |
| `src/typed/mem.rs`, `src/value/count.rs`, `src/value/text.rs` | 5,000+ | aligned allocation; `mmap`, `munmap`, `madvise`, `mach_vm_remap` (the only hand-written foreign calls in `src/`); signed counts changed with plain or atomic operations; fences; raw loads and stores at offsets |
| `src/runtime/tvm/tnative.rs` and the kernel | 8,000+ | the 33 `k_*` functions and 6 `prom_rt_*` functions with the C calling convention; frame chunks aligned to 1 MB; thread-local arenas; a compile thread; a depth counter instead of catching stack overflows |

Over all of `src/`: 539 `unsafe` blocks, 187 `unsafe fn`, 44 `extern "C"`
functions; outside the engine and memory, only `cli/built.rs` (4),
`cache/pack.rs` (1) and `selfhost.rs` (1). No signal handling anywhere. That
shapes §14: `unsafe` is needed for the kernel and memory, and nowhere else.

The minimum set, then: character codes; 64-bit integer bit operations;
bytes with fixed-width integers; whole-file reads and writes, rename,
folders, details, times, modes, locks; arguments, environment, standard
streams, exit codes; running a program with pipes; threads with channels,
a timeout on receive, and a mutex-like cell; TCP listen, accept, connect,
read, write and timeouts; and, in marked modules only, raw memory, atomics
and calls to C.

---

## 3. Character codes

Programs that read text one character at a time (the lexer, the language
server, the lowering being written in prom) need a character's number, not
only `character of n` the other way round. Today `selfhost/lsp.prom`
measures the UTF-8 size of a character by sorting it against
`character of 128`, `2048` and `65536` (`utf8_size`); with codes it is one
comparison.

| Written | Gives | Meaning |
|---|---|---|
| `character code of c` | integer | the Unicode number of `c`, which must be one character: `character code of "A"` is 65, of `"đ"` 273. Anything else (`""`, `"ab"`) stops the run |
| `character codes of t` | list of integer | the number of each character of `t`, in order |
| `character of n` | text | unchanged (core.md §5.10): the character with the number `n` |
| `position of p in t` | integer, optional | where the text `p` first starts in `t`, counted in characters from 1, or `missing` |
| `position of p in t from i` | integer, optional | the same, looking from character `i` on |

```prom
# How many bytes of UTF-8 a text takes (selfhost/lsp.prom's utf8_size).
flow utf8_size t as text, gives integer:
    set size to 0
    for each code in character codes of t:
        if code is less than 128:
            set size to size + 1
        else if code is less than 2048:
            set size to size + 2
        else if code is less than 65536:
            set size to size + 3
        else:
            set size to size + 4
    finish with size

# The UTF-16 length of a text, which LSP positions count in.
flow utf16_size t as text, gives integer:
    set size to 0
    for each code in character codes of t:
        set size to size + 1
        if code is at least 65536:
            set size to size + 1
    finish with size
```

- **Why `character code of` and not `code of`.** A phrase word wins over a
  field of the same name (core.md §5.8), and `code` is a field of
  `selfhost/lexer.prom`'s `problem` and of 17 other reads in the
  repository: `code of c` would change their meaning. `character code of`
  is two words, and `character` followed by `code` is an error today, so
  the phrase breaks nothing and reads as the pair of `character of`.
- **No list is made in a loop.** `for each code in character codes of t`
  and `for each c in characters of t` step through the text in place; the
  list is made only when it is kept.
- `position of ... in ...` works on bytes too (§5.3). `position` is not a
  field anywhere in the repository; `in` after the value of `position of`
  is part of the phrase, as in `sum of f in l`. *As built (S1):* without
  `in` after that value, `position of x` is still the field `position` of
  `x`, so no program that reads such a field changes meaning.
- *As built (S1):* the start after `from` is a value with `+ - * /`, as
  the positions of `characters a to b of t` are, not a level 2 value:
  `position of p in t from k + 1` looks from `k + 1`. Nothing could be
  added to what `position of` gives anyway (it may be missing).
- *As built (S1):* a `from` below 1 looks from the start (as `characters a
  to b of t` clamps); past the end nothing is found, except `""`, found
  just after the last character.

Grammar (level 1 of core.md §5.8):

```
<char-code>  ::= character code of <value1>
<char-codes> ::= character codes of <value1>
<position>   ::= position of <value1> in <value1> [from <value4>]
```

(`<value4>` is a value with `+ - * /`, as a position of core.md §5.8 is.)

---

## 4. Integers as bits

`integer` is a signed 64-bit whole number, and arithmetic past its range
stops the run (core.md errors). Hashes, checksums and codecs need the other
arithmetic: on the 64 bits, wrapping around. These phrases sit at level 3,
with `div` and `mod`, and take integers (E0250).

| Written | Gives |
|---|---|
| `a bit and b`, `a bit or b`, `a bit xor b` | the bits of both, of either, of one only |
| `bit not a` | every bit flipped (level 2, like `-a`) |
| `a shifted left by n`, `a shifted right by n` | the bits moved by `n` (0 to 63, else the run stops); right shifts bring in zeros. An arithmetic shift right is `a div 2^n`, which rounds down: write it with `div` |
| `a rotated left by n`, `a rotated right by n` | the bits moved round (by 0 to 63, as shifts: *as built*, so that a mistaken count is caught rather than taken modulo 64) |
| `a wrapping plus b`, `a wrapping minus b`, `a wrapping times b` | the result modulo 2^64, as a signed integer |
| `a as unsigned text` | the 64 bits read as an unsigned number, in decimal: `-1 as unsigned text` is `"18446744073709551615"` |
| `a as hex` | the 64 bits in 16 lowercase hex digits |

```prom
# FNV-1a 64 over bytes (src/cache/bytes.rs `fnv`).
flow fnv data as bytes, gives integer:
    set h to -3750763034362895579          # 0xcbf29ce484222325
    for each b in data:
        set h to h bit xor b
        set h to h wrapping times 1099511628211
    finish with h
```

*As built (S2):* the parser names these built-ins (and those of §3) by the
words of their phrase, `"bit xor"`, `"shifted left by"`,
`"character code of"` (ast.md), so no old call (`f(x)`, W0120) can write
them. On the typed engines `bit and` to `wrapping times` are one TIR
instruction each (`Inst::Int` with an `IntOp` of its own, `bit not a` as
`a bit xor -1`), which native code compiles to one machine instruction,
rather than kernel calls: §16.1's rule is kept in spirit, the two engines
and the playground sharing one Rust function for each (`IntOp::bits`).

Hex literals are not added: `0x` is not a number in prom (tokens.md), and
the comment beside a constant says what it is. §18 Q4 discusses it.

Grammar:

```
<bits>   ::= <value2> (bit and | bit or | bit xor) <value2>
           | <value2> (shifted | rotated) (left | right) by <value2>
           | <value2> wrapping (plus | minus | times) <value2>
           | <value2> as (unsigned text | hex)
<value2> ::= ... | bit not <value2>
```

---

## 5. `bytes`

### 5.1. The type

`bytes` is a built-in type, like `text`: a sequence of whole numbers from 0
to 255, immutable, any length. It is what files, pipes and sockets carry;
`text` is bytes that are known to be UTF-8 and are counted in characters.

There is **no separate buffer type.** A `bytes` value a flow made with
`set` grows in place with `add`, exactly as a list does (core.md §5.2,
E0243 for inputs), with room doubled as it grows, because a value held
once is changed in place (typed.md §4.4). A buffer is just bytes that
nobody else holds yet. When it is given away, it is shared and immutable
like any value.

```prom
set out to empty bytes
add "prom-cache 21\n" as bytes to out
add unsigned 32 bit little endian count of entries to out
for each e in entries:
    add run encoded with e: e to out
write out to file path
```

### 5.2. Making and converting

| Written | Gives | Meaning |
|---|---|---|
| `empty bytes` | bytes | no bytes; the start of a buffer |
| `t as bytes` | bytes | the UTF-8 of the text `t`. It never fails and costs nothing: the bytes share the text's memory |
| `b as text` | text, optional | the bytes read as UTF-8, or `missing` when they are not UTF-8. Check it with `is not missing` (W0280), as `t as number` |
| `b as hex` | text | two lowercase hex digits per byte |
| `l as bytes` | bytes | a list of integers, each 0 to 255 (any other stops the run) |
| `n random bytes` | bytes | `n` bytes from the system's secure random source (§9.5) |
| `digest of b` | bytes | the BLAKE3 hash of `b`, 32 bytes (§15, §18 Q5) |

`as` after a value takes `text`, `number`, `integer`, and now `bytes`,
`hex` and `unsigned text` (core.md §5.8, the table of `as`).

### 5.3. Reading

Bytes are counted from 1, like characters and items (§18 Q1).

| Written | Gives | Meaning |
|---|---|---|
| `count of b` | integer | how many bytes |
| `byte i of b` | integer | byte number `i`, 0 to 255. A number outside stops the run, with the message of `item i of l` |
| `bytes a to b of data` | bytes | bytes `a` to `b`, both included, clamped as `characters a to b of t`; shares memory, copies nothing |
| `for each n in b:` | | each byte, as an integer |
| `a + b` | bytes | the two joined |
| `b starts with p`, `b ends with p`, `b contains p` | yes/no | as on text |
| `position of p in b [from i]` | integer, optional | where `p` first starts, counted in bytes |
| `a is b` | yes/no | the same bytes |

`count of (t as bytes)` is the UTF-8 size of `t`; the engines fold it and
make no bytes.

### 5.4. Integers of fixed width

Files and protocols store numbers in a fixed number of bytes, in an order.
One phrase family names the kind, and the kind always says its width and,
past one byte, its order:

```
<int-kind> ::= (signed | unsigned) (8 | 16 | 32 | 64) bit [<order>]
             | float (32 | 64) bit [<order>]
<order>    ::= little endian | big endian
```

| Written | Gives | Meaning |
|---|---|---|
| `<int-kind> at i of b` | integer (number for `float`) | the value stored at byte `i` of `b`. Bytes past the end stop the run. `unsigned 64 bit` above the largest integer stops the run; read it as `signed 64 bit` to keep the bits |
| `add <int-kind> n to buf` | | appends `n` in that many bytes. A value that does not fit (300 as `unsigned 8 bit`) stops the run |
| `set <int-kind> at i of buf to n` | | writes `n` over the bytes at `i` (a length filled in after the body is known); `buf` is held by the flow (E0243), the bytes must exist |
| `add b to buf` | | appends bytes |
| `add byte n to buf` | | appends one byte |

The order is required for every width above 8 (E0404): a program that reads
a file written on another machine must say which order the file uses.

```prom
# The magic word and the length that start a packed entry (src/cache/pack.rs).
flow packed_length data as bytes, gives integer, optional:
    if count of data is less than 12 or not (bytes 1 to 4 of data is "prz" as bytes + [1] as bytes):
        finish
    finish with unsigned 64 bit little endian at 5 of data
```

LEB128 and zigzag integers (the cache's codec) are written in prom with
§4's phrases. If they are measured to matter, they become kernel phrases
later (`add varint n to buf`), not before.

### 5.5. Representation

`bytes` has the layout of `text` (typed.md §3.3, `src/value/text.rs`): 24
bytes, up to 14 bytes in place, else a view (start, end) of a counted
block. The block's flag "known UTF-8" is what tells text from bytes, so
`t as bytes` is the same view, and `b as text` checks the bytes once and
shares them. The character index of a text is built lazily, as today, and
bytes never build one. `add` grows the block in place when it is held once
(the `push_str` path), and reads of fixed-width integers compile to a
bounds check and a load (§16).

*As built (S3)*, where the design left a choice or was changed
(typed.md §6.77 has the rest):

- **Names.** As in S1 and S2, the parser names each built-in by its
  words: `"empty bytes"`, `"as bytes"`, `"digest of"`, `"byte of"` (the
  position, then the bytes), `"bytes of"` (from, to, the bytes), and for
  a kind the kind's words: `"unsigned 32 bit little endian at"` (a read),
  `"set unsigned 32 bit little endian at"` (a write: `set <kind> at i of
  buf to n` is `set buf to` a call of it on `i`, `buf` and `n`), and
  `"unsigned 32 bit little endian"` and `"byte"` (the bytes `add <kind> n`
  and `add byte n` append: `add` of a call). `<kind> n` and `byte n` are
  not values anywhere else; `add unsigned 8 bit at 1 of b to l` adds the
  integer read, as `at` follows the kind.
- **E0404** is reported by the checker at the phrase, with the two orders
  to write in its note.
- **The representation.** The static type tells bytes from text, not a
  flag of the block: a block made for bytes (by `l as bytes`, `add`,
  `digest of`, ...) says each byte is one character, so that nothing that
  counts characters ever looks into it, and engines never read bytes as a
  Rust `str`. `t as bytes` is the text's own view (a count, no copy). `b
  as text` checks the bytes once; it shares them when they are a whole
  block that was made as text, or ASCII, and copies them otherwise. Up to
  14 bytes are kept in place, as for text.
- **`count of (t as bytes)`** is not folded: `t as bytes` shares the
  text's memory (a count, no copy), then its length is read.
- **Native code** inlines `count of b`, `byte i of b` and the reads of
  integer kinds from bytes longer than 14 (a bounds check and a load; the
  kernel for bytes kept in place). It also inlines `set <kind> at i of buf
  to n` for integer kinds when `buf` is a whole block of more than 14
  bytes, held once and made as bytes or ASCII. That is a bounds check, a
  check that `n` fits and a store (typed.md §6.84). Float reads and
  writes, other writes and `add` go through the kernel (§16.1 meant to
  inline `add byte` too). `add b to buf`, `add byte n to buf`, `add <kind>
  n to buf` and `set <kind> at i of buf to n` hand `buf` over: the
  ownership pass gives it, as it gives `add` its list. So it grows or is
  written over in place when held once, on both engines. Building
  1,000,000 records of 13 bytes with three `add`s each takes under 0.1 s
  (typed.md §6.77 has the measurements).
- **Out of range.** `byte i of b` fails as `item i of l` does, in its own
  words (`there is no byte 4: there are 3 bytes, numbered from 1 to 3`).
  A float read that is infinite or not a number stops the run, as prom
  holds no such numbers; a `float 32 bit` write rounds to the nearest
  32-bit float and stops the run when the number is too large for one.
  `unsigned 64 bit` holds 0 to 9223372036854775807 when written as well.
- **Elsewhere.** A value of type `bytes` is a list of its numbers in JSON
  and in traces (`[104, 105] as bytes`); an input `data as bytes`, or a field
  of type `bytes` in an input, takes the same list from outside (`prom run
  --input`, `prom serve`: each number 0 to 255, else the run is refused
  with `expected bytes`); tests cannot write bytes, as they give text or a
  list of integers. A project that declares a type named `bytes` keeps
  it. `n random bytes` comes with S5 (§9.5).

Grammar:

```
<value1> ::= ... | empty bytes | byte <position> of <value1>
           | bytes <value2> to <value2> of <value1>
           | <int-kind> at <value2> of <value1>
           | <value1> random bytes | digest of <value1>
<add>    ::= add (<value> | byte <value> | <int-kind> <value>) to <name>
<set>    ::= ... | set <int-kind> at <value2> of <name> to <value>
```

---

## 6. Failure as a value: `outcome`, `try`, `or stop`

### 6.1. How prom fails today, and what is added

prom has two ways to fail: an optional value (`t as number` is `missing`
when `t` is not a number; check it with `is not missing`), and `stop with`,
which ends the run and cannot be caught (core.md §11.5 leaves catching open).
`read file p` stops when the file is not there.

System operations fail for reasons outside the program: a file was
deleted, a disk is full, a program is not installed. A program must be able
to handle that, and `missing` cannot say why. So:

- **Without `try`**, every system operation behaves like `read file`: if it
  fails, the run stops with a message naming the operation and the reason.
  Scripts stay short, and nothing fails silently.
- **With `try`** in front, the operation gives an **`outcome`**, a built-in
  choice with fields (core.md §5.13), and the flow decides.

```prom
set found to try read text of file "notes/today.md"
when found is failed:
    finish with "no notes today (" + message of problem of found + ")"
when found is done:
    finish with value of found
```

### 6.2. The types

```
outcome of X is one of:           # built in; X is any type
    done has:
        value: X
    failed has:
        problem: system problem

outcome is one of:                # for operations that give nothing
    done
    failed has:
        problem: system problem

system problem has:               # built in
    kind: problem kind
    message: text                 "what the system said, in English"
    path: text, optional          "the file, folder, program or address involved"
    code: integer, optional       "the system's own error number, where there is one"

problem kind is one of:           # built in
    "not found", "not allowed", "already exists", "not a folder",
    "is a folder", "not empty", "not valid", "timed out", "closed",
    "interrupted", "no room", "too large", refused, "not available", other
```

`refused` is prom's own refusal: the path is outside what `[permissions]`
grants (§7). `"not allowed"` is the system's (`EACCES`, `EPERM`). `"not
available"` is a target without the operation (§16.3).

### 6.3. Using an outcome

Everything that works on a choice with fields works on an outcome, and
three short forms cover the common cases:

| Written | Meaning |
|---|---|
| `when r is done:` / `when r is failed:` | branch; inside, `value of r` or `problem of r` |
| `if r is failed:` + a branch that ends the flow | after it, `value of r` is known (core.md §5.3) |
| `r otherwise d` | the value, or `d` when it failed (core.md §5.15, extended to outcomes) |
| `x or stop` | the value of `x`, or stop with its problem's message: what happens without `try`, kept for a value already in a name |
| `finish with r` | in a flow that `gives outcome of X`: hand the outcome on as it is |

```prom
flow config_of folder as text, gives outcome of text:
    set r to try read text of file folder + "/prom.toml"
    if r is failed and kind of problem of r is "not found":
        set r to try read text of file folder + "/.prom.toml"
    finish with r
```

To hand on the failure of an outcome of another type, make a new one:
`finish with outcome.failed { problem: problem of r }` (the type comes from
`gives`).

### 6.4. Rules

- `try` goes only before a system operation: a phrase or statement of §5.2
  (`random bytes`), §8 to §13 (E0401). It does not catch `stop`, nor the
  failures of the program's own logic (an item past the end of a list, a
  division by zero): those are mistakes in the program, not in the world.
  The one exception is `try wait for t` on a task (§12.3), whose flow ran
  apart.
- A statement made a value by `try` is kept: `set saved to try write report
  to file p`. A line that starts with `try` and keeps nothing is an error
  (E0403): ignoring a failure is written out, `if saved is failed: ...`, or
  `try ... otherwise` where there is a value.
- An outcome cannot be the answer of an `ask`, and the AI never sees a
  `system problem` unless the flow passes its `message` in `about`.
- `try` is a contextual keyword: special only right before an operation it
  applies to. `try` as a name still works everywhere else.

Grammar:

```
<value>  ::= ... | try <system-phrase> | try <system-statement>
           | <value> or stop
```

`or` followed by `stop` cannot be a yes/no `or` (`stop` is not a value), so
`x or stop` reads one way only.

---

## 7. Permissions

### 7.1. Why

A prom program is usually an AI workflow written by someone who is not a
programmer, sometimes partly by an AI. It must not get access to files,
programs or the network because one line asked for it. prom already treats
AI calls this way: every `ask` is visible in the structure, models are named
in `prom.toml`, and `prom check` says which flows are AI flows. Permissions
do the same for the system.

### 7.2. Granted in `prom.toml`, found by the checker

```toml
[permissions]
read = ["data", "~/.config/invoices"]   # folders the program may read
write = ["out", ".prom-cache"]          # folders it may write, make and delete in
environment = ["HOME", "INVOICE_*"]     # variables it may read; * at the end only
run = ["git", "pdftotext"]              # programs it may run, by name or path
network = ["listen 127.0.0.1", "connect api.example.com:443"]
tasks = true                            # tasks and channels (§12)
unsafe = ["/kernel"]                    # modules that may hold unsafe code (§14)
```

- **Defaults.** Without `[permissions]` a program may read the files of its
  own project, as `read file` does today, take the time and random bytes,
  and use the standard streams and its arguments. Nothing else.
- **Paths** in `read` and `write` are folders. A relative one starts at the
  project root, `~` is the home folder, `"*"` is everything. `write` implies
  `read`. Paths are compared after links are followed, like `read file`'s
  check today (`read_project_file`): a link that leads out of a granted
  folder is refused.
- **Found, not declared.** The checker knows which operations each flow
  uses, and which flows it runs, the way it already knows which flows ask
  the AI (core.md §6.3): prom has no dynamic calls, so the set is exact. A
  flow that uses an operation the project does not grant is an error at its
  line (E0420), with the chain of flows that reach it and the line to add
  to `prom.toml`. `prom check` lists each flow's kind with its permissions:

  ```
  /tools/report.build      deterministic; reads files, writes files, runs git
  /support/reply.reply     AI flow
  ```
- **Checked again while running** for what the checker cannot see: the
  actual path, variable name, program and address, against the grants.
  Outside them, the operation fails with kind `refused` (or stops, without
  `try`).
- **A single file without `prom.toml`** gets the defaults. `prom run
  --allow write=out` grants for one run (§18 Q6).
- **Executables** made by `prom build` carry the project's grants and are
  held to them.
- **The playground** grants nothing beyond the defaults, and has no
  folders outside the project (§16.3).

Permissions guard against mistakes and against a program doing more than its
author meant. They are not a sandbox against hostile native code: `unsafe`
code (§14) can do anything, which is why the modules that may hold it are
listed by the root project.

*As built (S4)*, where the design left a choice, was silent, or said two
things (typed.md §6.81 has the rest):

- **Names.** The parser names the operations by their words: `"read text
  of file"`, `"read bytes of file"`, `"file exists"` (the path read at the
  `+`/`-` level, so `file a + "/b" exists` works), `"try"` (a call of the
  operation's call) and `"or stop"`. `outcome of X` is a type node of its
  own (`outcome_type`); `system problem` and `problem kind` are two-word
  named types. The plain `outcome` (for operations that give nothing)
  waits for the first such operation (S5).
- **Relative paths start at the project root**, as `read file`'s do, not
  at the current folder (§8.1): S4 has no `current folder` yet (§9.3,
  S5). S5 decides whether they move.
- **`file p exists`** never fails for a file that is not there (`no`), but
  a path outside the project and its grants stops the run (`refused`), so
  `try file p exists` is allowed and gives an `outcome of yes/no`.
- **`read file` gains granted folders** (§17), but keeps its meaning
  otherwise (§8.1 and §17 said two things): a path of it written out that
  leads outside is not E0420, it is refused while running as it always
  was, so every program accepted before is accepted now. `try read file p`
  works.
- **`x or stop` is a stop**, as `stop with` is (a test expects it with
  `expect stop`), with the message `"<path>": <message>` (only `<message>`
  when the problem has no path). Without `try`, a failure is the run's
  error, worded as `read file`'s: `` `read text of file "a.txt"`: no such
  file in the project ``.
- **Narrowing.** "After `if r is failed:` ... `value of r` is known" (§6.3)
  needed the checker to know the other option: after `if x is o` whose
  branch ends the flow, and in the `else`, `x` holds the other option when
  it is a choice with fields of two options; in `otherwise:` of a `when`,
  `x` holds the one option no `when` handled. For every choice with
  fields, not only outcomes.
- **Problem kinds** used so far: `"not found"` (also for a granted folder
  with no such file), `refused` (outside the project and its grants, or
  `..` and absolute paths without grants), `"not valid"` (an empty path,
  text that is not UTF-8), and the system's own errors mapped by
  `std::io::ErrorKind` (`"not allowed"`, `"is a folder"`, ..., `other`)
  with `code` the system's error number.
- **E0420** is reported for a path written out as one text: a `..`, an
  absolute path or `~`, in no granted folder (compared after `.` and `..`
  are taken away, not after links: the run checks links). It names no
  chain of flows: the line is the one that reads. A path worked out while
  running is refused then. The note gives the line for `prom.toml`, or
  for a single file the `prom run --allow` that grants it.
- **Paths on every system.** A program writes paths with `/`, and the
  messages show them as written (E0420's note too), so `prom check` and a
  run say the same on Linux, macOS and Windows. Paths are compared, by the
  checker and while running alike, as `/` and their parts joined by `/`
  with `.` and `..` taken away (`permissions::slashed`): on Windows the
  drive or share is the first part (`C:\Users\x` is `/c:/users/x`), the
  `\\?\` that following links puts before a path is dropped, the whole is
  compared in lower case (Windows names that differ only by case the same
  file), and a path written from `/` (`"/opt/data"`, in the program or in
  `prom.toml`) is on the drive of the project's folder. The home folder is
  `HOME`, or on Windows `USERPROFILE` where `HOME` is not set. A path with
  a drive written in the program (`"C:/data"`) is whole only on Windows:
  the checker does not report it, and the run refuses it unless granted.
- **`--allow`** relative folders start at the file's folder, the project
  root of a single file, as in `prom.toml`. It takes `read`, `write`,
  `environment`, `run`, `network` and `tasks` (`unsafe` only in
  `prom.toml`), several separated by commas or `--allow` given again, and
  is refused (exit code 2) for a project with `prom.toml`. The trace has a
  `permissions` object when anything was granted.
- **`~`** in a path of the program means the home folder only where
  something is granted; without grants it is a folder of the project named
  `~`, as it always was for `read file`, and the checker says nothing.
- **`prom check`'s summary** shows `system reads files` for a flow that
  reads, or runs a flow that reads, and does not ask the AI, where it
  showed `fixed`; one that asks the AI stays `ai`, followed by `reads
  files`. The JSON of `prom check --json` does not carry it yet.
- **E0421** waits for an operation the playground cannot do: reading files
  works there, on the project's own copies, as `read file` does.
- **Executables and the playground** read only their own copies of the
  project's `.md` and `.txt` files, as `read file` does there, and nothing
  outside the project: an executable does not carry the grants yet, since
  it has no folder to start relative grants from.
- **Only `read` is used.** `write`, `environment`, `run`, `network`,
  `tasks` and `unsafe` are read and checked (E0209 for an unknown kind or
  a value of the wrong shape) and grant nothing until their operations
  come. (S5 made `write` effective, S6 `environment`, S7 `run`: their
  *As built* say how.)

---

## 8. Files and folders

### 8.1. Paths

A path is a `text`. It is written with `/` on every system; the runtime
converts it on Windows. A relative path starts at the **current folder**
(§9.3), except `read file`, which keeps its meaning (core.md §5.10: from the
project root, inside the project). `project folder` gives the project root,
so `project folder + "/data/a.csv"` names a file of the project from
anywhere.

| Written | Gives | Meaning |
|---|---|---|
| `project folder` | text | the project root (the folder of `prom.toml`), absolute |
| `folder part of p` | text | `p` without its last part: `folder part of "a/b/c.md"` is `"a/b"`, of `"c.md"` is `"."` |
| `name part of p` | text | the last part: `"c.md"` |
| `path parts of p` | list of text | the parts between `/`, empty parts and `.` left out |
| `p is an absolute path` | yes/no | `/a` on Unix, `C:/a` on Windows |
| `p resolved` | text | the absolute path with links followed and `.` and `..` gone (`canonicalize`); fails if it does not exist |

Joining is `+`: `folder + "/" + name`. Field names that would collide with a
new `of` phrase (`name`, `path`, `file`, `size`: 456, 31, 37 and 39 reads in
the repository) are why every path phrase ends in `part of`.

### 8.2. Reading and writing whole files

| Written | Gives | Meaning |
|---|---|---|
| `read file p` | text | unchanged: a UTF-8 file of the project, from the project root; it may now also read under a granted `read` folder (an absolute path, or `~`) |
| `read text of file p` | text | a UTF-8 file at `p` (from the current folder); not UTF-8 is a failure of kind `"not valid"` |
| `read bytes of file p` | bytes | the file's bytes |
| `write v to file p` | | `v` (text or bytes) becomes the content of `p`, created if needed. It **replaces atomically**: written to a file of its own in the same folder, then renamed over `p`, so a reader sees the old content or the new one, never half (the cache's write today). For anything that is not a plain file (a terminal, a pipe) it writes directly |
| `write v to file p, private` | | the same, readable and writable by the owner only (`0600`; folders it makes, `0700`) |
| `append v to file p` | | adds `v` at the end, creating the file if needed |
| `file p exists`, `folder p exists` | yes/no | whether `p` is there and is a file (a folder); never fails |

```prom
flow save_answer folder as text and key as text and answer as bytes:
    make folder folder, private
    write answer to file folder + "/" + key, private
```

### 8.3. Folders and details

| Written | Gives | Meaning |
|---|---|---|
| `make folder p` | | makes `p` and the folders above it that are missing; nothing if it is there (`mkdir -p`). `, private` as above |
| `entries of folder p` | list of folder entry | what `p` holds, **sorted by name** (Unicode code point), so every run sees the same order |
| `details of file p` | file details | kind, size and times of `p`, links followed |
| `move file a to b`, `move folder a to b` | | renames; replaces a file `b` (atomic on one disk) |
| `copy file a to b` | | copies the content |
| `delete file p` | | removes a file |
| `delete folder p` | | removes an empty folder |
| `delete all of folder p` | | removes the folder and everything in it, without following links |
| `touch file p` | | sets its modification time to now (the cache's "last used") |

```
folder entry has:                  # built in
    name: text
    kind: entry kind               # file, folder, link, other; a link is not followed
    size: integer                  "bytes; 0 for a folder"
    modified: integer              "milliseconds since 1970-01-01 UTC"

file details has:                  # built in
    kind: entry kind
    size: integer
    modified: integer
    private: yes/no                "only the owner may read and write it"
```

```prom
# The project's .prom files, walking folders (src/project.rs).
flow prom_files root as text, gives list of text:
    set found to an empty list
    for each e in entries of folder root:
        set path to root + "/" + name of e
        if kind of e is folder and not (name of e starts with ".") and not (name of e is one of "target", "node_modules", "dist"):
            set inner to run prom_files with root: path
            set found to found + inner
        else if kind of e is file and name of e ends with ".prom":
            add path to found
    finish with found
```

### 8.4. Locks

Two `prom` processes share a project's cache and, after §15, a user's store.
Atomic rename covers writes. One thing needs a lock: only one process should
sweep at a time.

```prom
hold lock on file store + "/.sweep", if free:
    run sweep with store: store
```

- `hold lock on file p:` waits for an exclusive advisory lock on `p`
  (created if needed), runs the block, and lets the lock go when the block
  ends, by any way: `finish`, `stop`, a failure. A lock cannot outlive its
  block, so it cannot be forgotten.
- `, if free` does not wait: when another process holds the lock, the block
  is skipped.
- Inside the block, `hold lock` on another file is allowed (locks of files
  are between processes, and a program holds them in the order written);
  the same file twice is an error (E0414).

### 8.5. Open files

Whole-file operations are enough for the cache, project loading and `prom
fmt`. A file read or written piece by piece (a large trace, a log) is opened
as a **stream**, a handle (§11) with the operations of §9.4:

| Written | Gives |
|---|---|
| `open file p for reading` | stream |
| `open file p for writing`, `open file p for appending` | stream |

The file is closed when the stream's last owner lets it go, or by `close s`
(which reports a failure to flush; letting it go ignores one, as Rust's
`File` does).

Grammar (statements start a line; each verb at the start of a line followed
by a value is an error today, so none of these changes an existing program):

```
<file-stmt>  ::= write <value> to file <value> [, private]
               | append <value> to file <value>
               | make folder <value> [, private]
               | (move | copy) (file | folder) <value> to <value>
               | delete (file | folder | all of folder) <value>
               | touch file <value>
               | hold lock on file <value> [, if free] :
<file-value> ::= read (text | bytes) of file <value1>
               | entries of folder <value1> | details of file <value1>
               | (file | folder) <value1> exists
               | open file <value1> for (reading | writing | appending)
```

*As built (S5)*, where the design left a choice, was silent, or said two
things (typed.md §6.83 has the rest):

- **Relative paths stay at the project root**, for every operation, not
  at the current folder (§8.1): the grants of `prom.toml` are relative to
  the project root, the checker can then tell where a path written out
  goes (E0420), and a test or an executable gives the same result from
  any folder. `current folder` is there (§9.3) for a program that wants
  it: `current folder + "/" + p`. For the operations S5 adds, an
  absolute path inside the project is allowed too, as `project folder +
  "/data/a.csv"`; `read file` and the reads of S4 (`read text of file`,
  `read bytes of file`, `file p exists`, and with them `folder p exists`)
  keep S4's rules and messages, which refuse it without grants, and may
  also read a folder granted to write.
- **`write` is effective**, and needed for everything that changes the
  disk, inside the project too: `write`, `append`, `make folder`, `move`,
  `copy` (to), `delete`, `touch`, `hold lock` and `open file` for writing
  or appending. Without any `write` grant each of them is E0420 wherever
  its path comes from; with grants, a path written out in none of them
  is. A folder granted to write may be read. A path worked out while
  running is checked then, after the links of the folders above it are
  followed (the last part is not followed for `delete` and the source of
  `move`, which act on a link itself).
- **Executables work on the disk** from the folder they are started in,
  which is their project folder: relative paths and the grants of the
  `prom.toml` they carry start there (S4 deferred the grants to this).
  `read file` still reads the copies they carry. So an executable built
  from a project and started in the project's folder does what `prom run`
  does there.
- **The playground** (§16.3) reads the project's files it holds, from
  `/`, which is also its `project folder` and `current folder`; the
  checker refuses what it cannot do with E0421 (writing, folders made,
  moved or deleted, locks, open files, `temporary folder`, `user cache
  folder`), and the run says the same with kind `"not available"` if it
  gets there. `time now`, `clock now` and `n random bytes` come from the
  browser (`Date.now`, `performance.now`, `crypto.getRandomValues`).
- **Names.** Each operation is a call of the built-in its words name,
  the values left out: `"write to file"`, `"write to file, private"`,
  `"append to file"`, `"make folder"`, `"move file"`, `"copy file"`,
  `"delete all of folder"`, `"hold lock on file, if free"`, `"open file
  for reading"`, `"read up to bytes from"`, `"write to"` (a stream),
  `"project folder"`, `"time now"`, `"random bytes"`, ... A statement is
  an expression statement whose value is the call (no new node), and
  gives `nothing`: `try` before it gives the plain `outcome`, `outcome of
  nothing`, whose `done` has no field. `hold lock on file p:` is read as
  an `if` whose condition is the call that takes the lock (yes, or with
  `, if free` no when another process holds it); lowering lets the lock
  go at the block's end and before each `finish` and `hand over` inside
  it, and a run that stops lets every lock it holds go.
- **`copy folder`** of the grammar is not built: §8.3 has `copy file`
  only, and copying a tree is a loop over `entries of folder`.
- **Streams** have the type `stream`, a name a project may still declare
  for itself. The checker applies §11.2 to streams (built here, before S7
  makes it general): `set b to s`, putting `s` in a list or a record,
  `add s to l` and `close s` give it away, and reading it after, on any
  path, is E0410; giving it to a flow with `run` lends it, and a flow
  lent a stream cannot give it away (E0410: the flows that *take* a handle
  wait for S7); comparing streams is E0411; giving away in a loop a
  stream made before it is E0412. A record or list holding a stream is
  not followed yet (S7). The run keeps a closed stream's operations
  failing with kind `"closed"` for the cases the checker cannot see.
- **`read line from s`** strips `\n` and a `\r` before it, and gives
  `missing` at the end; a last line without `\n` is still a line.
- **Locks** are `flock`-style advisory locks on Unix and `LockFileEx` on
  Windows (Rust's `File::lock`), on a file made if needed and never
  truncated. E0414 is reported for the same path written out as text
  (after `.` and `..` are taken away); the run refuses the same file
  again (compared by `permissions::slashed`, links followed) with kind
  `"not valid"`.
- **Messages** are the same on every system: the problem's `message` is
  fixed for each kind (`no such file or folder`, `it is a folder`, `the
  folder is not empty`, ...), and the system's own error number is in
  `code`. `read text of file`, `read bytes of file` and `file p exists`
  keep the words of S4.
- **`touch file p`** fails with `"not found"` when `p` is not there: it
  changes a time, it does not make files.
- **`p is an absolute path`** is yes for a path from `/` on every system
  (it is on the drive of the project's folder on Windows, as in
  `prom.toml`), and on Windows also for a drive (`C:/a`) or a share.
- **`prom check`'s summary** shows `writes files`, `uses the clock` and
  `uses random bytes` after `system` (or `ai`), as `reads files`.
- **`n random bytes`** with `n` below 0 stops the run; more than 1 GB at
  once is a failure of kind `"too large"`.

---

## 9. The program, its environment and standard streams

### 9.1. The entry flow

A prom program that is a command (`prom` itself, once its command line is
written in prom) names its entry in `prom.toml`:

```toml
[program]
main = "/cli/main.main"
```

```prom
flow main, gives integer:
    set args to program arguments
    if count of args is 0:
        write "usage: prom <command> [file-or-folder]\n" to standard error
        finish with 2
    ...
    finish with 0
```

- The entry flow takes no inputs and gives an integer, the exit code (0 to
  255; another value stops the run). A `stop` in it, or in what it runs,
  prints the message on standard error and exits with 1.
- `prom run` runs it with `--program` (`prom run cli/main.prom --program --
  check .`); `prom build` of a project with `[program]` makes an executable
  that runs it with its own arguments (instead of the one-flow,
  JSON-input executable of core.md §10).
- `exit with code n` ends the program at once from any flow: standard
  output and error are flushed, other tasks are not waited for. Prefer the
  entry flow's result; `exit` is for a deep error path.

### 9.2. Arguments and environment

| Written | Gives | Meaning |
|---|---|---|
| `program arguments` | list of text | the arguments after the program's name. Needs no permission |
| `program path` | text | the path of the running executable (`current_exe`) |
| `environment variable n` | text, optional | the variable named `n`, or `missing` |
| `environment variables` | table of text | every variable the project may read |

A program cannot change its own environment: setting variables while other
threads read them is a data race in every C library (Rust 2024 made
`set_var` unsafe for this reason). A child gets its variables through its
command (§10).

### 9.3. Folders of the system

| Written | Gives |
|---|---|
| `current folder` | the current folder, absolute |
| `home folder` | text, optional |
| `temporary folder` | the system's folder for temporary files |
| `user cache folder` | `~/Library/Caches` on macOS, `%LOCALAPPDATA%` on Windows, `$XDG_CACHE_HOME` or `~/.cache` elsewhere (the rule prom's own cache uses) |

There is no way to change the current folder (it is shared by every thread
of the process); a child gets its own (§10).

### 9.4. Standard streams, and streams in general

`standard input`, `standard output` and `standard error` are streams. Unlike
the streams of files and pipes they are shared handles (§11): any flow and
any task may use them, and a write of one value is never mixed with
another task's.

| Written | Gives | Meaning |
|---|---|---|
| `write v to s` | | writes text or bytes to the stream `s` |
| `read line from s` | text, optional | the next line, without its `\n` (and `\r`), or `missing` at the end |
| `read up to n bytes from s` | bytes | at most `n` bytes, at least one unless the stream ended (then none) |
| `read all of s` | bytes | everything up to the end |
| `flush s` | | sends what is buffered |
| `close s` | | closes it; letting the handle go does the same |
| `s is a terminal` | yes/no | for the standard streams: whether it is a terminal (colors) |

Standard output is buffered and flushed when the program ends, at `flush`,
and before a child process or `exit` runs. Standard error is not buffered.

```prom
flow colors_wanted, gives yes/no:
    finish with standard error is a terminal and environment variable "NO_COLOR" is missing
```

### 9.5. Time and randomness

| Written | Gives | Meaning |
|---|---|---|
| `time now` | integer | milliseconds since 1970-01-01 UTC |
| `clock now` | integer | nanoseconds on a clock that never goes back, from an arbitrary start: for measuring |
| `wait n` | | pauses this task for `n` milliseconds |
| `n milliseconds`, `n seconds`, `n minutes` | integer | durations, in milliseconds: `wait 2 seconds`, `waiting at most 30 seconds` |
| `n random bytes` | bytes | from the system's secure source |

`wait` is the word stability.md §4.3 reserved for "a flow that pauses ...
for a set time" and gets that meaning here (and `wait for`, §10.2 and
§12.3). A flow that uses time, randomness or anything of §8 to §13 is a
**system flow**: `prom check` says so beside AI flows and deterministic
ones (core.md §6.3).

Grammar:

```
<value1>   ::= ... | program arguments | program path | project folder
             | environment variable <value1> | environment variables
             | current folder | home folder | temporary folder | user cache folder
             | standard (input | output | error) | time now | clock now
             | read line from <value1> | read up to <value2> bytes from <value1>
             | read all of <value1>
<value3>   ::= ... | <value2> (milliseconds | seconds | minutes)
             | <value1> is a terminal
<stmt>     ::= ... | write <value> to <value> | flush <value> | close <value>
             | wait <value> | exit with code <value>
```

*As built (S6)*, where the design left a choice, was silent, or said two
things (typed.md §6.88 has the rest):

- **The entry flow** is `[program] main` of `prom.toml`, written as the
  module, `.` and the flow (`"/cli/main.main"`); anything else in
  `[program]`, or a `main` of another shape, is E0209. Without `[program]`,
  `prom run <file> --program` runs the flow `main` of the file. That the
  flow is there, takes no inputs and gives an integer is checked when it
  is run or built (exit code 2 otherwise), not by `prom check`.
- **`prom run <file> --program`** takes the program's arguments after
  `--` only (`--` without `--program` is refused, and so is `--program`
  with `--flow`, `--input`, a text or `--estimate`; exit code 2). It saves
  no trace and prints nothing of its own: what the program writes, then
  its exit code. A `stop` prints its message alone on standard error and
  exits with 1; a mistake of the program prints `error:` and the message,
  and exits with 1; so does an entry flow that gives a number outside 0 to
  255.
- **`prom build`** of a project with `[program]` and no `--flow` makes the
  program's executable: every argument is the program's (no `--help`,
  `--input` or `--no-trace` of its own), and it exits with the code the
  entry flow gives. With `--flow`, it builds one flow as before. The
  program it carries says which (`prom-program 6`).
- **`program arguments`** is empty outside a program (a plain `prom run`,
  a test, `prom serve`, the playground). **`program path`** is the running
  executable: `prom` itself under `prom run --program`.
- **`exit with code n`** ends the process only where a program runs (`prom
  run`, with or without `--program`, and executables): in a test, `prom
  serve`, the front end or the playground it is the run's error instead,
  so that it never ends a process that runs other things. A code outside 0
  to 255 is the run's error too. Standard output and error are flushed
  first; other threads are not waited for, nor is a trace saved.
- **The `environment` permission is effective** (§7.2): `environment
  variable n` and `environment variables` are E0420 when the project
  grants no variable, and `environment variable "X"` written out is E0420
  when no grant covers `X`; names are compared as written, in upper case
  on Windows. A name worked out while running that no grant covers fails
  with kind `refused` (it can be tried; `missing` is for a variable that
  is not set). `environment variables` holds only the granted variables
  that are set, by name, and is never tried. `--allow environment=NAME`
  grants a single file, `*` only at the end. In executables the grants
  of the `prom.toml` they carry hold.
- **The standard streams** are values of type `stream`, made each time
  `standard input` (`output`, `error`) is written, all of them reading or
  writing the process's own. The checker holds a name that holds one to
  the rules of streams of S5 (given away by `set b to s`, `close s`, ...,
  E0410 to E0412), which is stricter than §11.1's shared handles and can
  be loosened in S7. Standard output is Rust's, buffered by lines (not
  only flushed at the end): what the program writes and what `prom`
  prints come in the order they are written; `flush` and `close` flush it,
  and `close` leaves the stream open, as the process holds it. Writing to
  standard input, or reading from standard output or error, fails with
  kind `"not valid"`. `s is a terminal` is no for a file's stream.
- **`prom check`'s summary** shows `reads its arguments` (`program
  arguments`, `program path`), `reads the environment` and `uses standard
  streams` after `system`. An operation on a standard stream written out
  as such (`write v to standard output`) uses the standard streams; on a
  name that holds one it says what it says for any stream (`writes files`,
  `reads files`), since the checker does not follow which stream a name
  holds.
- **The playground** (§16.3) has no arguments, shows standard output and
  error in the output panel, before the result (`run_json` gives them in
  `output` too), and refuses with E0421 `standard input`, `program path`,
  `environment variable`, `environment variables`, `exit with code`, and
  stream operations on anything but `standard output` or `standard error`
  written out as such. `s is a terminal` is no there.
- **No word became a keyword**: `program`, `environment`, `standard` and
  `exit` are read as these phrases only when the words that follow are
  theirs.

---

## 10. Child processes

### 10.1. Running a program to its end

```
command has:                         # built in
    program: text                    "a name found on PATH, or a path"
    arguments: list of text, optional
    folder: text, optional           "the folder it runs in"
    environment: table of text, optional  "variables added to (or replacing) the inherited ones the project may read"
    input: bytes, optional           "written to its standard input, which is then closed"
    output_to: stream use, optional  # piped (the default), inherited, discarded
    errors_to: stream use, optional  # piped (the default), inherited, discarded

finished command has:                # built in
    exit_code: integer, optional     "missing when a signal ended it"
    output: bytes                    "what it wrote to standard output, when piped"
    errors: bytes                    "the same for standard error"
```

`stream use is one of: piped, inherited, discarded` is built in too.

```prom
# The link step of `prom build` (src/cli/build.rs).
flow link object as text and runtime as text and out as text, gives outcome:
    set cc to environment variable "CC" otherwise "cc"
    set linked to try run command:
        program: cc
        arguments: object, runtime, "-o", out
    when linked is failed:
        finish with outcome.failed { problem: problem of linked }
    when linked is done:
        set result to value of linked
        if exit_code of result is not 0:
            stop with "cc failed: " + (errors of result as text otherwise "")
        finish with outcome.done
```

- `run command c` runs the program to its end and gives a `finished
  command`. A program that ran and exited with 1 did not fail to run: the
  outcome is `done`, and the flow reads `exit_code`. The failures are not
  starting (`"not found"`, `"not allowed"`), the permission (`refused`) and
  the time limit.
- `, waiting at most d` ends the program (SIGKILL, `TerminateProcess`)
  after `d` milliseconds, with the failure kind `"timed out"`.
- `run command` followed by a value is the program form; `run command`
  alone, or followed by `with`, still runs a flow named `command`.
- The program is looked up on `PATH` (or the given path) and must match a
  `run` grant (§7): its name, or its resolved path.

### 10.2. Programs that keep running

```prom
set p to start command:
    program: provider
    arguments: ["ask"]
write request to input of p
close input of p
set reply to read all of output of p
set ended to wait for p
```

| Written | Gives | Meaning |
|---|---|---|
| `start command c` | process | starts it; every stream piped unless the command says otherwise |
| `input of p`, `output of p`, `errors of p` | stream | its pipes, lent to the operations of §9.4 |
| `wait for p` | finished command | waits for it to end (`, waiting at most d` for a limit); what is still in its pipes is read into `output` and `errors` |
| `end process p` | | ends it now |

A process is a handle (§11). When its last owner lets it go without `wait
for`, it is ended and waited for, so no program is left running unseen.

Grammar:

```
<value1> ::= ... | run command <value1> [, waiting at most <value2>]
           | start command <value1>
           | wait for <value1> [, waiting at most <value2>]
<stmt>   ::= ... | end process <value>
```

`run command` and `start command` also take a record block on the next
lines, like `finish with reply:` (core.md §4.5).

---

## 11. Handles

### 11.1. What a handle is

A value can be copied freely because nobody can change it. Some things
cannot be copied: there is one open file behind a stream, one running
program behind a process. Those are **handles**. Built-in handle types:

| Kind | Types | Rule |
|---|---|---|
| owned | stream (file, pipe, connection), process, task | one owner at a time; moved, never copied |
| shared | channel, shared cell, listener, the standard streams | may be held in many places and by many tasks; every operation on them is synchronized inside |

A record, list, table or choice that holds an owned handle is itself
**owned** (move-only), as in Rust a struct with a non-`Copy` field is not
`Copy`.

### 11.2. The rules the checker adds

The ownership pass (typed.md §4.6) already knows, for each read of a
register, whether it moves, copies or lends. For a value of an owned type it
must never copy, and the checker says so in the program's words:

1. **Given away once** (E0410). A handle is given away when it is stored
   (in a record, a list, a channel), given to a flow that takes it, sent, or
   used by `start run` (§12). Any read of the same name after that, on some
   path, is an error: `the process p was given to run watch on line 12; it
   can't be used after that`. Reading a field of it, or giving it to an
   operation (`write v to s`, `wait for p`), only lends it.
2. **Never two at once** (E0411): no `set b to a` that keeps both (it moves:
   `a` is gone after), no `[s, s]`, no handle in a value that is compared,
   written `as text`, given to `ask`, written in a test, given as JSON input
   (`--input`), or sent to `prom serve`'s callers.
3. **Not moved inside a loop from outside it** (E0412): `for each x in l:`
   with `send h to c` where `h` was made before the loop would give it away
   twice.
4. **Let go deterministically.** An owned handle is dropped where its last
   owner stops holding it (Perceus' precise drops, typed.md §4.3), which
   closes the file, ends the process, waits for the task. There is no
   finalizer and no garbage collector to wait for.

Inputs of a flow are borrowed unless the flow gives them away (typed.md
§4.2); for a handle input, a flow that gives it away **takes** it, and the
caller's name is gone after the `run`, the same rule as above.

*As built (S7)*, where the design left a choice, was silent, or said two
things (typed.md §6.90 has the rest):

- **Phrases.** `run command c`, `run command c, waiting at most n`, `start
  command c`, `wait for p`, `wait for p, waiting at most n` and `end
  process p` (a statement) are built-ins named by their words, like those
  of S4 to S6; `try` goes before the first five. `run command` and `start
  command` take a value, or a record block on the next lines (`run
  command:` and the fields, a list's items without brackets); `run command
  c with input: data` runs a copy of `c` with those fields, to the end of
  the line. `run command` not followed by a value (`run command with x:
  1`) still runs a flow named `command`, and `wait`, a keyword, is this
  phrase only before `for`. The block form takes no `, waiting at most`:
  name the command first.
- **Time limits** are integer milliseconds (`, waiting at most 500`):
  durations (`2 seconds`, §9.3's units) wait for S8. On `run command` the
  limit ends the program and fails with kind `"timed out"`; on `wait for`
  it does the same (the process is ended, not left running), so that a
  `try wait for p, waiting at most n` that failed leaves nothing behind.
- **The program** is found by prom, not by the system: a name without `/`
  or `\` on `PATH` (on Windows with each extension of `PATHEXT` when it
  has none), a path from the project root; the program found is what runs,
  and no shell is ever used. Not found, or not a program, fails with kind
  `"not found"` or `"not allowed"` before anything runs.
- **The `run` permission is effective** (§7.2). Running anything is E0420
  when the project grants no program; a name written out (a text in the
  command's `program` field, in the record written out at the call) is
  E0420 when no grant has that name. A grant without `/` is a name and
  matches only a program written as that name (on Windows without case,
  and without `.exe`); a grant with `/` is a path from the project root and
  matches the program found at it; `"*"` grants every program. A path, and
  a program worked out while running, are checked when they run, and fail
  with kind `refused`. `--allow run=git` grants a single file. `prom
  check`'s summary says `runs programs` (not the program's name: the
  checker does not follow names worked out while running).
- **The environment** of the child is prom's own, whole, with the
  command's `environment` added or replacing: §10.1's "the inherited ones
  the project may read" would leave out `PATH`, `HOME` and, on Windows,
  `SYSTEMROOT`, without which most programs do not start. What the child
  can read is the child's business; the `environment` permission guards
  what the prom program reads. A name that is empty or holds `=` fails
  with kind `"not valid"`.
- **The folder** a child runs in is the project root (an executable's:
  the folder it was started in), or the command's `folder`, relative to
  the project root; no permission is needed for it, since the program run
  is granted. A folder that is not there fails with kind `"not found"`.
- **Standard input.** `run command` writes `input` to it and closes it;
  without `input` the child gets an empty, closed standard input (not
  prom's, so that it never waits on the terminal). `start command` always
  gives a pipe, `input of p`; `output_to` and `errors_to` are `"piped"`
  by default (a choice written as its text). Standard output is flushed
  before a child starts, so what each writes comes in order.
- **Processes.** `input of p`, `output of p` and `errors of p` are streams
  (§8.5) that lend the process's pipes; one that is not piped is a closed
  stream. `wait for p` closes `input of p`, reads what is still in the
  other two into `output` and `errors` (what was read before is not
  there), and gives the `finished command`; waiting for a process again
  gives its exit code again, with empty output. `end process p` lends `p`,
  never fails (a program that already ended is left alone), and a `wait
  for p` after it gives the exit code the system gave (`missing` on Unix,
  killed by a signal). The last owner of a process or of one of its pipes
  letting go of it ends the process and waits for it.
- **Handles everywhere** (§11.2): a record, list or table whose type holds
  a stream or a process, through other records too, is owned. `set b to
  a`, putting it in a list or record, `add` and `finish with` give it
  away; so does taking a handle out of one of its fields (`set l to log of
  j`, `set o to output of p`): the whole record is gone, as a field cannot
  be taken out of it alone. Reading a field, or giving it to an operation
  (`write x to log of j`, `close input of p`), lends it. Comparing owned
  values is E0411; E0412 holds for them too. Messages name what was given
  away by its type (`the job j`, `the list l`, `the process p`).
- **Flows that take a handle** are found by the checker: an input that the
  flow's body gives away (`set`, a list or record, `close`, `end process`
  does not, giving it to a flow that takes it), through other flows until
  nothing changes. Giving a name to such a flow with `run` gives it away;
  giving it to a flow that only lends it does not. A flow input is never
  E0410 for being given away any more: S5's "a flow lent a stream cannot
  give it away" became "the flow takes it".
- **The standard streams are shared** (S6 left them to S7): a name whose
  every `set` is a standard stream written out (`set out to standard
  output`) is never given away, so `set b to out` keeps both. A name that
  may hold a file's stream as well is held to the rules of streams.
- **Executables** run programs with the grants of the `prom.toml` they
  carry. **The playground** refuses every phrase of §10 with E0421
  (`the playground cannot run other programs`).

---

## 12. Tasks, channels and shared cells

### 12.1. What exists

`together` (core.md §5.9) runs a few `ask` and `set` lines at the same time
and waits for all: deterministic, no shared state, no queues. It stays. A
server, a pool of workers, a reader thread for the language server need
more: work that starts and ends at different times and talks while it runs.
prom takes Go's model, tasks and channels, with the guarantees of §12.4.

### 12.2. Channels

```prom
set jobs to channel of text, holding 64
set results to channel of checked
```

| Written | Gives | Meaning |
|---|---|---|
| `channel of X` | channel | a queue of values of type `X`, without limit |
| `channel of X, holding n` | channel | at most `n` values waiting; `send` waits for room |
| `send v to c` | | puts `v` at the end; on a closed channel, the run stops (or `try send`, failure `"closed"`) |
| `receive from c` | X, optional | the next value, waiting for one; `missing` once the channel is closed and empty |
| `receive from c, waiting at most d` | X, optional | the same, `missing` after `d` milliseconds too; `try receive ...` tells the two apart (`"timed out"`, `"closed"`) |
| `for each v in c:` | | receives until the channel is closed and empty |
| `close c` | | no more sends; what is waiting can still be received |

A channel is a shared handle: every task may hold it. Values sent are
values: the receiver gets the same immutable value, shared, not copied
(typed.md §4.5 marks it shared, its count atomic). An owned handle sent is
moved (§11.2).

### 12.3. Tasks

```prom
checked has:
    path: text
    problems: list of text

flow check_all files as list of text and workers as integer, gives list of checked:
    set jobs to channel of text, holding 64
    set results to channel of checked
    for each n from 1 to workers:
        start run check_worker with jobs: jobs, results: results
    for each f in files:
        send f to jobs
    close jobs
    set found to an empty list
    for each n from 1 to count of files:
        set r to receive from results
        if r is not missing:
            add r to found
    finish with found sorted by path

flow check_worker jobs as channel of text and results as channel of checked:
    for each path in jobs:
        set c to run check_file with path: path
        send c to results
```

| Written | Gives | Meaning |
|---|---|---|
| `start run f with ...` | task of X | runs the flow `f` on another thread, with the inputs given as for `run` (core.md §5.6); `X` is what `f` gives |
| `start run f with ...` on a line of its own | | the same; the task belongs to the flow that started it |
| `wait for t` | X | waits for the task and takes its result. If its flow stopped, this run stops with the same message |
| `try wait for t` | outcome of X | the result, or the task's `stop` message as a failure (kind `other`) |

- **No task outlives its starter.** A task started on a line of its own is
  waited for before the flow that started it finishes (any way it finishes);
  if one stopped, the flow stops with its message after all have ended. A
  task kept in a name is waited for where its last owner lets it go (§11.2,
  rule 4). There are no detached tasks (§18 Q9): every task's end is in
  the structure of the program, as `together`'s is.
- A task sees only its inputs. There is nothing else it could see: prom has
  no global variables and no closures.
- Tasks need `tasks = true` in `[permissions]` (§7).
- **Deadlock.** When every task of the program waits on a channel or a
  task, and none can go on, the run stops: `every task is waiting: ...`,
  naming each and its line. Go does the same.

### 12.4. Why there are no data races

A data race is two threads touching the same memory at the same time, one of
them writing. In prom:

1. **Values are never written while shared.** A value is changed in place
   only when it is held once (typed.md §4.4); held once means one name in
   one flow, so one thread. Values given to a task or sent on a channel are
   marked shared first (their counts become atomic, typed.md §4.5): a later
   `add` on such a value finds it held twice and copies.
2. **Variables belong to one flow run.** A task gets values, never a
   variable of its starter: there are no references.
3. **Owned handles have one owner** (§11.2), so one thread uses them.
4. **Shared handles synchronize inside** (channels, cells, listeners, the
   standard streams): each operation is atomic.
5. **`unsafe` code** (§14) is outside these rules, and is confined to the
   modules `prom.toml` lists.

So the checker needs no notion of `Send` or `Sync`: every prom value is safe
to share because none can be changed behind another's back. What it checks
is the handle rules of §11.2 and the `change` rules below.

### 12.5. Shared cells

Most sharing is done by sending values. A counter, a memo table or a cache
index shared by workers is a **shared cell**:

```prom
set seen to shared table of integer
...
change seen as t:
    set t[path] to (t[path] otherwise 0) + 1
...
set counts to snapshot of seen
```

| Written | Gives | Meaning |
|---|---|---|
| `shared v` | shared cell of X | a cell holding the value `v` (of type `X`) |
| `change c as x:` | | one task at a time: `x` holds the cell's value, the block may `set`, `add` to and `remove` from it (in place: the cell holds it once), and the cell holds what `x` holds when the block ends |
| `snapshot of c` | X | the value now; immutable, and shared, so it costs a count |

Rules of a `change` block (E0415), which make it impossible to deadlock on
cells or to block other tasks for long: inside it, and in the flows it
runs, there is no `change` of a cell, no `send`, `receive`, `wait`, `wait
for`, `hold lock`, no system operation that can wait (files, processes,
sockets) and no `ask`. The checker finds them as it finds permissions (§7).

`together` may be built on the same threads, and stays deterministic: its
branches neither share cells nor channels (E0301 already).

*As built (S8)*, where the design left a choice, was silent, or said two
things (typed.md §6.92 has the rest):

- **Phrases.** `channel of X`, `channel of X, holding n`, `send v to c`,
  `receive from c`, `receive from c, waiting at most n`, `start run f with
  ...`, `shared v`, `snapshot of c` and `change c as x:` are built-ins
  named by their words, like those of S4 to S7; `wait for t` and `close c`
  are S7's, on a task and a channel too. `start` is special only before
  `run` and a flow's name, `shared` only before a value (`shared` alone is
  a name, `shared of x` a field), `channel` only before `of`, and `change`
  only at the start of a line followed by a value and `as`. `try` goes
  before `send`, `receive from c, waiting at most n` and `wait for t`.
  `holding n` takes 1 or more; another number stops the run.
- **Time limits** stay integer milliseconds, as S7's are: nothing in §12
  needs durations, which still wait for the steps that need them.
- **`receive`** gives `missing` once the channel is closed and empty;
  `try receive from c, waiting at most n` gives an outcome of the value's
  type, whose failure has the kind `"timed out"` or `"closed"` (both were
  kinds already). `missing` is not sent: `send` takes a value of the
  channel's item type, not an optional one (E0250), so that `receive`
  never gives it for a value.
- **What crosses** to another task (what is sent, the inputs of `start
  run`, what a task gives, what a cell holds) is marked shared on the way
  (typed.md §4.5). A handle given to `start run` is given away (§11.2):
  written after `with`, or passed by its own name. A task is an owned
  handle; a channel and a cell are shared ones. A task let go without
  `wait for` is waited for there (§11.2, rule 4), and what it gave, or
  the message it stopped with, is not looked at: keep a task to wait for
  it, or start it on a line of its own.
- **Tasks started on lines of their own** belong to the flow that started
  them: it makes their group as it starts, and waits for all of them as
  it finishes, any way it finishes: after the value of `finish with` is
  worked out (as Go's deferred `wg.Wait()` runs after the `return` value
  is), so `finish with snapshot of c` reads the cell before they end; run
  them from a flow of their own to read it after. When one of them
  stopped, the flow stops with the message of the first one started that
  stopped, once all have ended. A flow that stops waits for its tasks
  too, then stops as it would have.
- **A `change` block takes the value out** of the cell, so that `x` holds
  it once and `set`, `add` and `remove` change it in place (§12.5), and
  puts back what `x` holds when the block ends, `finish` inside it
  included. While a block holds the cell, `snapshot of` it from another
  task waits for the block to end (short: E0415); from the block's own
  task, it stops the run (`use the name the block gives`), as `change` on
  the same cell does. A task that stops inside the block leaves the cell
  empty: whatever reads it after stops with `a task stopped inside a
  change block, ...` (Rust's poisoned mutex, without the way past it).
- **E0415** is found as permissions are (§7): what the block does itself,
  reported at `change`, and the flows it runs, at any depth. What waits:
  `send`, `receive` (and `for each` over a channel), `wait for` a task,
  `change`, `start run` (a task it starts could wait for the same cell),
  `hold lock`, reading or writing files, running programs, the standard
  streams, and `ask`.
- **Deadlock.** The run counts its threads that are not waiting (the
  program's own one, and each task's); waits that count are on a channel
  (`receive`, `for each`, `send` waiting for room), on a task (`wait
  for`, letting go of a task, a flow waiting for its tasks as it
  finishes) and the end of the run (the program waiting for tasks still
  running). Waits with a time limit, on a cell, a file lock, a process or
  standard input do not count: each can end without another task. When
  every thread waits in one that counts, the run stops with an error
  (not a `stop`: `try` does not catch it): `every task is waiting, and
  none can go on:` and each wait, sorted, `; ` between them, like ``
  `check_worker` (line 41) waits to receive from a channel``, `` `main`
  (line 12) waits for the task of `check_worker` `` or `the program,
  letting go of a task, waits for the task of `f``.
- **Permissions.** `start run`, `channel of` and `shared` need `tasks =
  true` (`--allow tasks` for a file without `prom.toml`), E0420 without;
  the other phrases need nothing more, since what they work on comes from
  one of these. `prom check`'s summary says `runs tasks`.
- **Threads.** Each running task has a thread of its own from a pool
  (kept for the next task when its work is done; up to 64 kept idle),
  with the large stack the program runs on (`STACK_BYTES`). `together`'s
  branches run on the same pool, each with a deadlock watch of its own
  (its branches share no channel, E0301).
- **The playground** refuses every phrase of §12, and `wait for` and
  `close` on a task or channel, with E0421; one reached anyway fails with
  the kind `"not available"`.

Grammar:

```
<value1> ::= ... | channel of <type> [, holding <value2>]
           | receive from <value1> [, waiting at most <value2>]
           | start run <flow-call> | wait for <value1>
           | shared <value1> | snapshot of <value1>
<stmt>   ::= ... | send <value> to <value> | close <value>
           | start run <flow-call>
           | change <value1> as <name> :
<type>   ::= ... | channel of <type> | task of <type> | shared cell of <type>
           | stream | process | listener
```

`start` (505 uses as a name in the repository: fields and variables) is
special only when `run` follows it.

---

## 13. Sockets

`prom serve` is the only network user in `src/` (providers do HTTPS in
their own programs). It needs TCP and nothing above it from the system;
HTTP/1.1 is parsing and writing bytes, which is prom code.

| Written | Gives | Meaning |
|---|---|---|
| `listen on a` | listener | binds the address `a` (`"127.0.0.1:8080"`, port `0` for any) |
| `local address of l` | text | where it listens: the port the system chose |
| `accept from l` | stream | the next connection, waiting for one (`, waiting at most d`) |
| `connect to a` | stream | a connection to `"host:port"` (`, waiting at most d`) |
| `close writing of s` | | no more writes (TCP `shutdown(Write)`); reads go on |
| `s, waiting at most d` after any read or write of §9.4 | | the read or write fails with `"timed out"` after `d` |

A listener is a shared handle: a pool of workers each accepting from the
same one is how `prom serve` works today (`Arc<TcpListener>`).

```prom
flow serve address as text and workers as integer:
    set l to listen on address
    write "listening on http://" + local address of l + "\n" to standard output
    flush standard output
    for each n from 1 to workers:
        start run worker with l: l

flow worker l as listener:
    for each conn in l:                        # accepts until the listener is closed
        run http.answer with conn: conn        # takes the connection, closes it
```

`for each c in l:` on a listener accepts connections until the listener is
closed, as `for each` on a channel receives until it is closed. A server's
loop is written this way, not with `repeat while yes`, which stops after
`max_repeat` rounds (core.md §5.11). A connection that fails while it is
accepted (the client went away) is skipped.

Permissions: `network = ["listen 127.0.0.1"]` for `listen on`, `connect
host:port` for `connect to` (§7). TLS is not part of the system layer
(§18 Q12). UDP, DNS records and Unix sockets are left out until something
needs them.

Grammar:

```
<value1> ::= ... | listen on <value1> | local address of <value1>
           | accept from <value1> [, waiting at most <value2>]
           | connect to <value1> [, waiting at most <value2>]
<stmt>   ::= ... | close writing of <value>
```

*As built (S9)*, where the design left a choice, was silent, or said two
things (typed.md §6.94 has the rest):

- **Phrases.** `listen on a`, `local address of l`, `accept from l`,
  `accept from l, waiting at most n`, `connect to a`, `connect to a,
  waiting at most n` and `close writing of s` (a statement) are built-ins
  named by their words, like those of S4 to S8; `try` goes before each
  but `local address of`. `listen on` and `connect to` take a value of
  level 2 (`connect to host + ":" + port as text`), the others one of
  level 1. `, waiting at most n` goes after `read line from s`, `read all
  of s`, `read up to n bytes from s` and `write v to s`, and is a call
  of its own (`read line from, waiting at most`). `listen`, `connect`,
  `accept` and `local` are special only where the rest of a phrase
  follows: `listen on` (with `on`), `connect to`, `accept from`, `local
  address of`; each is a name anywhere else.
- **Time limits** are integer milliseconds, as S7's and S8's are, and
  each is the longest one wait may take: on a read or a write, each time
  the system is waited for (a line that arrives a byte a second is never
  late), not the whole phrase; on `accept from` and `connect to`, the
  whole phrase. A limit is only for a connection: on a file or a
  standard stream the phrase fails with kind `"not valid"` (`a time
  limit is only for a connection's reads and writes`), as does `close
  writing of` a stream that is not a connection. A read that timed out
  fails with kind `"timed out"`, and what it had read of a line, or of
  all, is lost; `read up to n bytes` reads nothing then.
- **Failures** have kinds that are the same on every system: `"timed
  out"`, `"refused"` (the connection was refused, or the address is not
  granted), `"closed"` (reset, broken, or the listener closed),
  `"already exists"` (the address is in use), `"not valid"` (an address
  that is not one, or not of this computer), `"not found"` (the host
  cannot be reached), `"not allowed"`, `"not available"`, and `"other"`
  with the system's words; the problem's `path` is the address, and
  `code` the system's error number.
- **A connection** is a stream (§9.4, an owned handle): `close c` ends
  it, and so does its last owner letting go of it. It reads through a
  buffer of 64 KiB, which the operations of §9.4 share. A stream's path
  is the address it was connected to, or the one it came from.
- **A listener** is a shared handle. `close l` makes every task waiting
  in `accept from l` (or `for each c in l`) give up: an accept after it
  fails with kind `"closed"`, and `for each` ends. A connection that
  arrives after `close l` waits in the system's queue until the listener
  is let go of by its last holder, when the socket closes. `for each c in
  l` skips a connection that fails as it is accepted, after 100 ms, as
  `prom serve` did. Tasks waiting to accept from the same listener take
  turns: one waits for the socket and the others for it, so that a
  connection wakes one task (§13's pool of workers, without a thundering
  herd); one waiting with a limit waits for the socket beside it. On
  Windows, which has no `poll` here, a waiting accept asks again every
  2 ms; everything else is the same.
- **The `network` permission is effective** (§7.2). `listen <address>`
  and `connect <address>`, where the address is a host and, if a port is
  given, that port only (`listen 127.0.0.1` grants every port of
  127.0.0.1); `*` is any host. The host is compared as written, in lower
  case and without brackets, never resolved: `localhost` and `127.0.0.1`
  are two grants. An address written out is checked by the checker
  (E0420 at its line, with the line to add); one worked out while running
  is checked when the phrase runs, and fails with kind `"refused"`.
  `--allow "network=listen 127.0.0.1"` grants a single file. `prom
  check`'s summary says `uses the network`, which counts as waiting for
  E0415.
- **Executables** listen and connect with the grants of the `prom.toml`
  they carry. **The playground** refuses every phrase of §13 with E0421
  (`the playground has no network`); one reached anyway fails with kind
  `"not available"`.
- **`prom serve`** is written in prom (`selfhost/serve.prom`): it listens,
  accepts on a pool of tasks, reads and checks each request, routes it,
  and writes each reply and log line, byte for byte as the Rust server
  did. What a request runs stays with the host: the options, the project
  and the body of `GET /`; a run (with its deadline for questions and its
  trace) or a trace read, which a worker asks for on a channel and a pool
  of the host's threads answers. The selfhost project grants itself
  `network = ["listen *"]` and `tasks`; LSP framing moved to a step of its
  own (PROM-186): it reads standard input, not a socket, and is a loop of
  the same shape as `prom serve`'s, better done once this one is in.
- **Channels** (S8): a send now wakes a receive that waits with a time
  limit. Before, only one waiting without a limit was woken, and one with
  a limit waited for all of it.

---

## 14. `unsafe`: raw memory and foreign calls

### 14.1. Who needs it

Only the runtime: the allocator (`typed/mem.rs`, with `mmap`, `madvise` and
`mach_vm_remap`), reference counts (`value/count.rs`), text storage
(`value/text.rs`), frames (`NStack`), and the kernel functions native code
calls (`k_*`). Everything else in this document is enough for the rest of
prom. So `unsafe` is designed for that one job, and kept out of everything
else.

### 14.2. Where it may appear

```toml
[permissions]
unsafe = ["/kernel", "/kernel/memory"]
```

- Only modules listed in `unsafe` (by module path; a trailing `/*` for a
  folder) may contain `unsafe:` blocks, `foreign` flows and `exported`
  flows (E0430). The list is read from the **root** project's `prom.toml`
  only: a module from elsewhere (a future package) cannot grant itself
  `unsafe`.
- Inside such a module, raw operations are allowed only inside an `unsafe:`
  block (E0431). Flows of the module outside those blocks are ordinary
  prom, checked as usual.
- The types of §14.3 cannot appear in the inputs or result of a flow that a
  module outside the list can run (E0432). An unsafe module offers **safe
  flows** with ordinary types; their author promises that no input can make
  them misbehave, which is Rust's `unsafe` contract.
- An unsafe module has no `ask` and no tests with `pretend` (E0433): it is
  runtime code.

### 14.3. What is allowed inside `unsafe:`

**Machine types**, for memory and the C calling convention:
`signed 8 bit` to `signed 64 bit`, `unsigned 8 bit` to `unsigned 64 bit`,
`float 32 bit`, `float 64 bit` and `address`. In prom code they are held as
`integer` (and `number` for floats); the type says the width when stored or
passed to C.

**Memory records**, laid out as C lays out a struct:

```prom
block head has, in memory:
    count: signed 64 bit
    size: unsigned 32 bit
    kind: unsigned 8 bit
```

`memory size of block head` is its size in bytes (16 here).

**Operations** (only inside `unsafe:`):

| Written | Gives | Meaning |
|---|---|---|
| `allocate n bytes aligned to a` | address | `n` bytes, zeroed; the run stops when there is no memory |
| `free a` | | gives memory from `allocate` back |
| `<int-kind> at address a` | integer | the value at `a`, in the machine's order (no `endian` here) |
| `set <int-kind> at address a to n` | | stores it |
| `block head at address a` | block head | the memory record at `a`, copied out |
| `set block head at address a to r` | | stored |
| `copy n bytes from address a to address b` | | `memmove` |
| `address of v` | address | where the bytes of `v` (text or bytes) start; `v` is kept alive, and not changed, until the end of the `unsafe:` block (the ownership pass extends its life) |
| `bytes at address a, n of them` | bytes | `n` bytes copied into a new value |
| `atomically add n to <int-kind> at address a` | integer | the old value; also `atomically swap` and `atomically exchange a from x to y` (compare and swap, gives yes/no) |
| `fence` | | a full memory fence |
| `..., relaxed`, `..., acquire`, `..., release`, `..., acquire and release` after an atomic or `fence` | | the order it is made in, as C's and Rust's memory orders; none written is sequentially consistent (a fence is never `relaxed`) |
| `run f with ...` where `f` is a `foreign` flow | as declared | a call to C |

Arithmetic on addresses is `integer` arithmetic (`a + 8`): an address is a
number of bytes.

**Foreign flows** declare a C function, in the style of a flow header:

```prom
foreign flow c_mmap at as address and length as unsigned 64 bit and protect as signed 32 bit and flags as signed 32 bit and fd as signed 32 bit and offset as signed 64 bit, gives address, named "mmap"
foreign flow c_write fd as signed 32 bit and data as address and length as unsigned 64 bit, gives signed 64 bit, named "write"
```

They are run with `run`, inside `unsafe:` only (E0431). The library is the
C library unless `, from "name"` says otherwise; `prom build` links it.

**Exported flows** are the other way round: a flow C (or generated code)
calls by name, with machine types only.

```prom
flow k_text_eq a as address and b as address, gives signed 64 bit, exported as "k_text_eq":
    unsafe:
        ...
```

### 14.4. How the kernel is written with it

```prom
# /kernel/memory: one more holder of a counted block (src/value/count.rs).
# A count above 0: one thread, changed plainly. Below 0: shared, changed
# atomically. 0: immortal.
flow retain block as address:
    unsafe:
        set count to signed 64 bit at address block
        if count is more than 0:
            set signed 64 bit at address block to count + 1
        else if count is less than 0:
            set old to atomically add -1 to signed 64 bit at address block
```

- **The allocator** (`typed/mem.rs`: size classes up to 64 words in 256 KB
  chunks, a per-thread spare block, large blocks mapped with room after
  them) becomes `/kernel/memory`, with `mmap`, `munmap`, `madvise` and
  `mach_vm_remap` as foreign flows. Per-thread state is a memory record
  reached from the frame context, which is how native code reaches the
  arena today (`Arena`).
- **The kernel functions** (`k_split`, `k_concat`, `k_table_get`, ...)
  become exported flows in `/kernel`, compiled ahead of time and linked into
  `prom` as the selfhost programs are (typed.md §6.50). Generated code
  calls them through the same table at `ctx + CTX_KERNEL` it uses now, so
  code generation does not change when a function moves from Rust to prom.
  Each one moves alone and is compared byte for byte with the Rust it
  replaces (§17).
- **Messages** (`says.rs`) and the built-ins on text (`text_fn.rs`) need no
  `unsafe` at all: they are ordinary prom, run from the kernel.
- **Bootstrap.** The kernel in prom is compiled by prom. As for the
  selfhost programs (typed.md §6.57), a seed (its code compiled by the
  previous release) builds the next one; the Rust kernel stays until the
  prom one has replaced every function and passed the comparisons, then is
  deleted.

### 14.5. What `unsafe` does not change

Permissions (§7) apply to safe flows; foreign calls are not checked against
them, which is why an unsafe module must be listed by the root project. The
handle rules (§11) and data-race rules (§12.4) hold for the ordinary code of
an unsafe module; inside the block, as in Rust, the author answers for them.

Grammar:

```
<decl>   ::= ... | <name> has, in memory : <fields>
           | foreign flow <name> [<input> {and <input>}] [, gives <type>],
                 named <text> [, from <text>]
<flow>   ::= flow <name> ... [, exported as <text>] :
<stmt>   ::= ... | unsafe : <block>
           | set <int-kind> at address <value> to <value>
           | set <name> at address <value> to <value>
           | free <value> | fence [, <order>]
           | copy <value2> bytes from address <value> to address <value>
<value1> ::= ... | allocate <value2> bytes aligned to <value2>
           | <int-kind> at address <value2> | <name> at address <value2>
           | address of <value1> | bytes at address <value2>, <value2> of them
           | atomically (add <value2> to | swap <value2> into) <int-kind> at address <value2> [, <order>]
           | atomically exchange <int-kind> at address <value2> from <value2> to <value2> [, <order>]
           | memory size of <name>
<order>  ::= relaxed | acquire | release | acquire and release
```

*As built (S10)*, where the design left a choice, was silent, or said two
things (typed.md §6.95 has the rest):

- **Phrases.** Each form of §14.3 is a built-in named by its words, as
  those of S4 to S9 are (spec/ast.md says how each is written down): no
  new node. `unsafe:` is an `if` on the call `unsafe`; a `foreign flow`
  is a flow whose body is the call `foreign` on its signature and inputs;
  `, exported as "k"` is a first line `exported as "k"`; `, in memory` is
  read from the tokens. Each word stays a name wherever the rest of its
  phrase does not follow (`free`, `fence`, `address`, `memory`).
- **Names.** A record's name is one word, as everywhere else in prom: the
  example's `block head` is written `head` (`head has, in memory:`,
  `memory size of head`, `head at address a`). `memory size of` names a
  memory record of the same module; `<record> at address` may name one of
  another module (`k.head`) where its type is the call's.
- **Machine types** are `integer` (a float `number`) to the checker, as
  §14.3 says, so a value of one is used as any integer is; the kind
  matters only where a value is stored, loaded or passed to C. `address`
  is a signed 64-bit integer. No order (`little endian`) is written: raw
  memory is in the machine's order. An integer stored as a kind it does
  not fit fails, as with `bytes` (§5); an `unsigned 64 bit` above the
  largest integer read back fails too.
- **The checks.** E0430 at `unsafe:`, `foreign` and `exported as` in a
  module the root project does not list (`/x/*` lists a folder). E0431 at
  every raw operation, `address of` and the run of a foreign flow outside
  an `unsafe:` block (a flow run from inside one is not inside it). E0432
  at a machine type or a memory record written in a module the list does
  not have, and at the run of a flow with one in its inputs or result
  from such a module. E0433 at `ask` and at a test with `pretend` in a
  listed module. E0250 for a field of a memory record, an input or the
  result of a foreign or exported flow that is not a machine type, for
  `<record> at address` of a record not in memory, and for `address of`
  anything but a name (of a text or bytes). The playground says E0421 for
  all of it, machine types included, and nothing else.
- **`address of v`** is where the bytes of a text or bytes start, and `v`
  is held to the end of the `unsafe:` block (lowering puts a use of it
  there, `Raw::Keep`, so the ownership pass keeps it alive). That it is
  not changed in the block is the author's to keep, as in Rust.
- **Memory.** `allocate` gives zeroed memory, aligned to a power of two
  from 1 to 4096 (another alignment fails, as do fewer than 0 bytes and
  more than there is); `free` takes only what `allocate` gave. The
  atomics take an address aligned to their width (else they fail) and are
  sequentially consistent, as `fence` is. `copy` is `memmove`.
- **Foreign flows** call the C function named, found once per process in
  the C library and the program (`dlsym`), or in the library `, from`
  names (`dlopen`). Up to six inputs, all integers and addresses: a float
  in or out, or more inputs, fails when run ("not available yet"), and so
  does any foreign call on Windows and in a statically linked prom (the
  musl builds for Linux, which have no dynamic linker to find a function
  by name); the checker accepts them. An
  executable made by `prom build` finds them the same way.
- **Both engines run it all** through one Rust function each
  (`runtime::raw`): the typed VM calls it, native code calls it through
  the kernel (one call an operation), and a flow run with every value
  `dyn` calls it by name. lower.prom lowers each form to one kernel
  function (`KFn::Raw`, spec/tir-codec.md §7.4).
- **Exported flows** are compiled a second time, apart, as C functions
  (`tnative::bare`): only the selfhost programs' (linked into prom), only
  flows of integers and yes/no whose lines are arithmetic, comparisons,
  branches, loops over a range and the loads and stores of integer kinds;
  what would fail in a run traps there. One that cannot be is left out,
  and what it replaces stays Rust. In any other project an exported flow
  is an ordinary flow: `prom build` exports no symbol yet.
- **`k_text_eq`** is the first: `selfhost/kernel.prom` (a module of the
  selfhost project, which lists it under `unsafe`) compares two texts as
  `Text::same` does, reading their 24 bytes, and the kernel's table holds
  its code in place of the Rust function's whenever it is linked
  (`PROM_KERNEL=rust` puts the Rust one back). The two give the same for
  every pair of texts a test makes (in place, views, long, constants);
  the prom one compares 16 bytes a step, then 8, then the last 8, and is faster
  (typed.md §6.95). It was added in two steps: the seed was refreshed
  with the parser that reads `unsafe`, then the file was added.

*As built (S11)*, one part per PR (typed.md §6.99 on has the rest):

- **Part 1 (PROM-196): the text kernels.** `k_text_test` (`starts with`,
  `ends with`, `contains`), `k_text_of_int` (`text of` an integer) and
  `k_integer_of` (an integer read from a text) join `k_text_eq` in
  `selfhost/kernel.prom`. The kernel is built from the seed as the
  selfhost programs are (the seed compiles kernel.prom, `bare.rs`
  compiles its exported flows, `build.rs` links them into prom), so no
  new bootstrap step is needed: the seed that builds the front end builds
  the kernel.
- **Both engines.** A kernel function in prom is found once per process
  (`runtime::kfns`): the exported code when prom has it, the Rust function
  otherwise (`PROM_KERNEL=rust`, a build without native code, the
  playground, and executables, whose runtime library has no selfhost
  code). Native code reaches it through the kernel's table, the VM and
  the value layer (`typed::mem`'s comparison) through the same pointer:
  the VM no longer keeps its own Rust copy. A flow run with every value
  `dyn` still reads texts in Rust until `text_fn.rs` moves.
- **Kernel code calls.** A run of another flow in kernel code is put in
  place (Cranelift's inliner) up to 256 instructions, else a direct call.
  A run of a `foreign` flow is a direct call to a stub of 8 bytes that
  `build.rs` writes after the linked code (`b _name` on arm64, `jmp name`
  on x86_64), so the system linker finds the function; where the
  selfhost code is linked for another machine, a flow with a foreign call
  is not exported and stays Rust. The C functions kernel.prom calls are
  prom's own, named `prom_kernel_*` (what prom cannot do yet, below).
- **What stays Rust, and why.** Three paths call Rust from the prom
  kernel: `contains` on a text longer than 32 bytes (`str::contains`
  looks 16 bytes at a time with vector instructions, which prom has not;
  PROM-197), `text of` an integer of 15 digits or more and reading an
  integer with `_` or of 19 digits or more (they make a text of their
  own bytes, or read as `number_of` does: both need the allocator,
  S12). The Rust functions themselves stay for the builds that have no
  prom kernel (above) until those builds compile kernel.prom too (C2 and
  PROM-198).
- **Part 2 (PROM-196): texts joined.** `k_concat` and `k_concat_take`
  move: a result of 14 bytes or fewer is made in the value by prom, a
  longer one (a shared string to make) is Rust's, called from them. Two
  stay Rust, measured and left: `k_part_text` (prom is faster on a text
  all ASCII, but where it hands a text with accents to Rust, which finds
  characters through the string's index, the call costs more than it
  saves: that index is memory of S12), and `k_text_drop` (giving back a
  shared string is an atomic count, and prom's atomics are all
  sequentially consistent, slower than the orderings `value::count`
  uses: PROM-199).
- **Comparisons are exact** in kernel code: an integer compared with an
  integer is compared as 64-bit integers, where the language compares
  integers above 2^53 as numbers (typed.md §6.17). Kernel code works on
  addresses and words, where the difference matters.
- `PROM_BARE_WHY=1` when prom is built says why a flow of kernel.prom
  cannot be kernel code; `PROM_BARE_DISASM=1` prints the code made.

*As built (S12)*, one part per PR (typed.md §6.101 on has the rest):

- **Orders of atomics (PROM-199).** An atomic or a fence may be followed
  by its order after a comma: `atomically add 1 to signed 64 bit at
  address c, release`, `fence, acquire`. The words are read as part of
  the phrase only where an order word follows the comma and no `:` follows
  it, so `run f with a: x, b: y` and lists read as before (a list item
  named `relaxed` after an atomic is written in brackets). The built-in's
  name ends with the order (`..., release`); the TIR keeps it in the third
  byte of the operation's number (spec/tir-codec.md §7.4). `fence,
  relaxed` is E0250. The VM and a flow run with every value `dyn` use
  Rust's orders; kernel code (`tnative::bare`) the machine's instruction
  for each on arm64 with the large-system extensions (`ldadd`, `ldadda`,
  `ldaddl`, `dmb ishld`), and on x86_64 no instruction for an ordered
  fence (as Rust); an order Cranelift has no instruction for (on other
  machines) is made sequentially consistent, which is stronger.
- **`k_text_drop` in prom (PROM-199).** A text given back, as `value::
  count` counts it: a plain store above zero, the release order below it
  and the acquire fence for the last holder; the string is freed by Rust
  (`prom_kernel_text_free`) until its storage moves.
- **Kernel code calls C with integers of any width.** A `foreign` flow
  kernel code runs takes and gives integers of 8 to 64 bits as C declares
  them (the narrower passed as the calling convention wants, an input that
  does not fit its kind stops the process); kernel code has 64-bit
  `atomically swap` and `atomically exchange` too (sequentially
  consistent). A C function the target has not (`mmap`, `munmap`,
  `madvise` on Windows) jumps to `prom_kernel_unavailable`, never run.
- **Large blocks in prom.** `k_large_alloc`, `k_large_free` and
  `k_large_grow` (macOS's mappings of their own, with room after them),
  calling `mmap`, `munmap`, `memset` and `memcpy` directly. Rust keeps the
  word holding the mapping kept (kernel code has no memory of its own yet),
  the thread that faults pages in ahead, and `mach_vm_remap` (it answers
  through memory it is given).

---

## 15. The build cache

### 15.1. The pain this avoids

prom is built with cargo today, and cargo's `target/` folder is the largest
thing on the machine that builds it: **7.8 GB for one checkout** of this
repository, and about **83 GB** for the `target/` folders of the worktrees
used to compare two builds side by side. prom's own `.prom-cache/` holds a
few hundred KB per project and cleans itself (`src/cache/gc.rs`, core.md
§10). When prom builds itself and its runtime without Rust (M11, M13), and
when `prom build` makes executables, it must stay on prom's side of that
comparison. This section makes that a rule for every cache the system layer
makes possible.

Why `target/` grows, and what prom does instead:

| cargo's `target/` | prom |
|---|---|
| One per checkout and per worktree; nothing is shared between them, so every worktree builds and keeps every dependency again | One **store per user**, shared by every project, checkout and worktree (§15.3). An entry is found by what it was made from, not by where |
| A full copy per profile (`debug`, `release`, `test`, build scripts for the host) | One profile. The compiler chooses each flow's optimization (typed.md §4.8); tests run the same code |
| A copy per feature set and per dependency version, each kept under a hashed name forever | No features. An entry's key is its content; an entry nobody asks for ages out (§15.4) |
| Artifacts of every toolchain version used, kept side by side | Each build of prom has its own entries; those of a build not used for 7 days are removed |
| Debug information by default in development builds, often most of the bytes | None by default. Line tables only with `prom build --debug-info`, kept as entries of their own, so other builds never carry them |
| Incremental query caches per crate, kept per session | Incremental by content per file, module and flow (§15.2); nothing kept per session |
| Never collected: no size limit, no least-recently-used removal (cargo's own collection covers downloaded packages, not `target/`) | A size limit, least-recently-used removal, a sweep after writing commands (§15.4) |

### 15.2. Rules

1. **Content-addressed.** An entry's key is the digest (§5.2) of everything
   that decides its bytes: the inputs' bytes, the build of prom that makes
   it (its source hash, as `PROM_SOURCE_HASH` today), the target, and the
   options that change the result. Never a path, a project name, a user
   name or a time. The same input gives the same key on any project, so it
   is stored once.
2. **Incremental by unit.** A file's tokens and tree are keyed by its text;
   a module's types by its text and the interfaces of the modules it uses;
   a flow's TIR by its typed tree; its machine code by its TIR fingerprint
   (as `.prom-cache/native/` is keyed today); a linked image by the keys of
   its parts. Editing one flow recompiles that flow, and the flows whose
   code changes because of it (those that inline it), nothing else.
3. **Small.** Entries are packed (raw deflate, typed.md §6.67). No debug
   information by default. Machine code without relocations, as today, so
   an entry is used as it is.
4. **Bounded and collected** (§15.4).
5. **Safe when several `prom` run at once.** An entry is written to a file
   of its own and renamed into place (§8.2): two processes that make the
   same entry make the same bytes, and either rename wins. Reads take no
   lock: a file that is there is whole; one removed while being read is a
   miss. Only the sweep takes a lock, and never waits for it (`hold lock on
   file ..., if free`, §8.4).
6. **Never changes a result.** Each entry holds its key in full and a
   checksum; a corrupt or foreign entry is ignored and written again, as
   today. Deleting the store at any time is safe.

### 15.3. Where entries live

```
<user cache folder>/prom/store/          # §9.3: ~/Library/Caches/prom on macOS
    <kind>/<hh>/<62 hex digits>          # kind: trees, types, tir, code, image, debug
    .sweep                               # the sweep's lock and its last time
<project>/.prom-cache/answers/           # the saved AI answers: the user's data, unchanged
```

- What is keyed only by content moves to the store: what `.prom-cache/`
  calls `selfhost`, `selfhost-typed`, `selfhost-project`, `prom-decls`,
  `typed` and `native`, and the compiled kernel and runtime when they are
  in prom (§17 C2). `PROM_CACHE_DIR` names the store's folder, and empty
  keeps none, as it does for the user's cache today.
- `.prom-cache/answers/` stays in the project: it holds the project's
  inputs and documents, it is never swept, and it belongs to the user
  (core.md §10).
- Core.md §10 considered "one cache for every project" and did not do it.
  Its reasons, and why this design answers them: entries of a project's
  files are rarely shared between projects, but they are between the
  worktrees and branches of one project, and the toolchain's own code is
  shared by all; one limit lets a large project push out a small one's
  entries, but least-recently-used removal keeps what is in use; deleting a
  project no longer deletes its entries, so unused ones age out (§15.4);
  clearing one project's entries is `prom cache clear` computing that
  project's keys; many projects writing to one folder is safe by rule 5.
  §18 Q16 records the decision.

### 15.4. Collection

- **Last use** is the file's modification time: writing sets it; reading
  sets it again when it is more than 10 minutes old (`touch file`, §8.3),
  as today.
- **Size limit:** 1 GB per user by default; `PROM_STORE_LIMIT` sets another
  (bytes, `KB`, `MB`, `GB`, or `none`). *As built (C1):* `PROM_CACHE_LIMIT`
  is dropped: what stays in `.prom-cache/` is the answers, which no limit
  covers.
- **Sweep**, after a command that wrote to the store, when the last sweep
  was more than an hour ago or the store is over its limit: remove files
  half written by a process that stopped (older than an hour), entries of
  builds of prom not used for 7 days, then, over the limit, the entries used
  least recently until the store is at four fifths of it.
- `prom cache size --store` shows the store by kind and by build of prom,
  and the limit; `prom cache clear --store` deletes it.

### 15.5. Targets

Measured in CI with `prom cache size --store --json` on a fresh store:

| What | Target |
|---|---|
| A cold bootstrap of the repository: every module checked, every flow of the selfhost programs, kernel and runtime compiled (after §17 S12) | at most **32 MB** in the store (today the selfhost programs' machine code is 1.76 MB and their image 1.15 MB, typed.md §6.67) |
| A second worktree at the same commit | **0** flows compiled on its first build; the store grows by at most **1 MB** |
| A worktree on a branch that changed `k` files | only the entries of those `k` files and of the flows whose code changed |
| Editing one flow and building again | one flow compiled (plus those that inline it); the store grows by kilobytes |
| Two builds of prom in use (installed and in development) | at most twice the first row; a third, unused for 7 days, is removed |
| The store against its limit | never above it by more than one command's writes |
| An executable made by `prom build` | no debug information; under 3 MB once the kernel is in prom and only the kernel functions a program calls are linked (today about 5 MB, most of it the Rust runtime) |

### 15.6. What it needs from the system layer

The digest (§5.2), atomic writes and renames (§8.2, §8.3), folder entries
with sizes and times, `touch`, `delete`, `make folder ..., private`, `hold
lock ..., if free` (§8.4), `user cache folder` and `time now` (§9),
`random bytes` for names of files being written. Each is in a step of §17
before C1.

### 15.7. As built (C1, PROM-175)

The store is `selfhost/store.prom`, a program in prom run by the Rust host
(typed.md §6.86). Rust still reads entries (in the command's hot path,
where a call into prom per entry would cost more than the read); prom
writes them, sweeps, measures and clears. Where the build differs from
§15.2 to §15.4, simplest safe choice first:

- **A folder per build of prom.** Entries live in
  `store/<build>/<kind>/<hh>/<62 hex digits>` (`<build>` is
  `v<version>-<source hash>`), not `store/<kind>/...`. The build is part of
  every key anyway (rule 1), so nothing is shared across builds; with a
  folder each, aging a build out is one `delete folder`, and `prom cache
  size --store` shows each build's size without reading an entry. The
  sweep's lock is `store/.sweep` and its last time and total `store/.swept`
  (two files: a lock is held on a file the sweep does not rewrite).
- **The name** is BLAKE3 of the kind, the key and the text, each after its
  length, as hex. The entry's format is `.prom-cache/`'s (`prom-cache 21`,
  key, text, checksum, payload), so a name collision, a damaged file or a
  foreign one is a miss, never a wrong result.
- **Written while the command runs, swept at its end.** An entry a
  command makes is kept in memory (and read from there by the same
  command) and handed to `write_all` in `store.prom` on a thread of its
  own, up to four at once, while the command goes on, so the writes
  overlap its work as `.prom-cache/`'s did. When the command ends (`prom
  serve`: after each run) it waits for them and runs `settle`, which
  sweeps if due. A command that is stopped may leave some entries
  unwritten, which is safe.
- **The record of sweeps** is `.swept`: a line with the time of the last
  sweep and the bytes it left, then a line appended by each command that
  wrote since, with its bytes (an append costs less than writing the file
  again, and processes appending at once each add theirs).
- **Entries' bytes are made in Rust.** Rust reads them on every command,
  so it also makes them (`entry_bytes`), once, when the entry is made;
  `store.prom` names the entry, places it and writes those bytes.
- **Heads instead of whole projects.** `selfhost-project`, the typed
  modules of a project in one entry (typed.md §6.53), was a copy of every
  module's entry for each target checked (PROM-167: 46.7 MB for
  `selfhost/`'s two targets, 76 MB across the fixtures). It is now a
  *head*: for the target, the names of the modules' `selfhost-typed`
  entries, a few hundred bytes. Reading it reads those entries; one
  missing is a miss.
- **Keys without paths.** The key of a project's typed program (`typed`)
  holds each file's path relative to the project's root, digested, not
  the absolute paths, so two worktrees share it. The machine code of a
  whole program (its *pack*, typed.md §6.12) is still found by the
  project's folder (its text names it): it is the only kind a second
  worktree writes again (§15.5: about 0.7 MB for all of this repository's
  examples and fixtures). The code of each flow, keyed by its IR, is
  shared.
- **Permissions.** `store.prom`'s project grants `write` to a placeholder
  folder in `selfhost/prom.toml`; the host replaces it with the store's
  real folder when it runs the program, so the store program can write
  there and nowhere else.
- **Its folder** is `store/` in the user's cache folder (`PROM_CACHE_DIR`
  when set; empty keeps no store), next to what the user's cache held
  before.
- **Clearing one project's entries** (`prom cache clear` computing the
  project's keys, §15.3) is not built: `prom cache clear` deletes what is
  in the project's folder, and a project's entries in the store age out.
  `prom cache clear --store` deletes the whole store.
- **The layout before the store** (`.prom-cache/<build>/`, and the kinds
  directly under `.prom-cache/`) is removed from a project, and from the
  user's cache folder, by the first command that writes to the store for
  it. The Rust sweep (`src/cache/gc.rs`'s `sweep`, `PROM_CACHE_LIMIT`) is
  deleted.

Measured on this repository at C1 (macOS, Apple silicon, release builds,
fresh store; `p175/footprint2.sh`):

| What | Before (`.prom-cache/` per project) | After (the store) |
|---|---|---|
| Bootstrap: `prom check selfhost` and each of its six programs alone | 71.7 MB | **24.2 MB** |
| Then every example and offline fixture checked, tested and run | 159.7 MB | 35.0 MB |
| A second worktree doing all of the above | +155.0 MB | **+0.7 MB** |
| cargo's `target/` for the same checkout (for comparison) | 7.8 GB | 7.8 GB |

---

## 16. Engines

### 16.1. One kernel function per primitive

Every phrase and statement of this document lowers to a TIR kernel call, a
new `KFn` with its stable number in `tir/keep.rs`, the way `ReadFile` does
today (`KFn::ReadFile`, number 4). The typed VM runs it in `t_kernel_on`;
native code calls the same Rust function through the generic `k_kernel`
path. Both engines therefore give the same result, the same failure and the
same message by construction, and the existing comparisons (every example,
fixture and checker input on both engines) cover them.

- **Outcomes.** A kernel call carries one flag: with `try`, a failure is
  made into the `failed` option of the outcome (a choice with fields kept in
  place, typed.md §3.7); without, it is the run's error, its message made by
  `says.rs` in the form of `read file`'s today (`` `read bytes of file
  "a.bin"`: no such file ``).
- **Fast paths in native code.** `count of b`, `byte i of b`, fixed-width
  reads and writes, `add byte` with room, and `character code of` are
  inlined: a bounds check and a load or store, as list items are. The rest
  goes through the kernel.
- **Handles** are counted blocks whose drop closes them (a stream closes
  its descriptor, a process is ended and waited for, a task is waited for).
  An owned handle's count is always 1 (the checker sees to it, §11.2); a
  shared handle is marked shared when it is made, so its count is atomic.
  The ownership pass already drops values at their last use, so handles
  are closed there.
- **Tasks** run on threads of a pool (one thread per running task, reused;
  each with its own frame stack and arena, as `prom-run` threads have
  today). Values given to a task or sent are marked shared first
  (`share_value`, as `together` does). Channels and cells are Rust kernel
  objects until §17 S11 writes them in prom with `unsafe`.
- **The dynamic engines** are being removed (PROM-157, PROM-156 step 2).
  System operations exist only on the typed engines.

### 16.2. `unsafe` on each engine

- **Native code**: raw loads, stores and atomics are Cranelift
  instructions; foreign flows are calls to symbols, resolved when linking
  (`prom build`, `prom` itself) or when the code is loaded (the JIT's symbol
  lookup); exported flows are C symbols in the object.
- **Typed VM**: raw operations are run with real addresses (the VM is the
  reference for tests, so the same kernel code can be run and compared on
  both); foreign calls go through function pointers for signatures of up to
  six integer or address arguments. Floats are not passed to C on the VM.

### 16.3. The playground

The playground (WebAssembly, the typed VM, no threads, the project in
memory) checks a program for its own target, so what it cannot do is an
error at the line that does it (E0421), with the chain of flows, before
anything runs, exactly as a missing permission is (E0420).

| Available | Not available (E0421) |
|---|---|
| character codes, bits, bytes, `digest of`, outcomes | writing, moving, deleting files and folders; locks; open files |
| `read file`, `read text of file`, `read bytes of file`, `file p exists`, `entries of folder` within the project (from memory) | child processes |
| `time now`, `clock now`, `random bytes` (from the browser) | environment variables (there are none) |
| `program arguments` (empty), standard output and error (the output panel) | standard input, `program path`, `exit with code` |
| | tasks, channels, shared cells, `wait` (no threads, and the page cannot block) |
| | sockets; `unsafe` |

If an operation is reached anyway (a program checked elsewhere), it fails
with the kind `"not available"`, and without `try` the run stops with
`` `start run` is not available in the browser playground: it has no
threads ``.

---

## 17. Implementation plan

Each step is one pull request that can be merged alone: it adds its part to
core.md and cheatsheet.md (and errors.md for its codes), its record to
typed.md, tests on both engines (fixtures run by `tests/typed*.rs`, error
fixtures under `tests/fixtures/errors/` for each new code, the playground
for E0421), and a CHANGELOG entry. Each step lists what it unblocks and the
Rust it lets later steps delete or move; a move of a Rust area into prom is
a PR of its own after the step, compared byte for byte as the front end and
`prom check`'s output were.

| Step | Builds | Unblocks; Rust deleted or moved |
|---|---|---|
| **S1** (built, PROM-159) | Character codes and positions (§3): `character code of`, `character codes of` (fused in `for each`), `position of ... in ...` | `utf8_size` in `selfhost/lsp.prom` becomes one comparison; UTF-16 positions in prom move `src/lsp/pos.rs` (118 lines) into `lsp.prom`; the lowering in prom (PROM-156 step 7) reads names by code |
| **S2** (built, PROM-159) | Integers as bits (§4) | FNV-1a, `hash128` and the 4-lane checksum in prom (`cache/bytes.rs` `fnv`, `sum`; `cache/mod.rs` `hash128`), compared with Rust on every cache entry of the test corpus |
| **S3** (built, PROM-163) | `bytes` (§5): the type and its layout, conversions, slices, `add` in place, fixed-width integers, `as hex`, `digest of` (BLAKE3 in the kernel) | PROM-156 step 6: the lowered TIR's codec written in prom and handed to Rust as one `bytes` instead of a list of integers (one of that plan's three blockers); the cache's codec `cache/bytes.rs` (243), `value_codec.rs` (304) and the image formats can move; `ast_codec.rs` (949) went with PROM-192 (spec/typed.md §6.97) |
| **S4** (built, PROM-168) | Outcomes, `try`, `or stop` (§6); `[permissions]` read from `prom.toml`, permissions found by the checker, E0401, E0403, E0420, system flows in `prom check`'s summary; first operations: `read text of file`, `read bytes of file`, `file p exists` | every later step's failures and permissions; `read file` gains granted folders |
| **S5** (built, PROM-171) | Files and folders (§8.1 to §8.4), and open files (§8.5) with §11.2's rules for streams, brought forward from S7; `time now`, `clock now`, `random bytes`, `user cache folder`, `temporary folder` (§9.3, §9.5) | moves `cache/mod.rs`'s disk layer (paths, write then rename, read, 1,126 lines), `cache/gc.rs` (452), `cache/answers.rs` (326), the trace files' writing (`trace.rs`), folder walking and root finding in `project.rs`, `fmt_cli.rs`'s writes |
| **C1** (built, PROM-175) | The user store (§15, as built §15.7) written in prom on S3 and S5: kinds keyed by content move to it, `prom cache size --store`, the targets of §15.5 for what exists then | the per-build folders of `.prom-cache/` for those kinds; the Rust sweep |
| **S6** (built, PROM-177) | The entry flow, arguments, environment, standard streams, `exit` (§9.1, §9.2, §9.4); `[program]`, `prom run --program` | the command line in prom: `cli/mod.rs` (1,515), `trace_cli.rs` (642), `fmt_cli.rs` (81); `main.rs` becomes a call into the linked prom program |
| **S7** (built, PROM-180) | Handles and their checker rules (§11: E0410 to E0412) for every handle, records and lists that hold one, and flows that take one (S5 built them for streams alone, and open files); child processes (§10) | `provider.rs` (440) in prom; `build.rs`'s temporary folder and link step (400) and `built.rs`'s arguments (332) |
| **S8** (built, PROM-182) | Tasks, channels, shared cells, `wait` (§12; E0415); deadlock detection | `handoff.rs` (81); the parallel parse of `project.rs`, the cache's `on_threads`; `prom serve`'s thread per run and its deadline; the language server's loop (receive with a timeout); `together` on the same pool |
| **S9** (built, PROM-185) | Sockets (§13); HTTP/1.1 written in prom (`selfhost/serve.prom`); LSP framing in prom (moved to its own step, PROM-186) | `cli/serve.rs`'s server (892 → 631 lines: what stays is what a request runs); `lsp/mod.rs`'s framing (692) and the `lsp-server` and `lsp-types` crates with PROM-186 |
| **S10** | `unsafe` (§14): `[permissions] unsafe`, machine types, memory records, raw operations, atomics, foreign and exported flows, E0430 to E0433, on both engines; first user: `k_text_eq` in prom, compared with the Rust one | the way for S11 and S12 |
| **S11** | The kernel in prom, one function per PR: the 33 `k_*` functions, `t_kernel_on`'s built-ins, `text_fn.rs`, `says.rs`, channels and cells; the kernel built from a seed (§14.4) | the kernel parts of `tvm/tnative.rs` and `tvm/kernel.rs`, `runtime/text_fn.rs`, `runtime/says.rs` |
| **S12** | Memory in prom: the allocator, counts, text storage, frame chunks | `typed/mem.rs` (3,988, with the only hand-written foreign calls), `value/count.rs`, the storage of `value/text.rs` |
| **C2** | The compiled kernel and runtime kept in the store; `prom build` links only the kernel functions a program calls; §15.5 measured in full | the `PROM_RT_LIB` runtime library in Rust |

What remains after S12 is code generation and the virtual machine
themselves (`tvm.rs`, `tnative/codegen.rs`, `tvm/ops.rs`, Cranelift): M13,
which needs nothing from the system beyond this document (writing object
files is writing bytes; running the linker is §10).

---

## 18. Decisions

Each question below was open when this design was written; the maintainers
took every recommendation (2026-12-27), so each recommendation is now the
decision, and the steps of §17 follow it.

1. **Bytes counted from 1 or from 0?** Codecs and protocols count offsets
   from 0, and every other language does. *Decided:* from 1, like
   characters and items: one rule for the whole language matters more than
   familiarity in the advanced corner, and offsets in prom code are
   computed, not copied from specifications.
2. **`try` before an operation, or an outcome from every operation, or a
   `?` that hands the failure to the caller?** *Decided:* `try` and
   `or stop` now (§6). A short form to hand a failure on (`x or finish with
   failure`) only once programs show the need; `finish with r` covers the
   same type today.
3. **Catching `stop` in general** (core.md §11.5). *Decided:* no.
   `try` covers the world's failures, and `try wait for` a task's stop,
   because a task runs apart. A flow's `stop` stays a mistake to fix.
4. **Hex literals (`0xcbf29ce484222325`)** for constants of hashes and file
   formats. *Decided:* not now; decimal with a comment. Revisit when
   the kernel is in prom, if its constants become hard to read.
5. **Which digest?** *Decided:* BLAKE3-256 for `digest of` and the
   store's keys (fast, no known collisions, needed once keys are shared
   across projects), in the Rust kernel first and in prom after S2 and S3;
   FNV stays for in-memory tables, where speed matters and collisions only
   cost time.
6. **Permissions on the command line?** *Decided:* `prom run --allow
   read=data,write=out` for a single file without `prom.toml`, printed in
   the trace; no permission ever from an environment variable.
   Declarations in flow headers (`flow build, uses files:`) are not needed:
   the checker finds them, and `prom check` shows them.
7. **Giving `wait` its meaning** (stability.md §4.3 reserved it for a flow
   that pauses). *Decided:* yes: `wait 2 seconds`, `wait for p` and
   `wait for t` are exactly "pause until"; a later pause for a person's
   approval can be `wait for approval ...` in the same family.
8. **Tests and replay of system flows.** *Decided:* system flows
   are a third kind beside AI and deterministic flows. `prom replay` warns
   that their effects run again. Tests use `temporary folder` and their own
   files; `pretend` for system operations is not added until tests show the
   need.
9. **Detached tasks** (Go's `go f()` without waiting). *Decided:*
   no; every task is waited for by its starter or its handle's last owner
   (§12.3). A long-lived worker is a task the entry flow waits for.
10. **Waiting on several channels at once** (Go's `select`).
    *Decided:* later, as `receive from any of a, b` giving which one
    and its value; nothing in `src/` needs it (serve and lsp use one
    channel with a timeout).
11. **AI answers reaching commands and paths** (prompt injection).
    *Decided:* not in this layer. Permissions bound the damage. A
    warning when an answer's text flows into `run command` or a written path
    can come later, once the checker tracks where values come from.
12. **TLS and an HTTP client.** *Decided:* outside the system layer.
    Providers do HTTPS in their own programs and keep doing so; if prom
    needs TLS, it is a foreign library behind an unsafe module, not
    something written from scratch.
13. **Deflate, JSON, TOML and Unicode tables in prom.** *Decided:*
    after S3, as ordinary prom: inflate (about 300 lines) first, then JSON
    and TOML; the Unicode tables (NFC, `is a letter`) as data in a packed
    entry. Each removes a crate.
14. **The linker.** *Decided:* keep running `cc` (§10) through M12;
    an object writer in prom is M13's, and a linker of our own only if `cc`
    becomes the bottleneck.
15. **Windows.** *Decided:* the design is neutral (paths with `/`,
    kinds of failure, no signals); the kernel is built for Unix first, and
    Windows follows `prom build`, which does not support it yet either.
16. **One store per user** (§15.3), which reverses the decision recorded in
    core.md §10. *Decided:* yes, for every entry keyed by content;
    the saved answers stay in the project.
17. **Bounds-checked views of raw memory** inside `unsafe` (a `memory view`
    with a length, checked on each access). *Decided:* add them with
    S12 if writing the allocator shows mistakes they would have caught;
    plain addresses first, as Rust's raw pointers.

---

## 19. New codes

To be added to [errors.md](errors.md) by the step that builds each.

| Code | Step | Meaning |
|---|---|---|
| E0401 | S4 | `try` before something that is not a system operation (a flow's `run`, a built-in that cannot fail for outside reasons) |
| E0403 | S4 | A line that starts with `try` and keeps nothing: ignoring a failure is written out |
| E0404 | S3 | A fixed-width integer above 8 bits without `little endian` or `big endian` |
| E0410 | S5, S7 | A handle used after it was given away (stored, sent, given to a flow that takes it) |
| E0411 | S5, S7 | A handle in two places at once, compared, shown as text, given to `ask`, written in a test or taken as JSON |
| E0412 | S5, S7 | A handle made before a loop given away inside it |
| E0414 | S5 | `hold lock` on a file whose lock the block already holds |
| E0415 | S8 | Inside `change`: another `change`, `send`, `receive`, `wait`, `hold lock`, an operation that can wait, or `ask` (also in the flows it runs) |
| E0420 | S4 | A flow uses an operation the project's `[permissions]` does not grant; names the chain of flows and the line to add |
| E0421 | S4 | An operation the target cannot do (the browser playground: §16.3) |
| E0430 | S10 | `unsafe:`, `foreign` or `exported` in a module `[permissions] unsafe` does not list |
| E0431 | S10 | A raw-memory operation or a foreign flow outside an `unsafe:` block |
| E0432 | S10 | A machine type or an address in a flow that modules outside the `unsafe` list can run |
| E0433 | S10 | `ask`, or a test with `pretend`, in an unsafe module |

A malformed `[permissions]` or `[program]` table is E0209, like the rest of
`prom.toml`.
