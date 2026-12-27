# Stability and compatibility (0.x)

This document states what prom promises to keep working during the 0.x
series, what it does not promise, and how a change that breaks programs is
introduced. It applies to spec version 0.1 ([core.md](core.md)) and to every
0.x release of the `prom` tool after it.

## 1. Versions

- **prom** (the tool) follows `0.MINOR.PATCH`. A patch release (0.1.0 to
  0.1.1) fixes bugs and never changes the language. A minor release (0.1 to
  0.2) may add to the language and may start the process in §3 for a
  breaking change.
- **The spec** is versioned by minor release: spec 0.1 is the language that
  prom 0.1.x implements. The version is stated at the top of
  [core.md](core.md).
- Every release has an entry in [CHANGELOG.md](../CHANGELOG.md).

A **breaking change** is one after which a program that `prom check` accepted
is rejected, or a program that ran takes a different path or gives a
different result for the same inputs and the same AI answers. New warnings
are not breaking changes: a program with warnings is still valid and still
runs.

## 2. What is stable

| Area | Stable during 0.x? | Details |
|---|---|---|
| Syntax and keywords | **Yes** | §2.1 |
| Meaning of programs | **Yes** | §2.2 |
| Error and warning codes | **Yes**, the codes; not the wording | §2.3 |
| `prom tokens`, `prom ast` and `prom check --json` formats | **No**, reference formats; changes are announced | §2.4 |
| Provider protocol | **Yes**, versioned (`protocol: 1`) | §2.5 |
| Trace file format | **Yes**, versioned (`trace: 1`) | §2.5 |
| Commands and flags | **Yes**, those listed by `prom --help` | §2.6 |

### 2.1. Syntax and keywords

Every construct in [core.md](core.md) keeps its spelling. The keywords and
contextual keywords listed in §4 keep their role. New keywords come only from
the words reserved in §4.3, or through the process in §3 (a word that
becomes a keyword is first a warning when used as a name).

New syntax may be added in a minor release when it is an error today, so no
existing program changes.

### 2.2. Meaning of programs

For the same inputs and the same AI answers, a valid program takes the same
path (the questions asked, in order) and gives the same result or stops with
the same message. This covers branching, loops, `together`, `run` and
`hand over to`, the built-ins of core.md §5.10, and how answers are checked
against their types.

What prom never promised, and still does not:

- the words the AI chooses. Only the type of an answer is guaranteed
  (core.md §6.2);
- which model a built-in name (`default`, `fast`) points to when there is no
  `prom.toml`. Models are retired by their providers; name the model in
  `prom.toml` to pin it;
- the exact text sent to the model around your prompt (the runtime's fixed
  instructions, core.md §7), which may be improved in any release;
- speed, and limits that exist to stop runaway programs (`max_repeat`, the
  depth of `run`), which may be raised.

### 2.3. Error and warning codes

- A code (`E0260`, `W0280`, ...) keeps its meaning. A code that is retired is
  never reused for something else.
- New codes may be added in any minor release, for new syntax or for new
  warnings.
- The wording of messages and notes is not stable. It is written for people
  and gets better over time; tools should match on the code.
- Whether something is an error or a warning changes only through §3.

The codes are listed in [errors.md](errors.md).

### 2.4. `prom tokens`, `prom ast` and `prom check --json`

The JSON formats of [tokens.md](tokens.md), [ast.md](ast.md) and
[diagnostics.md](diagnostics.md) are **reference formats**: they described
the Rust lexer, parser and checker so that the lexer, parser and checker
written in prom (`selfhost/`) could be checked against them, and describe
those written in prom since the Rust ones were removed (after prom 0.16). They follow the
implementation, odd corners included. In `prom check --json`, the codes keep
the promise of §2.3; the wording of messages does not.

They may change in any minor release (a new node kind, a new field, a quirk
fixed) without a warning period. Each change is listed in the CHANGELOG, and
the spec file changes in the same release. Programs that read these formats
should check the prom version they run against.

### 2.5. Provider protocol and trace files

The protocol between prom and a provider ([providers.md](providers.md)) is
versioned by the `protocol` field of each request, now `1`.

- Within protocol 1, prom may add **optional** fields to requests and
  providers may add fields to responses. Both sides ignore fields they do
  not know.
- A change that an existing provider could not handle (a field removed,
  renamed or made required, a new command a provider must answer) raises the
  number to `2` and is listed in the CHANGELOG.
- A provider that receives a `protocol` number it does not know should answer
  with `{"error": ...}` rather than guess.

Trace files ([trace.md](trace.md)) follow the same rules with their `trace`
field, now `1`: fields may be added within a version, and a change an
existing reader could not handle raises the number. `prom replay` refuses a
version it does not know.

### 2.6. Commands and flags

The commands and flags listed by `prom --help` (`check`, `run`, `test`,
`tokens`, `ast`, `lsp`, `trace`, `replay`, `serve`, `cache clear-answers`, `--json`, `--offline`, `--input`,
`--flow`, `--no-trace`, `--to-test`, `--port`, `--host`, `--workers`,
`--max-body`, `--timeout`, `--no-cache`, `--estimate`, `--reuse-answers`,
`--answers-older-than`, `--unsafe-reuse-answers`, `--version`) keep their meaning, and so do the
endpoints and status codes of `prom serve` ([serve.md](serve.md)). Exit
codes keep theirs: 0 for success; 1 when a program has errors, a test
fails, a run stops or a replay differs from its trace; 2 for a command used
the wrong way. Human-readable output (the layout of
`prom check`, test reports, `prom trace`) may change in any release.

### 2.7. Not covered

- The Rust library (`prom` crate) and its API, and the playground's
  JavaScript API. They are internal and change freely.
- The layout and contents of `.prom-cache/` (core.md §10). Any release may
  ignore what an earlier one wrote there, saved answers
  (`.prom-cache/answers/`) included.
- The numbers `--estimate` prints, and how it counts tokens: they are
  estimates, and the method may improve in any release.
- What `prom lsp` offers beyond its diagnostics, which are those of
  `prom check`: go to definition, hover text, symbols and completion may
  change in any release.
- `prom.toml` keys other than those documented in core.md §2.1.
- The engines (`--native`, `PROM_ENGINE`; core.md §10, typed.md §6):
  which engine runs flows, their names, their environment variables
  (`PROM_NATIVE_STATS`, `PROM_TYPED_STATS`, `PROM_NATIVE_BACKGROUND`),
  the `native` cargo feature and the caches of machine code may change or
  go in any release; the dynamic engines (`vm-dyn`, `native-dyn`) and
  `PROM_BUILD_DYN` went in the release after the one that made the typed
  engines the default (refused since). What a program does is covered: the same on every
  engine.
- `prom build` (core.md §10, typed.md §6.2.1): experimental. The command, its
  options, what it needs to link (`libprom_rt.a`, `PROM_RT_LIB`, a C
  compiler), the `prom-rt` crate and what an executable holds may change
  or go in any release, and an executable is tied to the build of prom
  that made it. What the executable does is covered: what `prom run` does
  with the same flow and arguments.

## 3. How a breaking change is made

A change from §1's definition of breaking goes through these steps:

1. **Warning first.** For at least one minor release, prom accepts the old
   form and reports a warning (a `W` code) that names the replacement. The
   program still checks and runs as before.
2. **CHANGELOG entry.** The release that adds the warning lists it under
   *Deprecated*, with the release in which it becomes an error at the
   earliest.
3. **Then the error.** No earlier than the next minor release, the old form
   becomes an error. The CHANGELOG lists it under *Removed* or *Changed*.

So a program that checks without warnings on 0.N keeps checking on 0.N+1.

Two exceptions skip the warning period, and are still listed in the
CHANGELOG:

- a bug where prom accepts a program the spec says is invalid, or runs it
  differently from the spec. prom is fixed to follow the spec;
- a security problem.

## 4. Reserved words

### 4.1. Keywords

These 27 words have a meaning and cannot be used as names (E0102):

```
use flow ask set add if else when otherwise for finish stop test
pretend expect knowledge and or not is yes no true false missing
together repeat
```

### 4.2. Contextual keywords

These 23 words are special only in their own position (`for each`,
`answer is`, `hand over to`, `repeat while`, `table of`, `remove ... from`,
...) and can be used as names everywhere else:

```
as gives has one of list optional about answer using with to
each in run hand over then steps from while table remove
```

`table` and `remove` were added after 0.2.0 (tables, core.md §5.12) as contextual
words, not keywords, so no token changed and no program that used them as
names broke: `table` is special only right before `of`, and `remove` only at
the start of a line followed by a name or a text, where they were errors
before.

The built-in type names `text`, `number` and `integer` are not keywords but
cannot be redeclared (E0210). Built-in function names (`count`, `split`,
`read_file`, ...) are special only when called with `(...)`.

### 4.3. Reserved for future use

These words have no meaning in spec 0.1. They are reserved now so that a
later version can give them one without breaking any program:

```
break ensure wait
```

| Word | Why it is reserved |
|---|---|
| `ensure` | Named in core.md §11 as the leading idea for conditions that must always hold. If it arrives, it will start a line, so it cannot also be a name. |
| `wait` | A flow that pauses, for a person to approve a step or for a set time, is a common need in AI work, and `wait` is the plain-English word for it. `together` deliberately has no `await` (core.md §5.9), which leaves `wait` free for this. |
| `break` | `repeat while` and `for each` have no way to leave a loop early (core.md §5.11). It is the feature most likely to be asked for, and `break` is the spelling most people will reach for. |

A reserved word is rejected wherever it appears: as the name of a flow,
input, question, variable, field, type or choice, as a value, or at the start
of a line. The error is E0102, with a message that says the word is reserved
for future use.

**How it is enforced.** Reserved words are `keyword` tokens in the lexer
written in prom (`selfhost/lexer.prom`), as they were in the Rust lexer,
whose tokens it gives token for token (`tests/selfhost.rs`). Giving one of them a
meaning later therefore changes no token, only the parser. Reserving them in
the documentation only was considered and rejected: a program could then use
`wait` as a name in 0.1 and break when `wait` became a keyword, which is the
breakage this section exists to prevent. No example, fixture or program in
`selfhost/` used these words as names, so nothing had to be renamed.

### 4.4. Considered and not reserved

| Word | Why not |
|---|---|
| `match` | `when` already branches on answers, text and numbers. `match` is also a likely name in AI work (a candidate match, a match score), so reserving it would cost users more than it could give. |
| `map` | Transforming a list is written with `for each`. `map` is a common noun in real data (a site map, a seating map). |
| `return` | `finish with` returns a result. Two spellings for one thing would go against the plain-English design. |
| `each`, `while` | Already contextual keywords (`for each`, `repeat while`). Making them hard keywords would change the tokens of every loop, and they are reserved in their positions already. |
| `continue` | A likely question name (`ask continue, answer is yes/no:`). If loops get a way to skip to the next round, it will be spelled with an existing or reserved word. |

A word not listed in §4.1 or §4.3 can become a keyword only through §3: in
the release before, using it as a name gives a warning.
